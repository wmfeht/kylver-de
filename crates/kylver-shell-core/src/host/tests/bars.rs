use super::*;
use crate::overlay_host::{PopoutKind, PopupCardSpec};
use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary};
use kylver_services::{ServicePaths, ShellConfig};
use tempfile::TempDir;

#[test]
fn remounting_the_same_connector_discards_hover_and_pending_tray_collapse() {
    use kylver_luau::{ManifestSource, MonitorCtx, NoopHostBridge};
    use serde_json::json;

    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    let mut mgr = ExtensionManager::new(Arc::new(NoopHostBridge));
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions/kylver.tray");
    mgr.load_extension_dir(&bundled, ManifestSource::Bundled)
        .expect("tray");
    mgr.deliver_event("tray.changed", json!({"items": [{"id":"audio"}]}));
    let shared = Arc::new(Mutex::new(mgr));
    host.extensions = Some(shared.clone());
    let ctx = MonitorCtx {
        monitor_name: "DP-2".into(),
        ..Default::default()
    };
    let render = || {
        shared
            .lock()
            .expect("manager")
            .render_bar("kylver.tray", &ctx)
            .expect("tray")
    };
    let hover = |hovered: bool| {
        shared
            .lock()
            .expect("manager")
            .dispatch_action(
                "kylver.tray",
                "hover_change",
                json!({"monitor":"DP-2","hovered":hovered}),
            )
            .expect("hover");
    };
    let dp2 = OutputInfo::new(2, "DP-2", 1920.0, 1080.0, 1.0, 60_000);
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        1, "DP-1", 1920.0, 1080.0, 1.0, 60_000,
    )));
    host.handle_output_change(OutputChangeEvent::Added(dp2.clone()));
    let closed = render();
    hover(true);
    assert_ne!(render(), closed);
    Arc::make_mut(&mut host.latest_snapshot)
        .config
        .bar
        .display_mode = BarDisplayMode::Primary;
    host.reconcile_bar_outputs();
    assert!(!host.panels.contains_key("bar:DP-2"));
    Arc::make_mut(&mut host.latest_snapshot)
        .config
        .bar
        .display_mode = BarDisplayMode::All;
    host.reconcile_bar_outputs();
    assert!(host.panels.contains_key("bar:DP-2"));
    assert!(
        render() == closed,
        "cached hover survived display mode change"
    );

    hover(true);
    assert_ne!(render(), closed);
    hover(false);
    assert_ne!(render(), closed, "collapse should still reserve space");
    host.handle_output_change(OutputChangeEvent::Removed {
        global_name: 2,
        connector_name: "DP-2".into(),
    });
    host.handle_output_change(OutputChangeEvent::Added(dp2));
    assert!(render() == closed, "held space survived hotplug");
}

#[test]
fn bar_display_mode_live_switching_mounts_unmounts_and_releases_exclusive_zones() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let cfg_path = paths.shell_config.clone().expect("shell_config path");
    let hub = ServiceHub::with_paths(paths);
    let (mut host, records) =
        new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));

    mount_both(&mut host, &hub, &records);
    let mut cfg = select_primary(&mut host, &records, &cfg_path);
    // Switch live to `Output("DP-2")`: primary bar unmounts + releases zone, DP-2 mounts.
    cfg.bar.display_mode = BarDisplayMode::Output;
    cfg.bar.display_output = Some("DP-2".to_owned());
    cfg.save_atomic(&cfg_path).expect("save output config");
    let _ = hub.reload_config();
    host.apply_service_snapshot(Arc::new(hub.snapshot()));

    assert!(!host.panels.contains_key("bar:DP-1"));
    assert!(host.panels.contains_key("bar:DP-2"));
    {
        let rec = records.lock().expect("records");
        assert!(rec.destroyed_panels.contains(&"bar:DP-1".to_owned()));
        assert_eq!(
            rec.exclusive_zones
                .iter()
                .rev()
                .find(|(id, _)| id == "bar:DP-1"),
            Some(&("bar:DP-1".to_owned(), None)),
            "unmounting DP-1 bar must release its exclusive zone"
        );
        assert_eq!(
            rec.exclusive_zones
                .iter()
                .rev()
                .find(|(id, _)| id == "bar:DP-2"),
            Some(&("bar:DP-2".to_owned(), Some((BarEdge::Top, 30))))
        );
    }

    // Switch back to `All`: both outputs have bars again.
    cfg.bar.display_mode = BarDisplayMode::All;
    cfg.save_atomic(&cfg_path).expect("save all config");
    let _ = hub.reload_config();
    host.apply_service_snapshot(Arc::new(hub.snapshot()));

    assert!(host.panels.contains_key("bar:DP-1"));
    assert!(host.panels.contains_key("bar:DP-2"));
}

fn mount_both(host: &mut TestHost, hub: &ServiceHub, records: &Records) {
    let dp1 = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let dp2 = OutputInfo::new(2, "DP-2", 2560.0, 1440.0, 1.0, 120_000);
    host.handle_output_change(OutputChangeEvent::Added(dp1));
    host.handle_output_change(OutputChangeEvent::Added(dp2));
    hub.update_compositor_snapshot(CompositorSnapshot {
        outputs: vec![
            OutputSummary {
                name: "DP-1".to_owned(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                enabled: true,
                focused: true,
                ..OutputSummary::default()
            },
            OutputSummary {
                name: "DP-2".to_owned(),
                x: 1920,
                y: 0,
                width: 2560,
                height: 1440,
                enabled: true,
                ..OutputSummary::default()
            },
        ],
        ..CompositorSnapshot::default()
    });
    host.apply_service_snapshot(Arc::new(hub.snapshot()));

    // Default `All` mode mounts bars with exclusive zones on both outputs.
    assert!(host.panels.contains_key("bar:DP-1"));
    assert!(host.panels.contains_key("bar:DP-2"));
    {
        let rec = records.lock().expect("records");
        assert!(
            rec.exclusive_zones
                .contains(&("bar:DP-1".to_owned(), Some((BarEdge::Top, 30))))
        );
        assert!(
            rec.exclusive_zones
                .contains(&("bar:DP-2".to_owned(), Some((BarEdge::Top, 30))))
        );
    }
}

fn select_primary(host: &mut TestHost, records: &Records, cfg_path: &Path) -> ShellConfig {
    // Switch live to `Primary`: secondary bar unmounts and releases its exclusive zone.
    let mut cfg = ShellConfig::default();
    cfg.bar.display_mode = BarDisplayMode::Primary;
    cfg.save_atomic(cfg_path).expect("save primary config");
    host.handle_shell_command(
        CommandRoute {
            seq: 1,
            target: "shell",
            action: "reload",
        },
        "[]",
    );

    assert!(host.panels.contains_key("bar:DP-1"));
    assert!(!host.panels.contains_key("bar:DP-2"));
    {
        let rec = records.lock().expect("records");
        assert!(rec.destroyed_panels.contains(&"bar:DP-2".to_owned()));
        assert_eq!(
            rec.exclusive_zones
                .iter()
                .rev()
                .find(|(id, _)| id == "bar:DP-2"),
            Some(&("bar:DP-2".to_owned(), None)),
            "disabling bar on secondary output must explicitly release its exclusive zone"
        );
        assert_eq!(
            rec.created_panels
                .iter()
                .filter(|id| id.as_str() == "bar:DP-1")
                .count(),
            1,
            "primary bar must not be recreated when switching All -> Primary"
        );
    }

    cfg
}

#[test]
fn bar_display_mode_hotplug_primary_promotion_and_disconnected_target_fallback() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let cfg_path = paths.shell_config.clone().expect("shell_config path");

    let mut cfg = ShellConfig::default();
    cfg.bar.display_mode = BarDisplayMode::Primary;
    cfg.save_atomic(&cfg_path).expect("save primary config");

    let hub = ServiceHub::with_paths(paths);
    let (mut host, records) =
        new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));

    // Startup in Primary mode with DP-1, then hotplug DP-2 -> only DP-1 gets a bar.
    let dp1 = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let dp2 = OutputInfo::new(2, "DP-2", 2560.0, 1440.0, 1.0, 60_000);
    host.handle_output_change(OutputChangeEvent::Added(dp1.clone()));
    host.handle_output_change(OutputChangeEvent::Added(dp2));
    assert!(host.panels.contains_key("bar:DP-1"));
    assert!(!host.panels.contains_key("bar:DP-2"));

    // Disconnect primary DP-1 -> remaining DP-2 is promoted and gets a bar immediately.
    host.handle_output_change(OutputChangeEvent::Removed {
        global_name: 1,
        connector_name: "DP-1".to_owned(),
    });
    assert!(!host.panels.contains_key("bar:DP-1"));
    assert!(host.panels.contains_key("bar:DP-2"));

    reconnect_primary(&mut host, &hub, &records, dp1);
    // Switch to Output mode targeting currently disconnected HDMI-A-1 -> gracefully falls back to DP-1.
    cfg.bar.display_mode = BarDisplayMode::Output;
    cfg.bar.display_output = Some("HDMI-A-1".to_owned());
    cfg.save_atomic(&cfg_path).expect("save output config");
    let _ = hub.reload_config();
    host.apply_service_snapshot(Arc::new(hub.snapshot()));
    assert!(host.panels.contains_key("bar:DP-1"));
    assert!(!host.panels.contains_key("bar:DP-2"));

    // Hotplug HDMI-A-1 -> bar moves from fallback DP-1 to HDMI-A-1 and releases DP-1 exclusive zone.
    let hdmi = OutputInfo::new(3, "HDMI-A-1", 1920.0, 1080.0, 1.0, 60_000);
    host.handle_output_change(OutputChangeEvent::Added(hdmi));
    assert!(!host.panels.contains_key("bar:DP-1"));
    assert!(host.panels.contains_key("bar:HDMI-A-1"));
    assert_eq!(
        records
            .lock()
            .expect("records")
            .exclusive_zones
            .iter()
            .rev()
            .find(|(id, _)| id == "bar:DP-1"),
        Some(&("bar:DP-1".to_owned(), None))
    );

    // Unplug HDMI-A-1 -> falls back to primary DP-1 immediately.
    host.handle_output_change(OutputChangeEvent::Removed {
        global_name: 3,
        connector_name: "HDMI-A-1".to_owned(),
    });
    assert!(!host.panels.contains_key("bar:HDMI-A-1"));
    assert!(host.panels.contains_key("bar:DP-1"));
}

fn reconnect_primary(host: &mut TestHost, hub: &ServiceHub, records: &Records, dp1: OutputInfo) {
    // Reconnect DP-1 at (0, 0) via CompositorSnapshot -> DP-1 reclaims primary, DP-2 releases zone.
    host.handle_output_change(OutputChangeEvent::Added(dp1));
    hub.update_compositor_snapshot(CompositorSnapshot {
        outputs: vec![
            OutputSummary {
                name: "DP-1".to_owned(),
                x: 0,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
            OutputSummary {
                name: "DP-2".to_owned(),
                x: 1920,
                y: 0,
                enabled: true,
                ..OutputSummary::default()
            },
        ],
        ..CompositorSnapshot::default()
    });
    host.apply_service_snapshot(Arc::new(hub.snapshot()));
    assert!(host.panels.contains_key("bar:DP-1"));
    assert!(!host.panels.contains_key("bar:DP-2"));
    assert_eq!(
        records
            .lock()
            .expect("records")
            .exclusive_zones
            .iter()
            .rev()
            .find(|(id, _)| id == "bar:DP-2"),
        Some(&("bar:DP-2".to_owned(), None))
    );
}

#[test]
fn bar_display_mode_primary_change_and_focus_independence() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let cfg_path = paths.shell_config.clone().expect("shell_config path");
    let mut cfg = ShellConfig::default();
    cfg.bar.display_mode = BarDisplayMode::Primary;
    cfg.save_atomic(&cfg_path).expect("save primary config");

    let hub = ServiceHub::with_paths(paths);
    let (mut host, records) =
        new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));

    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        1, "DP-1", 1920.0, 1080.0, 1.0, 60_000,
    )));
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        2, "DP-2", 2560.0, 1440.0, 1.0, 60_000,
    )));

    focus_secondary(&mut host);
    promote_secondary(&mut host, &records);
    // Disabling DP-2 in compositor snapshot promotes DP-1 back to primary cleanly.
    host.wayland
        .push_event(WaylandEvent::StateSnapshot(Box::new(CompositorSnapshot {
            outputs: vec![
                OutputSummary {
                    name: "DP-2".to_owned(),
                    x: 0,
                    y: 0,
                    enabled: false,
                    ..OutputSummary::default()
                },
                OutputSummary {
                    name: "DP-1".to_owned(),
                    x: 2560,
                    y: 0,
                    enabled: true,
                    ..OutputSummary::default()
                },
            ],
            ..CompositorSnapshot::default()
        })));
    host.process_wayland_events();
    assert!(host.panels.contains_key("bar:DP-1"));
    assert!(!host.panels.contains_key("bar:DP-2"));
}

fn focus_secondary(host: &mut TestHost) {
    // Moving pointer/window focus to DP-2 must NOT move the Primary bar off DP-1.
    host.wayland
        .push_event(WaylandEvent::StateSnapshot(Box::new(CompositorSnapshot {
            outputs: vec![
                OutputSummary {
                    name: "DP-1".to_owned(),
                    x: 0,
                    y: 0,
                    enabled: true,
                    focused: false,
                    ..OutputSummary::default()
                },
                OutputSummary {
                    name: "DP-2".to_owned(),
                    x: 1920,
                    y: 0,
                    enabled: true,
                    focused: true,
                    ..OutputSummary::default()
                },
            ],
            ..CompositorSnapshot::default()
        })));
    host.process_wayland_events();
    assert!(host.panels.contains_key("bar:DP-1"));
    assert!(!host.panels.contains_key("bar:DP-2"));
}

fn promote_secondary(host: &mut TestHost, records: &Records) {
    // Rearranging DP-2 to origin (0, 0) promotes DP-2 to primary -> DP-1 releases exclusive zone.
    host.wayland
        .push_event(WaylandEvent::StateSnapshot(Box::new(CompositorSnapshot {
            outputs: vec![
                OutputSummary {
                    name: "DP-2".to_owned(),
                    x: 0,
                    y: 0,
                    enabled: true,
                    focused: true,
                    ..OutputSummary::default()
                },
                OutputSummary {
                    name: "DP-1".to_owned(),
                    x: 2560,
                    y: 0,
                    enabled: true,
                    focused: false,
                    ..OutputSummary::default()
                },
            ],
            ..CompositorSnapshot::default()
        })));
    host.process_wayland_events();
    assert!(!host.panels.contains_key("bar:DP-1"));
    assert!(host.panels.contains_key("bar:DP-2"));
    assert_eq!(
        records
            .lock()
            .expect("records")
            .exclusive_zones
            .iter()
            .rev()
            .find(|(id, _)| id == "bar:DP-1"),
        Some(&("bar:DP-1".to_owned(), None))
    );
}

#[test]
fn bar_display_mode_unmount_cleans_popups_anchors_tooltips_and_respects_bar_hidden() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let cfg_path = paths.shell_config.clone().expect("shell_config path");
    let hub = ServiceHub::with_paths(paths);
    let (mut host, _records) =
        new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));

    mount_bar_overlays(&mut host);
    // Switch to Primary -> bar:DP-2 unmounts and cleans anchors, popup, hover, and tooltip.
    let mut cfg = ShellConfig::default();
    cfg.bar.display_mode = BarDisplayMode::Primary;
    cfg.save_atomic(&cfg_path).expect("save primary config");
    let _ = hub.reload_config();
    host.apply_service_snapshot(Arc::new(hub.snapshot()));

    assert!(!host.panels.contains_key("bar:DP-2"));
    assert!(
        host.bar_anchors
            .anchors_for_monitor(Some("DP-2"), Some(2))
            .is_empty(),
        "unmounted bar anchors must be cleared"
    );
    assert!(
        host.popups.lock().expect("popups").active().is_none(),
        "popout anchored to unmounted bar must be dismissed"
    );
    assert!(
        !host.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible(),
        "luau-panel must hide when its host bar unmounts"
    );
    assert_eq!(host.hovered_panel_id, None);
    assert!(!host.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

    // Hide the status bar, then switch back to All -> newly mounted bar:DP-2 must stay hidden.
    host.handle_bar_command("hide");
    assert!(!host.panels["bar:DP-1"].driver.is_visible());
    cfg.bar.display_mode = BarDisplayMode::All;
    cfg.save_atomic(&cfg_path).expect("save all config");
    let _ = hub.reload_config();
    host.apply_service_snapshot(Arc::new(hub.snapshot()));

    assert!(host.panels.contains_key("bar:DP-2"));
    assert!(!host.panels["bar:DP-2"].driver.is_visible());
    assert_eq!(host.panels["bar:DP-2"].last_exclusive_zone, None);

    // Showing the bar reveals both bars and restores exclusive zones.
    host.handle_bar_command("show");
    assert!(host.panels["bar:DP-1"].driver.is_visible());
    assert!(host.panels["bar:DP-2"].driver.is_visible());
    assert_eq!(
        host.panels["bar:DP-2"].last_exclusive_zone,
        Some((BarEdge::Top, 30))
    );
}

fn mount_bar_overlays(host: &mut TestHost) {
    // Mount overlay panels alongside two per-output bars.
    let mut popup_spec = SurfaceSpec::launcher(LUAU_PANEL_SURFACE_ID);
    popup_spec.role = PanelRole::Panel;
    popup_spec.initially_visible = false;
    host.mount_panel(build_mock_panel(popup_spec, "LuauPanel"), None)
        .expect("mount luau-panel");
    host.mount_panel(build_mock_panel(SurfaceSpec::tooltip(), "Tooltip"), None)
        .expect("mount tooltip");

    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        1, "DP-1", 1920.0, 1080.0, 1.0, 60_000,
    )));
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        2, "DP-2", 2560.0, 1440.0, 1.0, 60_000,
    )));

    // Record bar anchor, open popup, hover bar:DP-2, and show tooltip on DP-2.
    host.bar_anchors.record(BarWidgetAnchor {
        owner_id: "kylver.clock".to_owned(),
        monitor_name: "DP-2".to_owned(),
        monitor_global_id: Some(2),
        section: BarSection::Center,
        order: 0,
        rect: LogicalRect::from_array([1200.0, 0.0, 120.0, 30.0]),
        has_panel: true,
    });
    let now = Instant::now();
    let _ = host.popups.lock().expect("popups").request_popout(
        PopoutKind::Card(PopupCardSpec {
            owner_id: "kylver.clock".to_owned(),
            panel_id: LUAU_PANEL_SURFACE_ID.to_owned(),
            section: BarSection::Center,
            anchor_rect: LogicalRect::from_array([1200.0, 0.0, 120.0, 30.0]),
            size: (300.0, 260.0),
            max_height: None,
            bar_edge: BarEdge::Top,
            bar_thickness: 30.0,
            gaps_out: 8.0,
            monitor_size: (2560.0, 1440.0),
            monitor_global_id: Some(2),
            outside_click_dismiss: true,
        }),
        false,
        now,
    );
    host.handle_action(ShellAction::ShowPanel(LUAU_PANEL_SURFACE_ID.to_owned()));
    assert!(host.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());

    let bar2_key = host.panels["bar:DP-2"].wayland.surface_key();
    host.handle_pointer_move_at(bar2_key, (1220.0, 15.0), now);
    host.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "kylver.clock".to_owned(),
            text: "Clock on DP-2".to_owned(),
            anchor_rect: None,
            monitor_name: Some("DP-2".to_owned()),
            monitor_global_id: Some(2),
            is_panel: false,
        },
        now,
    );
    host.tick_timers(now + TOOLTIP_INITIAL_DELAY + Duration::from_millis(5));
    assert!(host.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
}
