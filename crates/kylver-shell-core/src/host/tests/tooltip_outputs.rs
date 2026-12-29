// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn host_runtime_tooltip_enforces_cross_panel_ownership_and_ignores_stale_pointer_leave() {
    let (mut runtime, _records) = new_test_host(DisplayCutouts::empty());
    let dp1 = OutputInfo::new(7, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let dp2 = OutputInfo::new(9, "DP-2", 2560.0, 1440.0, 1.0, 144_000);
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp1)));
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp2)));
    runtime.process_wayland_events();
    runtime
        .mount_panel(build_mock_panel(SurfaceSpec::tooltip(), "Tooltip"), None)
        .expect("mount bar-tooltip");

    let mut popout_spec = SurfaceSpec::rect(
        LUAU_PANEL_SURFACE_ID,
        PanelRole::Panel,
        SurfaceLayer::Overlay,
        LogicalRect {
            x: 800.0,
            y: 36.0,
            width: 300.0,
            height: 200.0,
        },
    );
    popout_spec.initially_visible = true;
    runtime
        .mount_panel(build_mock_panel(popout_spec, "Popout"), None)
        .expect("mount luau-panel");

    let bar1_key = runtime.panels["bar:DP-1"].wayland.surface_key();
    let bar2_key = runtime.panels["bar:DP-2"].wayland.surface_key();
    let popout_key = runtime.panels[LUAU_PANEL_SURFACE_ID].wayland.surface_key();

    let t_cross = cross_to_popout(&mut runtime, &bar1_key, popout_key);
    // 3. Hover `bar:DP-2` within the warm window -> opens `bar:DP-2`'s tooltip immediately.
    let t_bar2 = t_cross + Duration::from_millis(50);
    runtime.handle_pointer_move_at(bar2_key, (100.0, 15.0), t_bar2);
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "ws-2".to_owned(),
            text: "Workspace 2".to_owned(),
            anchor_rect: Some(LogicalRect {
                x: 80.0,
                y: 0.0,
                width: 40.0,
                height: 30.0,
            }),
            monitor_name: Some("DP-2".to_owned()),
            monitor_global_id: Some(9),
            is_panel: false,
        },
        t_bar2,
    );
    assert!(runtime.tooltips.is_visible());
    assert_eq!(runtime.tooltip_source_panel_id.as_deref(), Some("bar:DP-2"));

    // 4. Delayed/out-of-order PointerLeave for `bar:DP-1` must NOT clobber `bar:DP-2`'s hover
    // or dismiss `bar:DP-2`'s active tooltip.
    let t_stale_leave = t_bar2 + Duration::from_millis(20);
    runtime.handle_pointer_leave_at(bar1_key, t_stale_leave);
    assert_eq!(runtime.hovered_panel_id.as_deref(), Some("bar:DP-2"));
    assert!(
        runtime.tooltips.is_visible(),
        "stale PointerLeave from an unrelated panel must not dismiss the active panel's tooltip"
    );
    assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

    // 5. Hiding `bar:DP-2` immediately dismisses its owned tooltip.
    runtime.set_panel_visibility("bar:DP-2", false);
    assert!(!runtime.tooltips.is_visible());
    assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
}

fn cross_to_popout(
    runtime: &mut TestHost,
    bar1_key: &SurfaceKey,
    popout_key: SurfaceKey,
) -> Instant {
    // 1. Reveal a tooltip owned by `bar:DP-1`.
    let t0 = Instant::now();
    runtime.handle_pointer_move_at(bar1_key.clone(), (40.0, 15.0), t0);
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "ws-1".to_owned(),
            text: "Workspace 1".to_owned(),
            anchor_rect: Some(LogicalRect {
                x: 20.0,
                y: 0.0,
                width: 40.0,
                height: 30.0,
            }),
            monitor_name: Some("DP-1".to_owned()),
            monitor_global_id: Some(7),
            is_panel: false,
        },
        t0,
    );
    let t_show = t0 + TOOLTIP_INITIAL_DELAY;
    runtime.tick_timers_at(t_show);
    assert!(runtime.tooltips.is_visible());
    assert_eq!(runtime.tooltip_source_panel_id.as_deref(), Some("bar:DP-1"));

    // 2. Moving pointer onto a DIFFERENT panel (`luau-panel`) must dismiss `bar:DP-1`'s
    // tooltip instead of heartbeating the wrong panel's tooltip.
    let t_cross = t_show + Duration::from_millis(50);
    runtime.handle_pointer_move_at(popout_key, (100.0, 50.0), t_cross);
    assert!(
        !runtime.tooltips.is_visible(),
        "PointerMove on a different panel must dismiss the previous panel's tooltip"
    );
    assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    assert_eq!(
        runtime.hovered_panel_id.as_deref(),
        Some(LUAU_PANEL_SURFACE_ID)
    );

    t_cross
}

#[test]
fn host_runtime_tooltip_rebinds_across_outputs_and_survives_hot_unplug() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let dp1 = OutputInfo::new(7, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let dp2 = OutputInfo::new(9, "DP-2", 2560.0, 1440.0, 1.5, 144_000);
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp1)));
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp2)));
    runtime.process_wayland_events();
    runtime
        .mount_panel(build_mock_panel(SurfaceSpec::tooltip(), "Tooltip"), None)
        .expect("mount bar-tooltip");

    record_clock_anchors(&runtime);
    let bar1_key = runtime.panels["bar:DP-1"].wayland.surface_key();
    let bar2_key = runtime.panels["bar:DP-2"].wayland.surface_key();
    let rings_before_rebind = records
        .lock()
        .expect("records")
        .ring_attachments
        .iter()
        .filter(|id| id.as_str() == TOOLTIP_SURFACE_ID)
        .count();

    let t_show_dp2 = rebind_to_dp2(&mut runtime, &records, bar2_key, rings_before_rebind);
    unplug_dp2(&mut runtime, &records);
    // 3. Tooltips continue working on remaining monitor DP-1 and rebind cleanly to global 7.
    let t_dp1 = t_show_dp2 + TOOLTIP_WARM_WINDOW + Duration::from_millis(50);
    runtime.handle_pointer_move_at(bar1_key, (960.0, 15.0), t_dp1);
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "kylver.clock".to_owned(),
            text: "Sunday, Dec 13".to_owned(),
            anchor_rect: None,
            monitor_name: None,
            monitor_global_id: None,
            is_panel: false,
        },
        t_dp1,
    );
    runtime.tick_timers_at(t_dp1 + TOOLTIP_INITIAL_DELAY);
    assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    assert_eq!(
        runtime.panels[TOOLTIP_SURFACE_ID].output_global_name,
        Some(7)
    );

    // 4. Compositor PanelClosed for `bar-tooltip` must also keep `bar-tooltip` mounted and
    // rebound unpinned rather than deleting it permanently.
    runtime.wayland.push_event(WaylandEvent::PanelClosed {
        panel_id: TOOLTIP_SURFACE_ID.to_owned(),
        surface_id: None,
    });
    runtime.process_wayland_events();
    assert!(runtime.panels.contains_key(TOOLTIP_SURFACE_ID));
    assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[TOOLTIP_SURFACE_ID].output_global_name, None);
}

fn record_clock_anchors(runtime: &TestHost) {
    // Record clock anchors on both DP-1 and DP-2 with distinct coordinates.
    let dp1_clock = LogicalRect {
        x: 920.0,
        y: 0.0,
        width: 80.0,
        height: 30.0,
    };
    let dp2_clock = LogicalRect {
        x: 2200.0,
        y: 0.0,
        width: 80.0,
        height: 30.0,
    };
    runtime.bar_anchors.record(BarWidgetAnchor {
        owner_id: "kylver.clock".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(7),
        section: BarSection::Center,
        order: 0,
        rect: dp1_clock,
        has_panel: false,
    });
    runtime.bar_anchors.record(BarWidgetAnchor {
        owner_id: "kylver.clock".to_owned(),
        monitor_name: "DP-2".to_owned(),
        monitor_global_id: Some(9),
        section: BarSection::Center,
        order: 0,
        rect: dp2_clock,
        has_panel: false,
    });
}

fn rebind_to_dp2(
    runtime: &mut TestHost,
    records: &Records,
    bar2_key: SurfaceKey,
    rings_before_rebind: usize,
) -> Instant {
    // 1. Hover `bar:DP-2` and emit ShowTooltip WITHOUT explicit monitor_name/monitor_global_id:
    // hovered-monitor anchor precedence must select DP-2's anchor (x > 2000) AND rebind
    // `bar-tooltip` to `output_global_name == Some(9)` with ring reattachment.
    let t0 = Instant::now();
    runtime.handle_pointer_move_at(bar2_key, (2240.0, 15.0), t0);
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "kylver.clock".to_owned(),
            text: "Sunday, Dec 13".to_owned(),
            anchor_rect: None,
            monitor_name: None,
            monitor_global_id: None,
            is_panel: false,
        },
        t0,
    );
    let t_show_dp2 = t0 + TOOLTIP_INITIAL_DELAY;
    runtime.tick_timers_at(t_show_dp2);

    assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    assert_eq!(
        runtime.panels[TOOLTIP_SURFACE_ID].output_global_name,
        Some(9)
    );
    assert_eq!(runtime.panels[TOOLTIP_SURFACE_ID].scale, 1.5);
    {
        let rec = records.lock().expect("records");
        assert_eq!(
            rec.created_panel_outputs
                .iter()
                .rev()
                .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
                .map(|(_, gid)| *gid),
            Some(Some(9)),
            "bar-tooltip must rebind via create_panel to DP-2 (global 9)"
        );
        let rings_after_rebind = rec
            .ring_attachments
            .iter()
            .filter(|id| id.as_str() == TOOLTIP_SURFACE_ID)
            .count();
        assert_eq!(
            rings_after_rebind,
            rings_before_rebind + 1,
            "rebinding bar-tooltip must re-attach memfd ring to new Wayland panel"
        );
        let last_geom = rec
            .geometries
            .iter()
            .rev()
            .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
            .map(|(_, g)| *g)
            .expect("dp2 tooltip geometry");
        assert!(
            last_geom.0 > 2000,
            "hovered-monitor anchor precedence must pick DP-2 anchor, got x={}",
            last_geom.0
        );
    }

    t_show_dp2
}

fn unplug_dp2(runtime: &mut TestHost, records: &Records) {
    // 2. Hot-unplug DP-2 while `bar-tooltip` is pinned to DP-2: `bar-tooltip` must NOT be
    // removed from `self.panels`; it must dismiss and rebind back to unpinned (`None`).
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Removed {
            global_name: 9,
            connector_name: "DP-2".to_owned(),
        }));
    runtime.process_wayland_events();

    assert!(
        runtime.panels.contains_key(TOOLTIP_SURFACE_ID),
        "bar-tooltip must survive hot-unplug of its pinned output"
    );
    assert!(!runtime.panels.contains_key("bar:DP-2"));
    assert!(!runtime.tooltips.is_visible());
    assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[TOOLTIP_SURFACE_ID].output_global_name, None);
    assert_eq!(
        records
            .lock()
            .expect("records")
            .created_panel_outputs
            .iter()
            .rev()
            .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
            .map(|(_, gid)| *gid),
        Some(None),
        "bar-tooltip must rebind unpinned (None) after DP-2 removal"
    );
}

#[test]
fn tooltip_output_rebind_resets_and_reemits_identical_blur_rect() {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let dp1 = OutputInfo::new(7, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let dp2 = OutputInfo::new(9, "DP-2", 2560.0, 1440.0, 1.5, 144_000);
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp1)));
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp2)));
    runtime.process_wayland_events();

    let rect = PanelBlurRect {
        x: 12,
        y: 8,
        width: 120,
        height: 28,
        corner_radius_px: 8,
    };
    let blur = Arc::new(Mutex::new(Some(rect)));
    let tooltip_driver = super::hdr::BlurRectMockPanel {
        inner: build_mock_panel(SurfaceSpec::tooltip(), "Tooltip"),
        blur,
    };
    runtime
        .mount_panel(Box::new(tooltip_driver), None)
        .expect("mount bar-tooltip");
    record_clock_anchors(&runtime);

    let bar1_key = runtime.panels["bar:DP-1"].wayland.surface_key();
    let bar2_key = runtime.panels["bar:DP-2"].wayland.surface_key();

    let t0 = Instant::now();
    runtime.handle_pointer_move_at(bar1_key, (960.0, 15.0), t0);
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "kylver.clock".to_owned(),
            text: "Sunday, Dec 13".to_owned(),
            anchor_rect: None,
            monitor_name: None,
            monitor_global_id: None,
            is_panel: false,
        },
        t0,
    );
    let t1 = t0 + TOOLTIP_INITIAL_DELAY;
    runtime.tick_timers_at(t1);
    assert_eq!(
        runtime.panels[TOOLTIP_SURFACE_ID].output_global_name,
        Some(7)
    );
    assert_eq!(
        runtime.panels[TOOLTIP_SURFACE_ID].last_blur_rect,
        Some(rect)
    );
    let blur_before_rebind = records.lock().expect("records").blur_rects.len();
    assert!(blur_before_rebind >= 1);

    let t2 = t1 + TOOLTIP_WARM_WINDOW + Duration::from_millis(50);
    runtime.handle_pointer_move_at(bar2_key, (2240.0, 15.0), t2);
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "kylver.clock".to_owned(),
            text: "Sunday, Dec 13".to_owned(),
            anchor_rect: None,
            monitor_name: None,
            monitor_global_id: None,
            is_panel: false,
        },
        t2,
    );
    runtime.tick_timers_at(t2 + TOOLTIP_INITIAL_DELAY);
    assert_eq!(
        runtime.panels[TOOLTIP_SURFACE_ID].output_global_name,
        Some(9)
    );
    assert_eq!(
        runtime.panels[TOOLTIP_SURFACE_ID].last_blur_rect,
        Some(rect)
    );
    {
        let rec = records.lock().expect("records");
        assert_eq!(rec.blur_rects.len(), blur_before_rebind + 1);
        assert_eq!(
            rec.blur_rects.last(),
            Some(&(TOOLTIP_SURFACE_ID.to_owned(), rect))
        );
    }

    unplug_dp2(&mut runtime, &records);
    assert_eq!(runtime.panels[TOOLTIP_SURFACE_ID].last_blur_rect, None);
}
