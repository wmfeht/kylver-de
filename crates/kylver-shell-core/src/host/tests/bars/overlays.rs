// SPDX-License-Identifier: MIT

use super::*;
use crate::overlay_host::{PopoutKind, PopupCardSpec};

#[test]
fn bar_display_mode_unmount_cleans_popups_anchors_tooltips_and_respects_bar_hidden() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let cfg_path = paths.shell_config.clone().expect("shell_config path");
    let hub = ServiceHub::with_paths(paths);
    let (mut host, _records) =
        new_test_host_with_hub(hub.clone(), DisplayCutouts::empty(), tmp.path().join("sa"));

    mount_bar_overlays(&mut host);
    configure_and_refresh_popup(&mut host, "DP-2");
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

fn configure_and_refresh_popup(host: &mut TestHost, output_name: &str) -> Option<u32> {
    host.handle_panel_configure(
        LUAU_PANEL_SURFACE_ID,
        None,
        PanelConfigure {
            width: 2560,
            height: 1440,
            scale_120: 180,
            output_name,
        },
    );
    let panel = &host.panels[LUAU_PANEL_SURFACE_ID];
    assert_eq!(
        panel.output_global_name, None,
        "global panel stays unpinned"
    );
    let ctx = host.build_context(panel, true);
    let mut popups = host.popups.lock().expect("popups");
    popups
        .refresh_luau_panel(&ctx, &host.bar_anchors)
        .expect("open popup")
        .kind
        .monitor_global_id()
}

#[test]
fn unpinned_popup_refresh_preserves_anchor_until_output_is_known() {
    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    mount_bar_overlays(&mut host);
    // An unnamed configure must not substitute the first output's copy of the widget.
    let mut other = host
        .bar_anchors
        .get(Some("DP-2"), None, "kylver.clock")
        .expect("clock");
    other.monitor_name = "DP-1".into();
    other.monitor_global_id = Some(1);
    host.bar_anchors.record(other);
    assert_eq!(configure_and_refresh_popup(&mut host, ""), Some(2));
}

#[test]
fn unpinned_popup_refresh_tracks_configured_output_and_dismisses_on_unplug() {
    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    mount_bar_overlays(&mut host);
    let id = configure_and_refresh_popup(&mut host, "DP-2");
    let panel = &host.panels[LUAU_PANEL_SURFACE_ID];
    assert_eq!(
        panel
            .output
            .as_ref()
            .expect("configured output")
            .global_name,
        2
    );
    assert_eq!(id, Some(2));
    host.handle_output_change(OutputChangeEvent::Removed {
        global_name: 2,
        connector_name: "DP-2".into(),
    });
    assert!(host.popups.lock().expect("popups").active().is_none());
    assert!(!host.panels[LUAU_PANEL_SURFACE_ID].driver.is_visible());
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
