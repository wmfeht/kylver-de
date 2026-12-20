// SPDX-License-Identifier: MIT

use super::*;

async fn wait_for_shutdown(shutdown_rx: &mut watch::Receiver<bool>) {
    let _ = shutdown_rx.wait_for(|&stop| stop).await;
}

async fn next_stream_item<S>(stream: &mut S) -> Option<S::Item>
where
    S: Stream + Unpin,
{
    poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

async fn next_opt_stream_item<S>(stream: &mut Option<S>) -> Option<S::Item>
where
    S: Stream + Unpin,
{
    match stream.as_mut() {
        Some(s) => next_stream_item(s).await,
        None => std::future::pending().await,
    }
}

fn emit_event(
    event_tx: &mpsc::Sender<LogindEvent>,
    waker: Option<&WakeCallback>,
    event: LogindEvent,
) {
    let _ = event_tx.send(event);
    if let Some(cb) = waker {
        cb();
    }
}

async fn acquire_inhibitor(
    manager: &Proxy<'_>,
    what: &str,
    why: &str,
    mode: &str,
) -> zbus::Result<OwnedFd> {
    match tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        manager.call::<_, _, OwnedFd>("Inhibit", &(what, INHIBIT_WHO, why, mode)),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => Err(zbus::Error::Failure(format!(
            "timed out acquiring systemd-logind {mode} inhibitor for {what}"
        ))),
    }
}

async fn discover_session_path(manager: &Proxy<'_>) -> OwnedObjectPath {
    let pid = std::process::id();
    if let Ok(Ok(path)) = tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        manager.call::<_, _, OwnedObjectPath>("GetSessionByPID", &(pid,)),
    )
    .await
    {
        debug!(pid, path = path.as_str(), "resolved logind session by PID");
        return path;
    }

    if let Some(session_id) = std::env::var("XDG_SESSION_ID")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        && let Ok(Ok(path)) = tokio::time::timeout(
            LOGIND_CONNECT_TIMEOUT,
            manager.call::<_, _, OwnedObjectPath>("GetSession", &(session_id.as_str(),)),
        )
        .await
    {
        debug!(
            session_id = %session_id,
            path = path.as_str(),
            "resolved logind session via $XDG_SESSION_ID"
        );
        return path;
    }

    debug!(
        path = LOGIND_SESSION_AUTO_PATH,
        "falling back to /org/freedesktop/login1/session/auto"
    );
    OwnedObjectPath::try_from(LOGIND_SESSION_AUTO_PATH).unwrap_or_else(|_| {
        OwnedObjectPath::from(zbus::zvariant::ObjectPath::from_static_str_unchecked("/"))
    })
}

async fn connect(
    address: Address,
    shutdown: &mut watch::Receiver<bool>,
    settled: &AtomicBool,
) -> Option<Connection> {
    let builder = match zbus::connection::Builder::address(address) {
        Ok(b) => b,
        Err(err) => {
            debug!(error = %err, "failed to create system D-Bus builder; logind bridge offline");
            settled.store(true, Ordering::Release);
            return None;
        }
    };

    let conn: Connection = tokio::select! {
        () = wait_for_shutdown(shutdown) => {
            settled.store(true, Ordering::Release);
            return None;
        }
        res = tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, builder.build()) => {
            match res {
                Ok(Ok(conn)) => conn,
                Ok(Err(err)) => {
                    debug!(error = %err, "system D-Bus unreachable; LogindBridge continuing offline");
                    settled.store(true, Ordering::Release);
                    return None;
                }
                Err(_) => {
                    warn!(
                        timeout_ms = LOGIND_CONNECT_TIMEOUT.as_millis(),
                        "timed out connecting to system D-Bus; LogindBridge continuing offline"
                    );
                    settled.store(true, Ordering::Release);
                    return None;
                }
            }
        }
    };
    Some(conn)
}

async fn manager_proxy(conn: &Connection, settled: &AtomicBool) -> Option<Proxy<'static>> {
    let manager_builder = match zbus::proxy::Builder::<Proxy<'static>>::new(conn)
        .destination(LOGIND_BUS_NAME)
        .and_then(|b| b.path(LOGIND_MANAGER_PATH))
        .and_then(|b| b.interface(LOGIND_MANAGER_INTERFACE))
    {
        Ok(b) => b.cache_properties(CacheProperties::No),
        Err(err) => {
            warn!(error = %err, "failed to configure logind Manager proxy; continuing offline");
            settled.store(true, Ordering::Release);
            return None;
        }
    };

    let manager: Proxy<'static> =
        match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, manager_builder.build()).await {
            Ok(Ok(proxy)) => proxy,
            Ok(Err(err)) => {
                debug!(error = %err, "failed to build logind Manager proxy; continuing offline");
                settled.store(true, Ordering::Release);
                return None;
            }
            Err(_) => {
                warn!("timed out building logind Manager proxy; continuing offline");
                settled.store(true, Ordering::Release);
                return None;
            }
        };
    Some(manager)
}

async fn initial_sleep_inhibitor(
    manager: &Proxy<'_>,
    shutdown: &mut watch::Receiver<bool>,
    settled: &AtomicBool,
) -> Option<OwnedFd> {
    tokio::select! {
        () = wait_for_shutdown(shutdown) => {
            settled.store(true, Ordering::Release);
            None
        }
        res = acquire_inhibitor(manager, "sleep", SLEEP_INHIBIT_WHY, "delay") => {
            match res {
                Ok(fd) => Some(fd),
                Err(err) => {
                    debug!(
                        error = %err,
                        "org.freedesktop.login1 unavailable or sleep Inhibit failed; LogindBridge offline"
                    );
                    settled.store(true, Ordering::Release);
                    None
                }
            }
        }
    }
}

async fn initial_hardware_inhibitor(manager: &Proxy<'_>, config: LogindConfig) -> Option<OwnedFd> {
    let what = config.hardware_inhibit_what()?;
    match acquire_inhibitor(manager, what, HARDWARE_INHIBIT_WHY, "block").await {
        Ok(fd) => {
            debug!(
                what,
                "acquired systemd-logind hardware switch block inhibitor"
            );
            Some(fd)
        }
        Err(err) => {
            warn!(
                what,
                error = %err,
                "failed to acquire hardware switch block inhibitor; continuing with sleep lock"
            );
            None
        }
    }
}

struct Inhibitors {
    hardware: Option<OwnedFd>,
    sleep: Option<OwnedFd>,
}

impl Inhibitors {
    fn release(self) {
        drop(self.sleep);
        drop(self.hardware);
    }
}

struct Signals {
    unlock: Option<SignalStream<'static>>,
    lock: Option<SignalStream<'static>>,
    properties: Option<PropertiesChangedStream>,
    sleep: SignalStream<'static>,
}

pub(super) async fn run_logind_task(address: Address, mut ctx: LogindTaskContext) {
    let Some(conn) = connect(address, &mut ctx.shutdown_rx, &ctx.startup_settled).await else {
        return;
    };
    let Some(manager) = manager_proxy(&conn, &ctx.startup_settled).await else {
        return;
    };
    let Some(fd) =
        initial_sleep_inhibitor(&manager, &mut ctx.shutdown_rx, &ctx.startup_settled).await
    else {
        return;
    };
    let sleep_inhibitor = Some(fd);
    let hw_inhibitor = initial_hardware_inhibitor(&manager, ctx.config).await;
    let mut inhibitors = Inhibitors {
        sleep: sleep_inhibitor,
        hardware: hw_inhibitor,
    };
    let session_path = discover_session_path(&manager).await;

    let prepare_for_sleep_stream = match tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        manager.receive_signal("PrepareForSleep"),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => {
            warn!(error = %err, "failed to subscribe to PrepareForSleep; LogindBridge offline");
            inhibitors.release();
            ctx.startup_settled.store(true, Ordering::Release);
            return;
        }
        Err(_) => {
            warn!("timed out subscribing to PrepareForSleep; LogindBridge offline");
            inhibitors.release();
            ctx.startup_settled.store(true, Ordering::Release);
            return;
        }
    };

    // Subscribe to `PropertiesChanged` on `/org/freedesktop/login1` BEFORE reading the initial
    // `LidClosed` property so no transition between the initial query and subscription is lost.
    let mut props_changed_stream = subscribe_manager_properties_changed(&conn).await;
    let initial_lid_closed = if props_changed_stream.is_some() {
        query_lid_closed(&manager).await
    } else {
        None
    };
    if initial_lid_closed.is_none() {
        props_changed_stream = None;
    }

    let (lock_stream, unlock_stream) = subscribe_session_lock_signals(&conn, &session_path).await;

    announce_connection(&ctx, &session_path, initial_lid_closed);
    let mut signals = Signals {
        unlock: unlock_stream,
        lock: lock_stream,
        properties: props_changed_stream,
        sleep: prepare_for_sleep_stream,
    };
    process_events(&mut ctx, &manager, &mut signals, &mut inhibitors).await;
    inhibitors.release();
    ctx.connected.store(false, Ordering::Release);
    emit_event(&ctx.event_tx, ctx.waker.as_ref(), LogindEvent::Disconnected);
    drop(conn);
}

fn announce_connection(
    ctx: &LogindTaskContext,
    session_path: &OwnedObjectPath,
    initial_lid_closed: Option<bool>,
) {
    ctx.connected.store(true, Ordering::Release);
    ctx.startup_settled.store(true, Ordering::Release);
    info!(
        session_path = session_path.as_str(),
        lock_on_sleep = ctx.config.lock_on_sleep,
        hw_inhibit = ctx.config.hardware_inhibit_what().unwrap_or("none"),
        initial_lid_closed = ?initial_lid_closed,
        "kylver systemd-logind bridge active"
    );
    emit_event(
        &ctx.event_tx,
        ctx.waker.as_ref(),
        LogindEvent::Connected {
            session_path: session_path.as_str().to_owned(),
        },
    );
    if let Some(closed) = initial_lid_closed {
        emit_event(
            &ctx.event_tx,
            ctx.waker.as_ref(),
            LogindEvent::LidClosedSynced(closed),
        );
    }
}

async fn process_events(
    ctx: &mut LogindTaskContext,
    manager: &Proxy<'static>,
    signals: &mut Signals,
    inhibitors: &mut Inhibitors,
) {
    loop {
        tokio::select! {
            () = wait_for_shutdown(&mut ctx.shutdown_rx) => {
                debug!("shutting down kylver systemd-logind bridge task");
                break;
            }
            maybe_ctrl = ctx.control_rx.recv() => {
                let Some(ctrl) = maybe_ctrl else {
                    break;
                };
                if matches!(ctrl, LogindControl::QueryLidClosed) {
                    refresh_lid(ctx, manager, signals.properties.as_ref(), LidRefresh::OnDemand).await;
                    continue;
                }
                handle_logind_control(manager, ctrl, &mut inhibitors.sleep, &mut inhibitors.hardware).await;
            }
            maybe_sleep = next_stream_item(&mut signals.sleep) => {
                let Some(msg) = maybe_sleep else {
                    debug!("PrepareForSleep signal stream ended; LogindBridge going offline");
                    break;
                };
                handle_sleep(ctx, manager, signals.properties.as_ref(), &msg).await;
            }
            maybe_props = next_opt_stream_item(&mut signals.properties) => {
                let Some(signal) = maybe_props else {
                    debug!("logind PropertiesChanged signal stream ended; falling back to libinput lid state");
                    signals.properties = None;
                    emit_event(
                        &ctx.event_tx,
                        ctx.waker.as_ref(),
                        LogindEvent::LidMonitoringUnavailable,
                    );
                    continue;
                };
                handle_properties(ctx, manager, &signal).await;
            }
            maybe_lock = next_opt_stream_item(&mut signals.lock) => {
                if maybe_lock.is_some() {
                    info!("received org.freedesktop.login1.Session.Lock");
                    emit_event(&ctx.event_tx, ctx.waker.as_ref(), LogindEvent::Lock);
                } else {
                    signals.lock = None;
                }
            }
            maybe_unlock = next_opt_stream_item(&mut signals.unlock) => {
                if maybe_unlock.is_some() {
                    info!("received org.freedesktop.login1.Session.Unlock");
                    emit_event(&ctx.event_tx, ctx.waker.as_ref(), LogindEvent::Unlock);
                } else {
                    signals.unlock = None;
                }
            }
        }
    }
}

enum LidRefresh {
    OnDemand,
    Resume,
}

async fn refresh_lid(
    ctx: &LogindTaskContext,
    manager: &Proxy<'_>,
    properties: Option<&PropertiesChangedStream>,
    reason: LidRefresh,
) {
    if properties.is_some()
        && let Some(closed) = query_lid_closed(manager).await
    {
        match reason {
            LidRefresh::OnDemand => debug!(
                lid_closed = closed,
                "re-synced org.freedesktop.login1.Manager.LidClosed on demand"
            ),
            LidRefresh::Resume => debug!(
                lid_closed = closed,
                "re-synced org.freedesktop.login1.Manager.LidClosed after system resume"
            ),
        }
        emit_event(
            &ctx.event_tx,
            ctx.waker.as_ref(),
            LogindEvent::LidClosedSynced(closed),
        );
    }
}

async fn handle_sleep(
    ctx: &LogindTaskContext,
    manager: &Proxy<'_>,
    properties: Option<&PropertiesChangedStream>,
    msg: &zbus::Message,
) {
    match msg.body().deserialize::<bool>() {
        Ok(before_sleep) => {
            info!(
                before_sleep,
                "received org.freedesktop.login1.Manager.PrepareForSleep"
            );
            if !before_sleep {
                refresh_lid(ctx, manager, properties, LidRefresh::Resume).await;
            }
            emit_event(
                &ctx.event_tx,
                ctx.waker.as_ref(),
                LogindEvent::PrepareForSleep(before_sleep),
            );
        }
        Err(err) => {
            warn!(error = %err, "failed to deserialize PrepareForSleep signal argument");
        }
    }
}

async fn handle_properties(
    ctx: &LogindTaskContext,
    manager: &Proxy<'_>,
    signal: &zbus::fdo::PropertiesChanged,
) {
    let args = match signal.args() {
        Ok(args) => args,
        Err(err) => {
            warn!(
                error = %err,
                "failed to deserialize logind PropertiesChanged signal arguments"
            );
            return;
        }
    };
    match parse_logind_lid_closed_properties_changed(
        args.interface_name().as_str(),
        args.changed_properties(),
        args.invalidated_properties(),
    ) {
        LidClosedPropertyChange::Value(closed) => {
            info!(
                lid_closed = closed,
                "received org.freedesktop.login1.Manager.LidClosed property change"
            );
            emit_event(
                &ctx.event_tx,
                ctx.waker.as_ref(),
                LogindEvent::LidClosedChanged(closed),
            );
        }
        LidClosedPropertyChange::Invalidated => {
            if let Some(closed) = query_lid_closed(manager).await {
                info!(
                    lid_closed = closed,
                    "re-queried invalidated org.freedesktop.login1.Manager.LidClosed property"
                );
                emit_event(
                    &ctx.event_tx,
                    ctx.waker.as_ref(),
                    LogindEvent::LidClosedChanged(closed),
                );
            }
        }
        LidClosedPropertyChange::Ignored => {}
    }
}

async fn subscribe_manager_properties_changed(
    conn: &Connection,
) -> Option<PropertiesChangedStream> {
    let builder = match PropertiesProxy::builder(conn)
        .destination(LOGIND_BUS_NAME)
        .and_then(|b| b.path(LOGIND_MANAGER_PATH))
    {
        Ok(b) => b.cache_properties(CacheProperties::No),
        Err(err) => {
            warn!(
                error = %err,
                "failed to configure logind PropertiesProxy; falling back to libinput lid state"
            );
            return None;
        }
    };

    let props = match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, builder.build()).await {
        Ok(Ok(proxy)) => proxy,
        Ok(Err(err)) => {
            warn!(
                error = %err,
                "failed to build logind PropertiesProxy; falling back to libinput lid state"
            );
            return None;
        }
        Err(_) => {
            warn!("timed out building logind PropertiesProxy; falling back to libinput lid state");
            return None;
        }
    };

    match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, props.receive_properties_changed()).await {
        Ok(Ok(stream)) => Some(stream),
        Ok(Err(err)) => {
            warn!(
                error = %err,
                "failed to subscribe to logind PropertiesChanged; falling back to libinput lid state"
            );
            None
        }
        Err(_) => {
            warn!(
                "timed out subscribing to logind PropertiesChanged; falling back to libinput lid state"
            );
            None
        }
    }
}

async fn query_lid_closed(manager: &Proxy<'_>) -> Option<bool> {
    match tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        manager.get_property::<bool>(LOGIND_LID_CLOSED_PROPERTY),
    )
    .await
    {
        Ok(Ok(closed)) => Some(closed),
        Ok(Err(err)) => {
            debug!(
                error = %err,
                "failed to read org.freedesktop.login1.Manager.LidClosed property"
            );
            None
        }
        Err(_) => {
            warn!("timed out reading org.freedesktop.login1.Manager.LidClosed property");
            None
        }
    }
}

async fn subscribe_session_lock_signals(
    conn: &Connection,
    session_path: &OwnedObjectPath,
) -> (Option<SignalStream<'static>>, Option<SignalStream<'static>>) {
    let session_builder = match zbus::proxy::Builder::<Proxy<'_>>::new(conn)
        .destination(LOGIND_BUS_NAME)
        .and_then(|b| b.path(session_path.clone()))
        .and_then(|b| b.interface(LOGIND_SESSION_INTERFACE))
    {
        Ok(b) => b.cache_properties(CacheProperties::No),
        Err(err) => {
            warn!(
                path = session_path.as_str(),
                error = %err,
                "failed to configure logind Session proxy"
            );
            return (None, None);
        }
    };

    let session: Proxy<'_> =
        match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, session_builder.build()).await {
            Ok(Ok(proxy)) => proxy,
            Ok(Err(err)) => {
                warn!(
                    path = session_path.as_str(),
                    error = %err,
                    "failed to build logind Session proxy"
                );
                return (None, None);
            }
            Err(_) => {
                warn!(
                    path = session_path.as_str(),
                    "timed out building logind Session proxy"
                );
                return (None, None);
            }
        };

    let lock_stream =
        match tokio::time::timeout(LOGIND_CONNECT_TIMEOUT, session.receive_signal("Lock")).await {
            Ok(Ok(stream)) => Some(stream),
            Ok(Err(err)) => {
                warn!(error = %err, "failed to subscribe to logind Session.Lock");
                None
            }
            Err(_) => {
                warn!("timed out subscribing to logind Session.Lock");
                None
            }
        };

    let unlock_stream = match tokio::time::timeout(
        LOGIND_CONNECT_TIMEOUT,
        session.receive_signal("Unlock"),
    )
    .await
    {
        Ok(Ok(stream)) => Some(stream),
        Ok(Err(err)) => {
            warn!(error = %err, "failed to subscribe to logind Session.Unlock");
            None
        }
        Err(_) => {
            warn!("timed out subscribing to logind Session.Unlock");
            None
        }
    };

    (lock_stream, unlock_stream)
}

fn spawn_power_rpc(manager: &Proxy<'static>, method: &'static str) {
    let manager = manager.clone();
    tokio::spawn(async move {
        if let Err(err) = manager.call::<_, _, ()>(method, &(true,)).await {
            warn!(
                method,
                error = %err,
                "org.freedesktop.login1.Manager power RPC failed"
            );
        }
    });
}

async fn handle_logind_control(
    manager: &Proxy<'static>,
    ctrl: LogindControl,
    sleep_inhibitor: &mut Option<OwnedFd>,
    hw_inhibitor: &mut Option<OwnedFd>,
) {
    match ctrl {
        LogindControl::ReleaseSleepInhibitor => {
            if sleep_inhibitor.take().is_some() {
                debug!("released systemd-logind sleep delay inhibitor FD");
            }
        }
        LogindControl::ReacquireSleepInhibitor => reacquire_sleep(manager, sleep_inhibitor).await,
        LogindControl::UpdateHardwareInhibitor(what) => {
            update_hardware(manager, hw_inhibitor, what).await
        }
        LogindControl::QueryLidClosed => {}
        LogindControl::Suspend => spawn_power_rpc(manager, "Suspend"),
        LogindControl::Reboot => spawn_power_rpc(manager, "Reboot"),
        LogindControl::PowerOff => spawn_power_rpc(manager, "PowerOff"),
    }
}

async fn reacquire_sleep(manager: &Proxy<'_>, sleep_inhibitor: &mut Option<OwnedFd>) {
    if sleep_inhibitor.is_none() {
        match acquire_inhibitor(manager, "sleep", SLEEP_INHIBIT_WHY, "delay").await {
            Ok(fd) => {
                *sleep_inhibitor = Some(fd);
                debug!("reacquired systemd-logind sleep delay inhibitor FD");
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to reacquire systemd-logind sleep delay inhibitor FD"
                );
            }
        }
    }
}

async fn update_hardware(
    manager: &Proxy<'_>,
    hw_inhibitor: &mut Option<OwnedFd>,
    what: Option<&str>,
) {
    if let Some(what_str) = what {
        // Acquire the replacement inhibitor FD before dropping the previous one so
        // lid/power switches are never briefly uninhibited during config updates.
        match acquire_inhibitor(manager, what_str, HARDWARE_INHIBIT_WHY, "block").await {
            Ok(fd) => {
                *hw_inhibitor = Some(fd);
                debug!(
                    what = what_str,
                    "reconfigured systemd-logind hardware switch block inhibitor"
                );
            }
            Err(err) => {
                warn!(
                    what = what_str,
                    error = %err,
                    "failed to update hardware switch block inhibitor; retaining previous inhibitor"
                );
            }
        }
    } else {
        *hw_inhibitor = None;
    }
}
