// SPDX-License-Identifier: MIT

use super::*;

struct MockDdcProvider {
    displays: Mutex<BTreeMap<String, (u32, u32)>>,
    writes: Mutex<Vec<(String, u32)>>,
}

impl MockDdcProvider {
    fn new(entries: impl IntoIterator<Item = (&'static str, u32, u32)>) -> Self {
        let map = entries
            .into_iter()
            .map(|(k, bus, pct)| (k.to_owned(), (bus, pct)))
            .collect();
        Self {
            displays: Mutex::new(map),
            writes: Mutex::new(Vec::new()),
        }
    }

    fn writes(&self) -> Vec<(String, u32)> {
        self.writes.lock().expect("writes lock").clone()
    }
}

impl DdcBrightnessProvider for MockDdcProvider {
    fn read_external(&self, output: &OutputBrightnessHint) -> Option<(u32, u32)> {
        let guard = self.displays.lock().expect("displays lock");
        guard
            .get(output.effective_connector())
            .or_else(|| guard.get(output.effective_output_name()))
            .copied()
    }

    fn write_external(&self, output_name: &str, percent: u32) -> Result<u32, String> {
        let mut guard = self.displays.lock().expect("displays lock");
        let Some((bus, cur)) = guard.get_mut(output_name) else {
            return Err(format!("unknown external display `{output_name}`"));
        };
        *cur = percent;
        let bus_idx = *bus;
        self.writes
            .lock()
            .expect("writes lock")
            .push((output_name.to_owned(), percent));
        Ok(bus_idx)
    }
}

#[test]
fn dispatches_per_monitor_brightness_across_sysfs_internal_and_mock_ddc_external() {
    let bl_dir = TempDir::new().expect("backlight tempdir");
    let intel = bl_dir.path().join("intel_backlight");
    fs::create_dir_all(&intel).expect("mkdir intel_backlight");
    fs::write(intel.join("brightness"), "700\n").expect("write cur");
    fs::write(intel.join("max_brightness"), "1000\n").expect("write max");

    let ddc = MockDdcProvider::new([("DP-1", 7, 45)]);
    check_mixed_outputs(&bl_dir, &ddc);

    // `None` targets internal sysfs backlight (preserving `set_backlight_percent` semantics).
    let none_set = set_monitor_brightness_in(bl_dir.path(), &ddc, None, 55)
        .expect("set_monitor_brightness None");
    assert!(none_set.available);
    assert_eq!(none_set.percent, 55);
    assert_eq!(none_set.device.as_deref(), Some("intel_backlight"));
    assert_raw_panel_level(&intel, "550");

    // Explicit internal output name clamps `0 -> 1` and writes sysfs.
    let internal_set = set_monitor_brightness_in(bl_dir.path(), &ddc, Some("eDP-1"), 0)
        .expect("set_monitor_brightness eDP-1");
    assert_eq!(internal_set.output_name, "eDP-1");
    assert_eq!(internal_set.percent, 1);
    assert_raw_panel_level(&intel, "10");

    // External output name clamps `150 -> 100` and dispatches to mock DDC provider.
    let ext_set = set_monitor_brightness_in(bl_dir.path(), &ddc, Some("DP-1"), 150)
        .expect("set_monitor_brightness DP-1");
    assert_eq!(
        ext_set,
        MonitorBrightnessEntry {
            output_name: "DP-1".to_owned(),
            backend: BrightnessBackend::DdcCi { bus: 7 },
            available: true,
            percent: 100,
            device: Some("i2c-7".to_owned()),
        }
    );
    assert_eq!(ddc.writes(), vec![("DP-1".to_owned(), 100)]);

    // Unknown external output returns error without touching sysfs.
    assert!(set_monitor_brightness_in(bl_dir.path(), &ddc, Some("HDMI-A-1"), 50).is_err());
}

#[tokio::test]
async fn monitor_brightness_service_implements_ddc_provider_and_entries_api() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    let intel = bl_dir.path().join("intel_backlight");
    fs::create_dir_all(&intel).expect("mkdir intel");
    fs::write(intel.join("brightness"), "800\n").expect("write cur");
    fs::write(intel.join("max_brightness"), "1000\n").expect("write max");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-9")).expect("mkdir ddc");

    let transport = Arc::new(InMemoryDdcTransport::new().with_bus(9, 60));
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(5),
        Some(tokio::runtime::Handle::current()),
    );

    let outputs = vec![sample_output("eDP-1", true), sample_output("DP-1", false)];
    let _ = service.discover_and_refresh(&outputs).await;

    let entries = service.entries();
    assert_eq!(entries.len(), 2);
    let external = &entries[0];
    assert_eq!(external.output_name, "DP-1");
    assert_eq!(external.backend, BrightnessBackend::DdcCi { bus: 9 });
    assert_device_level(external, "i2c-9", 60);
    let internal = &entries[1];
    assert_eq!(internal.output_name, "eDP-1");
    assert_device_level(internal, "intel_backlight", 80);

    // Use MonitorBrightnessService directly as a DdcBrightnessProvider.
    let hints: Vec<OutputBrightnessHint> = outputs.iter().map(OutputBrightnessHint::from).collect();
    let combined = read_all_monitor_brightness_in(&hints, bl_dir.path(), &service);
    assert_output_level(&combined[0], "eDP-1", 80);
    assert_output_level(&combined[1], "DP-1", 60);

    // `service.set_monitor_brightness(None, 50)` updates internal panel.
    let updated_internal = service
        .set_monitor_brightness(None, 50)
        .expect("set None -> internal");
    assert_output_level(&updated_internal, "eDP-1", 50);

    // `service.set_monitor_brightness(Some("DP-1"), 35)` updates external DDC/CI display.
    let updated_ext = service
        .set_monitor_brightness(Some("DP-1"), 35)
        .expect("set DP-1");
    assert_output_level(&updated_ext, "DP-1", 35);
    assert_eq!(updated_ext.device.as_deref(), Some("i2c-9"));

    service.stop();
}

#[test]
fn ddc_write_debouncer_coalesces_slider_drags_and_clamps_values() {
    let debouncer = DdcWriteDebouncer::with_default_window();
    assert_eq!(debouncer.window(), Duration::from_millis(250));

    let t0 = Instant::now();
    // First write dispatches immediately and clamps 0 -> 1.
    assert_eq!(debouncer.record_at("DP-1", 0, t0), Some(1));
    assert_eq!(debouncer.pending_value("DP-1"), None);

    drag_slider(&debouncer, t0);
    assert_eq!(
        debouncer.take_pending_ready_at("DP-1", t0 + Duration::from_millis(200)),
        None
    );

    // Once 250ms elapses, pending value flushes cleanly.
    assert_eq!(
        debouncer.take_pending_ready_at("DP-1", t0 + Duration::from_millis(250)),
        Some(100)
    );
    assert_eq!(debouncer.pending_value("DP-1"), None);
}

#[tokio::test]
async fn write_external_rejects_sysfs_connector_without_mutating_backlight() {
    let drm_dir = TempDir::new().expect("drm tempdir");
    let bl_dir = TempDir::new().expect("bl tempdir");
    let intel = bl_dir.path().join("intel_backlight");
    fs::create_dir_all(&intel).expect("mkdir intel");
    let brightness_file = intel.join("brightness");
    fs::write(&brightness_file, "800\n").expect("write cur");
    fs::write(intel.join("max_brightness"), "1000\n").expect("write max");

    let transport = Arc::new(InMemoryDdcTransport::new());
    let service = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport,
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(5),
        Some(tokio::runtime::Handle::current()),
    );

    let _ = service
        .discover_and_refresh(&[sample_output("eDP-1", true)])
        .await;

    let err = service
        .write_external("eDP-1", 25)
        .expect_err("write_external on Sysfs connector must fail");
    assert!(
        err.contains("sysfs"),
        "expected sysfs backend error, got: {err}"
    );
    assert_panel_untouched(&service, &brightness_file);

    // Unknown connector must also fail cleanly.
    assert!(service.write_external("DP-99", 50).is_err());

    service.stop();
}

fn check_mixed_outputs(bl_dir: &TempDir, ddc: &MockDdcProvider) {
    let hints = vec![
        OutputBrightnessHint {
            output_name: "eDP-1".to_owned(),
            connector: "eDP-1".to_owned(),
            is_internal: true,
            edid_serial: None,
        },
        OutputBrightnessHint {
            output_name: "DP-1".to_owned(),
            connector: "DP-1".to_owned(),
            is_internal: false,
            edid_serial: Some("SER123".to_owned()),
        },
        OutputBrightnessHint {
            output_name: "HDMI-A-1".to_owned(),
            connector: "HDMI-A-1".to_owned(),
            is_internal: false,
            edid_serial: None,
        },
    ];

    let entries = read_all_monitor_brightness_in(&hints, bl_dir.path(), ddc);
    assert_eq!(entries.len(), 3);
    assert_eq!(
        entries[0],
        MonitorBrightnessEntry {
            output_name: "eDP-1".to_owned(),
            backend: BrightnessBackend::Sysfs {
                device: "intel_backlight".to_owned(),
            },
            available: true,
            percent: 70,
            device: Some("intel_backlight".to_owned()),
        }
    );
    assert_eq!(
        entries[1],
        MonitorBrightnessEntry {
            output_name: "DP-1".to_owned(),
            backend: BrightnessBackend::DdcCi { bus: 7 },
            available: true,
            percent: 45,
            device: Some("i2c-7".to_owned()),
        }
    );
    assert_eq!(
        entries[2],
        MonitorBrightnessEntry {
            output_name: "HDMI-A-1".to_owned(),
            backend: BrightnessBackend::Unavailable,
            available: false,
            percent: 100,
            device: None,
        }
    );
}

fn assert_raw_panel_level(intel: &Path, expected: &str) {
    assert_eq!(
        fs::read_to_string(intel.join("brightness"))
            .expect("read brightness")
            .trim(),
        expected
    );
}

fn assert_device_level(entry: &MonitorBrightnessEntry, device: &str, percent: u32) {
    assert_eq!(entry.device.as_deref(), Some(device));
    assert_eq!(entry.percent, percent);
}
fn assert_output_level(entry: &MonitorBrightnessEntry, name: &str, percent: u32) {
    assert_eq!(entry.output_name, name);
    assert_eq!(entry.percent, percent);
}

fn drag_slider(debouncer: &DdcWriteDebouncer, t0: Instant) {
    // Rapid slider updates inside 250ms coalesce to the latest clamped value.
    assert_eq!(
        debouncer.record_at("DP-1", 40, t0 + Duration::from_millis(50)),
        None
    );
    assert_eq!(
        debouncer.record_at("DP-1", 120, t0 + Duration::from_millis(120)),
        None
    );
    assert_eq!(debouncer.pending_value("DP-1"), Some(100));
}

fn assert_panel_untouched(service: &MonitorBrightnessService, brightness_file: &Path) {
    // Sysfs brightness file and cached percentage must remain untouched.
    assert_eq!(
        fs::read_to_string(brightness_file)
            .expect("read brightness")
            .trim(),
        "800"
    );
    assert_eq!(
        service.get_cached("eDP-1").expect("cached eDP-1").percent,
        80
    );
}
