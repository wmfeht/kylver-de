// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn slice_revisions_tracks_bumps_and_selective_changes() {
    let initial = SliceRevisions::initial();
    assert_eq!(initial.get(ServiceSlice::Compositor), 1);
    assert!(initial.changed_slices(&initial).is_empty());
    assert!(!initial.any_changed(&initial, &ServiceSlice::ALL));

    let mut next = initial;
    next.bump(ServiceSlice::Theme);
    next.bump(ServiceSlice::Launcher);
    assert_eq!(next.get(ServiceSlice::Theme), 2);
    assert_eq!(next.get(ServiceSlice::Launcher), 2);
    assert_eq!(next.get(ServiceSlice::Clock), 1);
    assert_changed_domains(&next, &initial);
}

fn assert_changed_domains(next: &SliceRevisions, initial: &SliceRevisions) {
    assert_eq!(
        next.changed_slices(initial),
        vec![ServiceSlice::Theme, ServiceSlice::Launcher]
    );
    assert!(next.any_changed(initial, &[ServiceSlice::Theme]));
    assert!(!next.any_changed(initial, &[ServiceSlice::Clock, ServiceSlice::Config]));
}

fn single_window() -> CompositorSnapshot {
    CompositorSnapshot {
        wayland_display: "wayland-1".to_owned(),
        xwayland_display: None,
        available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
        focused_window_id: Some(55),
        shell_connected: true,
        theme_name: "kylver-dark".to_owned(),
        roundness_percent: 100,
        windows: vec![WindowSummary {
            id: 55,
            app_id: "foot".to_owned(),
            title: "Shell".to_owned(),
            workspace_id: 2,
            focused: true,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [0, 0, 800, 600],
            ..WindowSummary::default()
        }],
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 2,
            active_layout: "master".to_owned(),
            workspaces: vec![WorkspaceSnapshot {
                id: 2,
                name: "2".to_owned(),
                layout_id: "master".to_owned(),
                window_count: 1,
                active: true,
                urgent: false,
            }],
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        panels: Vec::new(),
        capture: CaptureStatusSnapshot::default(),
        overview: None,
        compositor_fps: 0,
        compositor_cpu_tenths: 0,
        ..CompositorSnapshot::default()
    }
}

#[test]
fn service_hub_selective_slice_wakeups_and_compositor_updates() {
    let hub = ServiceHub::offline();
    let comp_hits = count_wakeups(&hub, &[ServiceSlice::Compositor]);
    let launcher_hits = count_wakeups(&hub, &[ServiceSlice::Launcher]);
    let check_window_wakeups = |compositor, launcher| {
        assert_eq!(comp_hits.load(Ordering::Acquire), compositor);
        assert_eq!(launcher_hits.load(Ordering::Acquire), launcher);
    };
    let comp_and_launcher_hits =
        count_wakeups(&hub, &[ServiceSlice::Compositor, ServiceSlice::Launcher]);
    let theme_hits = count_wakeups(&hub, &[ServiceSlice::Theme]);
    let all_hits = Arc::new(AtomicUsize::new(0));
    let a_cb = Arc::clone(&all_hits);
    hub.subscribe(move |_| {
        a_cb.fetch_add(1, Ordering::AcqRel);
    });

    let mut proto = single_window();
    // Window list changed from empty -> 1 window: both Compositor and Launcher slices bump,
    // while dual/all subscribers fire exactly once (no double notification).
    hub.update_compositor_snapshot(proto.clone());
    check_window_wakeups(1, 1);
    assert_eq!(comp_and_launcher_hits.load(Ordering::Acquire), 1);
    assert_eq!(theme_hits.load(Ordering::Acquire), 0);
    assert_eq!(all_hits.load(Ordering::Acquire), 1);

    // Identical compositor snapshot must not spuriously notify.
    hub.update_compositor_snapshot(proto.clone());
    check_window_wakeups(1, 1);

    // Layout-only change with identical open windows wakes Compositor, NOT Launcher.
    proto.outputs[0].active_layout = "dwindle".to_owned();
    hub.update_compositor_snapshot(proto);
    check_window_wakeups(2, 1);
    assert_eq!(comp_and_launcher_hits.load(Ordering::Acquire), 2);
    assert_eq!(all_hits.load(Ordering::Acquire), 2);

    assert_active_layout(&hub.snapshot());

    // Theme TOML update wakes Theme subscriber only, not Compositor or Launcher.
    let updated_theme = hub
        .apply_theme_toml("preset = \"tokyo-night\"\nroundness = 140\n")
        .expect("apply theme toml");
    assert_eq!(updated_theme.active_preset, "tokyo-night");
    check_window_wakeups(2, 1);
    assert_eq!(theme_hits.load(Ordering::Acquire), 1);
    assert_eq!(all_hits.load(Ordering::Acquire), 3);

    assert_invalid_pins(&hub, &launcher_hits);
}

fn assert_active_layout(snap: &ShellSnapshot) {
    assert_eq!(snap.compositor.active_workspace_id(), 2);
    assert_eq!(snap.compositor.active_layout_icon(), "layout-grid");
    let windows = &snap.launcher.open_windows;
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].window_id, 55);
}

fn assert_invalid_pins(hub: &ServiceHub, launcher_hits: &AtomicUsize) {
    // Invalid toggle_pin IDs must be no-ops without bumping Launcher.
    for (id, message) in [
        ("", "empty toggle_pin"),
        ("   ", "blank toggle_pin"),
        ("root", "root toggle_pin"),
    ] {
        assert!(!hub.toggle_pin(id).expect(message));
    }
    assert_eq!(launcher_hits.load(Ordering::Acquire), 1);
}

#[test]
fn minimized_windows_remain_searchable_without_silencing_notifications() {
    let hub = ServiceHub::offline();
    hub.update_compositor_snapshot(CompositorSnapshot {
        windows: vec![WindowSummary {
            id: 61,
            title: "Paused movie".to_owned(),
            fullscreen: true,
            minimized: true,
            ..Default::default()
        }],
        ..Default::default()
    });
    let snap = hub.snapshot();
    assert!(snap.compositor.visible_windows().is_empty());
    assert_eq!(snap.launcher.open_windows[0].window_id, 61);
    assert!(!snap.notifications.fullscreen_quiet_active);
}

#[test]
fn stashed_windows_are_excluded_from_launcher_and_fullscreen_quiet_mode() {
    let hub = ServiceHub::offline();
    hub.update_compositor_snapshot(CompositorSnapshot {
        wayland_display: "wayland-stash-filter-test".to_owned(),
        focused_window_id: Some(55),
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            focused: true,
            active_workspace: 1,
            active_layout: "master".to_owned(),
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        windows: vec![
            WindowSummary {
                id: 55,
                app_id: "foot".to_owned(),
                title: "Shell".to_owned(),
                workspace_id: 1,
                focused: true,
                geometry: [0, 0, 800, 600],
                ..WindowSummary::default()
            },
            WindowSummary {
                id: 99,
                app_id: "firefox".to_owned(),
                title: "Hidden Fullscreen".to_owned(),
                workspace_id: 3,
                fullscreen: true,
                stashed: true,
                suspend_state: "process_frozen".to_owned(),
                geometry: [0, 0, 1920, 1080],
                ..WindowSummary::default()
            },
        ],
        ..CompositorSnapshot::default()
    });

    let snap = hub.snapshot();
    assert_eq!(snap.compositor.open_windows().len(), 2);
    assert_eq!(snap.compositor.visible_windows().len(), 1);
    let windows = &snap.launcher.open_windows;
    assert_eq!(
        windows.len(),
        1,
        "stashed windows must be excluded from launcher.open_windows"
    );
    assert_eq!(windows[0].window_id, 55);
    assert!(
        !snap.notifications.fullscreen_quiet_active,
        "stashed fullscreen windows must not activate fullscreen notification quiet mode"
    );
}

#[test]
fn service_hub_rediscovers_monitors_when_compositor_outputs_change() {
    let drm_dir = tempfile::tempdir().expect("drm tempdir");
    let bl_dir = tempfile::tempdir().expect("bl tempdir");
    fs::create_dir_all(drm_dir.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir ddc");

    let intel_bl = bl_dir.path().join("intel_backlight");
    fs::create_dir_all(&intel_bl).expect("mkdir backlight");
    fs::write(intel_bl.join("brightness"), "800\n").expect("write brightness");
    fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");

    let transport = Arc::new(InMemoryDdcTransport::new().with_bus(7, 65));
    let monitors = MonitorBrightnessService::with_deps(
        drm_dir.path().to_path_buf(),
        bl_dir.path().to_path_buf(),
        transport.clone(),
        DEFAULT_BRIGHTNESS_CACHE_TTL,
        DEFAULT_BRIGHTNESS_WRITE_HOLDOFF,
        Duration::from_millis(20),
        None,
    );
    let hub = ServiceHub::offline_with_monitors(monitors);

    let monitor_hits = count_wakeups(&hub, &[ServiceSlice::Monitors]);

    let internal_out = kylver_protocol::ipc::OutputSummary {
        name: "eDP-1".to_owned(),
        width: 1920,
        height: 1080,
        internal: true,
        focused: true,
        ..kylver_protocol::ipc::OutputSummary::default()
    };
    let external_out = kylver_protocol::ipc::OutputSummary {
        name: "DP-1".to_owned(),
        width: 2560,
        height: 1440,
        internal: false,
        ..kylver_protocol::ipc::OutputSummary::default()
    };

    hub.update_compositor_snapshot(CompositorSnapshot {
        outputs: vec![internal_out.clone(), external_out],
        ..CompositorSnapshot::default()
    });

    assert_discovered(&hub, &monitor_hits);
    check_connector_write(&hub, &transport);

    // Removing DP-1 from CompositorSnapshot.outputs removes it from brightness_by_connector.
    hub.update_compositor_snapshot(CompositorSnapshot {
        outputs: vec![internal_out],
        ..CompositorSnapshot::default()
    });
    let unplug_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while hub.snapshot().brightness_by_connector.contains_key("DP-1")
        && std::time::Instant::now() < unplug_deadline
    {
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(!hub.snapshot().brightness_by_connector.contains_key("DP-1"));
    assert!(hub.snapshot().brightness_by_connector.contains_key("eDP-1"));

    hub.stop();
}

fn assert_discovered(hub: &ServiceHub, monitor_hits: &AtomicUsize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        let snap = hub.snapshot();
        if snap
            .brightness_by_connector
            .get("DP-1")
            .is_some_and(|b| b.available && b.percent == 65)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let snap = hub.snapshot();
    assert!(monitor_hits.load(Ordering::Acquire) >= 1);
    assert_eq!(
        snap.brightness_by_connector.get("eDP-1"),
        Some(&DisplayBrightnessInfo {
            connector: "eDP-1".to_owned(),
            available: true,
            percent: 80,
            backend: BrightnessBackend::Sysfs {
                device: "intel_backlight".to_owned(),
            },
        })
    );
    assert_eq!(
        snap.brightness_by_connector.get("DP-1"),
        Some(&DisplayBrightnessInfo {
            connector: "DP-1".to_owned(),
            available: true,
            percent: 65,
            backend: BrightnessBackend::DdcCi { bus: 7 },
        })
    );
}

fn check_connector_write(hub: &ServiceHub, transport: &InMemoryDdcTransport) {
    let set_res = hub
        .set_connector_brightness("DP-1", 42)
        .expect("set DP-1 brightness");
    assert_eq!(set_res.percent, 42);
    assert_eq!(
        hub.snapshot()
            .brightness_by_connector
            .get("DP-1")
            .map(|b| b.percent),
        Some(42)
    );

    let write_deadline = std::time::Instant::now() + Duration::from_secs(1);
    while transport.brightness_for_bus(7) != Some(42) && std::time::Instant::now() < write_deadline
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(transport.brightness_for_bus(7), Some(42));
}

#[test]
fn unrelated_slice_updates_share_arc_heavy_slices_and_snapshot_arc() {
    let hub = ServiceHub::offline();
    let seen = Arc::new(std::sync::Mutex::new(None::<Arc<ShellSnapshot>>));
    let seen_cb = Arc::clone(&seen);
    hub.subscribe_arc(move |snap| {
        *seen_cb.lock().expect("lock") = Some(Arc::clone(snap));
    });

    let before = hub.snapshot_arc();
    hub.set_clock_snapshot(ClockSnapshot {
        time_short: "12:34".to_owned(),
        time_seconds: "12:34:56".to_owned(),
        date_short: "Mon Jan 1".to_owned(),
        date_iso: "2026-01-01".to_owned(),
        unix_seconds: 1_767_270_896,
    });
    let after_clock = hub.snapshot_arc();
    let delivered = seen.lock().expect("lock").clone().expect("delivered arc");
    assert!(Arc::ptr_eq(&after_clock, &delivered));
    assert!(Arc::ptr_eq(&before.launcher, &after_clock.launcher));
    assert!(Arc::ptr_eq(&before.clipboard, &after_clock.clipboard));
    assert!(Arc::ptr_eq(
        &before.notifications,
        &after_clock.notifications
    ));

    hub.update_compositor_snapshot(CompositorSnapshot {
        outputs: vec![kylver_protocol::ipc::OutputSummary {
            name: "DP-1".to_owned(),
            active_workspace: 2,
            ..kylver_protocol::ipc::OutputSummary::default()
        }],
        ..CompositorSnapshot::default()
    });
    let after_comp = hub.snapshot_arc();
    assert!(Arc::ptr_eq(&before.launcher, &after_comp.launcher));
    assert!(Arc::ptr_eq(&before.clipboard, &after_comp.clipboard));
    assert!(Arc::ptr_eq(
        &before.notifications,
        &after_comp.notifications
    ));

    hub.set_launcher_snapshot(crate::LauncherSnapshot::default());
    let mut updated_launcher = (*after_comp.launcher).clone();
    updated_launcher.pins.pin("apps.foot");
    hub.set_launcher_snapshot(updated_launcher);
    let after_pin = hub.snapshot_arc();
    assert!(!Arc::ptr_eq(&after_comp.launcher, &after_pin.launcher));
    assert!(Arc::ptr_eq(&after_comp.clipboard, &after_pin.clipboard));
    assert!(Arc::ptr_eq(
        &after_comp.notifications,
        &after_pin.notifications
    ));

    assert!(!hub.clock_seconds_needed());
    hub.set_clock_seconds_needed(true);
    assert!(hub.clock_seconds_needed());
    hub.set_clock_seconds_needed(false);
    assert!(!hub.clock_seconds_needed());
}

#[test]
fn update_keybinds_publishes_snapshot_and_bumps_compositor_slice() {
    use kylver_protocol::ipc::KeybindSummary;

    let hub = ServiceHub::offline();
    let comp_hits = count_wakeups(&hub, &[ServiceSlice::Compositor]);
    let bindings = vec![KeybindSummary {
        id: "launcher_toggle".to_owned(),
        chord: "Mod+D".to_owned(),
        default_chord: "Mod+Space".to_owned(),
        label: "Toggle Launcher".to_owned(),
        description: "Open or close the application launcher.".to_owned(),
        category: "Shell & Apps".to_owned(),
        overridden: true,
        layout: None,
    }];

    hub.update_keybinds(bindings.clone());
    assert_eq!(comp_hits.load(Ordering::Acquire), 1);
    assert_eq!(&*hub.snapshot().keybinds, &bindings);
    assert_eq!(hub.keybinds(), bindings);

    hub.update_keybinds(bindings);
    assert_eq!(comp_hits.load(Ordering::Acquire), 1);
}

#[test]
fn clock_watcher_wakes_immediately_when_seconds_needed_is_enabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = ServiceHub::with_paths(ServicePaths::in_dir(dir.path()));
    hub.set_clock_snapshot(ClockSnapshot {
        time_short: "00:00".to_owned(),
        time_seconds: "00:00:00".to_owned(),
        date_short: "Thu Jan 1".to_owned(),
        date_iso: "1970-01-01".to_owned(),
        unix_seconds: 0,
    });
    assert!(!hub.clock_seconds_needed());

    let (tx, rx) = std::sync::mpsc::channel();
    hub.subscribe_arc(move |snap| {
        if snap.clock.unix_seconds > 0 {
            let _ = tx.send(snap.clock.unix_seconds);
        }
    });

    hub.start_background_watchers();
    // Give the watcher task a moment to enter its minute-aligned sleep before waking it.
    std::thread::sleep(Duration::from_millis(25));
    let start = std::time::Instant::now();
    hub.set_clock_seconds_needed(true);

    let updated = rx
        .recv_timeout(Duration::from_millis(1_500))
        .expect("enabling clock seconds must wake minute-aligned clock watcher immediately");
    assert!(updated > 0);
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "clock wakeup took {:?}",
        start.elapsed()
    );

    hub.stop();
}
