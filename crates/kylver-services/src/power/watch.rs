// SPDX-License-Identifier: MIT

use super::*;

async fn properties_proxy(
    conn: &Connection,
    destination: &'static str,
    path: &'static str,
) -> Option<PropertiesProxy<'static>> {
    PropertiesProxy::builder(conn)
        .destination(destination)
        .ok()?
        .path(path)
        .ok()?
        .build()
        .await
        .ok()
}

async fn subscribe(
    proxy: Option<&PropertiesProxy<'_>>,
) -> Option<zbus::fdo::PropertiesChangedStream> {
    proxy?.receive_properties_changed().await.ok()
}

async fn next_change<S: futures_util::Stream + Unpin>(stream: &mut Option<S>) -> Option<S::Item> {
    match stream.as_mut() {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

fn any_open<S>(upower: &Option<S>, display: &Option<S>, profiles: &Option<S>) -> bool {
    upower.is_some() || display.is_some() || profiles.is_some()
}

impl PowerService {
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(PowerSnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change: PowerChangeCallback = Arc::new(on_change);
        *service
            .inner
            .on_change
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&on_change));
        service.inner.offline_mode.store(false, Ordering::Release);
        rt.spawn(async move {
            let init_svc = service.clone();
            let _ = tokio::task::spawn_blocking(move || init_svc.initialize_charge_limit()).await;
            if let Some(conn) = service.connect_power_bus().await {
                service.watch_power(conn, &running).await;
            }
        })
    }

    async fn watch_power(&self, conn: Connection, running: &AtomicBool) {
        let built_upower = properties_proxy(&conn, UPOWER_BUS_NAME, UPOWER_OBJECT_PATH).await;
        let mut upower_stream = subscribe(built_upower.as_ref()).await;

        let built_display =
            properties_proxy(&conn, UPOWER_BUS_NAME, UPOWER_DISPLAY_DEVICE_PATH).await;
        let mut display_stream = subscribe(built_display.as_ref()).await;

        let built_profiles =
            properties_proxy(&conn, POWER_PROFILES_BUS_NAME, POWER_PROFILES_OBJECT_PATH).await;
        let mut profiles_stream = subscribe(built_profiles.as_ref()).await;

        let had_streams = any_open(&upower_stream, &display_stream, &profiles_stream);
        while running.load(Ordering::Acquire) {
            if had_streams && !any_open(&upower_stream, &display_stream, &profiles_stream) {
                tracing::debug!("all power D-Bus streams closed; exiting power watcher");
                break;
            }
            tokio::select! {
                signal = next_change(&mut upower_stream) => match signal {
                    Some(_) => self.refresh_from_dbus(&conn).await,
                    None => upower_stream = None,
                },
                signal = next_change(&mut display_stream) => match signal {
                    Some(_) => self.refresh_from_dbus(&conn).await,
                    None => display_stream = None,
                },
                signal = next_change(&mut profiles_stream) => match signal {
                    Some(_) => self.refresh_from_dbus(&conn).await,
                    None => profiles_stream = None,
                },
                () = tokio::time::sleep(Duration::from_secs(30)) => {
                    if running.load(Ordering::Acquire) {
                        self.refresh_from_dbus(&conn).await;
                    }
                }
            }
        }
        *self.inner.connection.lock().await = None;
    }

    async fn connect_power_bus(&self) -> Option<Connection> {
        let conn = match Connection::system().await {
            Ok(c) => c,
            Err(err) => {
                tracing::debug!(error = %err, "system D-Bus unavailable; power service offline");
                return None;
            }
        };
        *self.inner.connection.lock().await = Some(conn.clone());
        let _ = self.probe_capabilities_with_conn(&conn).await;
        self.refresh_from_dbus(&conn).await;
        Some(conn)
    }

    async fn refresh_from_dbus(&self, conn: &Connection) {
        let mut available = false;
        let (on_battery, lid_closed) =
            match Proxy::new(conn, UPOWER_BUS_NAME, UPOWER_OBJECT_PATH, UPOWER_INTERFACE).await {
                Ok(up) => {
                    let on_bat = match up.get_property::<bool>("OnBattery").await {
                        Ok(v) => {
                            available = true;
                            v
                        }
                        Err(_) => false,
                    };
                    let lid = up
                        .get_property::<bool>("LidIsClosed")
                        .await
                        .unwrap_or(false);
                    (on_bat, lid)
                }
                Err(_) => (false, false),
            };

        let battery_opt = fetch_display_device(conn).await;
        if battery_opt.is_some() {
            available = true;
        }
        let battery = battery_opt.unwrap_or_default();
        if battery.is_present {
            let now = current_epoch_secs();
            self.maybe_record_usage_sample_async(
                BatteryUsageSample {
                    timestamp_secs: now,
                    percentage: battery.percentage,
                    charging: battery.state.is_charging_or_full(),
                    energy_rate_w: battery.energy_rate,
                },
                now,
            )
            .await;
        }

        let power_profiles = fetch_power_profiles(conn).await;
        if power_profiles.available {
            available = true;
        }

        let usage_24h = {
            let guard = self
                .inner
                .usage_history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.hourly_buckets(current_epoch_secs())
        };

        let next = PowerSnapshot {
            available,
            on_battery,
            battery,
            power_profiles,
            usage_24h,
            lid_closed,
            ..PowerSnapshot::default()
        };

        let svc = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = svc.apply_snapshot(next);
        })
        .await;
    }
}

async fn fetch_display_device(conn: &Connection) -> Option<BatterySnapshot> {
    let props_proxy = PropertiesProxy::builder(conn)
        .destination(UPOWER_BUS_NAME)
        .ok()?
        .path(UPOWER_DISPLAY_DEVICE_PATH)
        .ok()?
        .build()
        .await
        .ok()?;
    let iface = zbus::names::InterfaceName::try_from(UPOWER_DEVICE_INTERFACE).ok()?;
    let all = props_proxy.get_all(iface).await.ok()?;

    Some(BatterySnapshot {
        is_present: prop_bool(&all, "IsPresent").unwrap_or(false),
        percentage: prop_f64(&all, "Percentage")
            .unwrap_or(0.0)
            .clamp(0.0, 100.0),
        state: prop_u32(&all, "State")
            .map(BatteryState::from_upower_u32)
            .unwrap_or(BatteryState::Unknown),
        time_to_empty: prop_i64(&all, "TimeToEmpty").unwrap_or(0),
        time_to_full: prop_i64(&all, "TimeToFull").unwrap_or(0),
        energy: prop_f64(&all, "Energy").unwrap_or(0.0),
        energy_rate: prop_f64(&all, "EnergyRate").unwrap_or(0.0),
        energy_full: prop_f64(&all, "EnergyFull").unwrap_or(0.0),
        energy_full_design: prop_f64(&all, "EnergyFullDesign").unwrap_or(0.0),
        capacity: prop_f64(&all, "Capacity").unwrap_or(100.0),
    })
}

async fn fetch_power_profiles(conn: &Connection) -> PowerProfileSnapshot {
    let Ok(proxy) = Proxy::new(
        conn,
        POWER_PROFILES_BUS_NAME,
        POWER_PROFILES_OBJECT_PATH,
        POWER_PROFILES_INTERFACE,
    )
    .await
    else {
        return PowerProfileSnapshot::default();
    };

    let Ok(active_profile) = proxy.get_property::<String>("ActiveProfile").await else {
        return PowerProfileSnapshot::default();
    };
    let raw_profiles = proxy
        .get_property::<Vec<HashMap<String, OwnedValue>>>("Profiles")
        .await
        .unwrap_or_default();
    let profiles: Vec<String> = raw_profiles
        .into_iter()
        .filter_map(|entry| {
            entry
                .get("Profile")
                .and_then(|v| String::try_from(v.clone()).ok())
        })
        .collect();

    PowerProfileSnapshot {
        available: true,
        active_profile,
        profiles,
    }
}

fn prop_bool(map: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    bool::try_from(map.get(key)?).ok()
}

fn prop_u32(map: &HashMap<String, OwnedValue>, key: &str) -> Option<u32> {
    u32::try_from(map.get(key)?).ok()
}

fn prop_i64(map: &HashMap<String, OwnedValue>, key: &str) -> Option<i64> {
    i64::try_from(map.get(key)?).ok()
}

pub(super) fn prop_f64(map: &HashMap<String, OwnedValue>, key: &str) -> Option<f64> {
    f64::try_from(map.get(key)?).ok().filter(|v| v.is_finite())
}
