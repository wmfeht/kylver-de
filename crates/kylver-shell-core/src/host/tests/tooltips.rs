// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn host_runtime_tooltip_lifecycle_uses_real_output_anchors_warm_handoff_click_and_watchdog() {
    // Verify ShellHost::tooltips() returns the exact shared Arc<TooltipManager>.
    let host_builder = ShellHost::new(ServiceHub::offline());
    let shared_tt_a = host_builder.tooltips();
    let shared_tt_b = host_builder.tooltips();
    assert!(Arc::ptr_eq(&shared_tt_a, &shared_tt_b));

    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let dp1 = OutputInfo::new(7, "DP-1", 2560.0, 1440.0, 1.5, 144_000);
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(
            dp1.clone(),
        )));
    runtime.process_wayland_events();
    runtime
        .mount_panel(build_mock_panel(SurfaceSpec::tooltip(), "Tooltip"), None)
        .expect("mount bar-tooltip");

    assert!(
        !runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible(),
        "bar-tooltip must start hidden"
    );

    let bar_key = runtime.panels["bar:DP-1"].wayland.surface_key();
    let (right_anchor, neighbor_anchor) = record_anchors(&runtime);
    let t0 = Instant::now();
    runtime.handle_pointer_move_at(bar_key.clone(), (2500.0, 15.0), t0);
    assert_eq!(runtime.hovered_panel_id.as_deref(), Some("bar:DP-1"));

    // 1. ShowTooltip schedules the 400ms initial delay — must NOT become visible immediately.
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "kylver.power".to_owned(),
            text: "Power & Battery (92%)".to_owned(),
            anchor_rect: None,
            monitor_name: Some("DP-1".to_owned()),
            monitor_global_id: Some(7),
            is_panel: false,
        },
        t0,
    );
    assert!(!runtime.tooltips.is_visible());
    assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.next_timeout(t0), Some(TOOLTIP_INITIAL_DELAY));

    // 2. Advancing to t0 + 400ms shows bar-tooltip at the exact clamped 2560x1440 geometry.
    let t_show = t0 + TOOLTIP_INITIAL_DELAY;
    runtime.tick_timers_at(t_show);
    assert!(runtime.tooltips.is_visible());
    assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

    check_initial_geometry(&runtime, &records, right_anchor);
    check_stationary_update(&mut runtime);
    check_watchdog(&mut runtime, t_show);
    let t_neighbor = handoff(&mut runtime, &bar_key, t_show);
    check_neighbor_geometry(&records, neighbor_anchor, &runtime.tooltips.tooltip_style());
    let t_reopen = click_and_rehover(&mut runtime, &bar_key, t_neighbor);
    cancel_pending(&mut runtime, bar_key, t_reopen);
}

fn record_anchors(runtime: &TestHost) -> (LogicalRect, LogicalRect) {
    // Record two real bar anchors near the right edge of the 2560x1440 monitor so clamping
    // proves real output dimensions are used instead of hardcoded 1440x900.
    let right_anchor = LogicalRect {
        x: 2470.0,
        y: 0.0,
        width: 72.0,
        height: 30.0,
    };
    let neighbor_anchor = LogicalRect {
        x: 2390.0,
        y: 0.0,
        width: 72.0,
        height: 30.0,
    };
    runtime.bar_anchors.record(BarWidgetAnchor {
        owner_id: "kylver.power".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(7),
        section: BarSection::Right,
        order: 1,
        rect: right_anchor,
        has_panel: true,
    });
    runtime.bar_anchors.record(BarWidgetAnchor {
        owner_id: "kylver.audio".to_owned(),
        monitor_name: "DP-1".to_owned(),
        monitor_global_id: Some(7),
        section: BarSection::Right,
        order: 0,
        rect: neighbor_anchor,
        has_panel: true,
    });

    (right_anchor, neighbor_anchor)
}

fn check_initial_geometry(runtime: &TestHost, records: &Records, right_anchor: LogicalRect) {
    let expected_req = TooltipRequest {
        owner_id: "kylver.power".to_owned(),
        text: "Power & Battery (92%)".to_owned(),
        anchor_rect: right_anchor,
        bar_edge: BarEdge::Top,
        is_panel: false,
        monitor_size: (2560.0, 1440.0),
        monitor_global_id: Some(7),
    };
    let expected_rect = compute_request_tooltip_rect(
        &expected_req,
        crate::overlay_host::estimate_tooltip_size_with_style(
            &expected_req.text,
            &runtime.tooltips.tooltip_style(),
        ),
        TOOLTIP_OFFSET_PX,
    );
    assert!(
        expected_rect.x > 2000.0,
        "tooltip on 2560x1440 right-edge anchor must stay past 2000px (not clamped to 1440)"
    );
    let expected_geom = expected_rect.to_protocol_geometry();
    {
        let rec = records.lock().expect("records");
        let last_tt_geom = rec
            .geometries
            .iter()
            .rev()
            .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
            .map(|(_, g)| *g);
        assert_eq!(last_tt_geom, Some(expected_geom));
        let last_tt_vis = rec
            .visibilities
            .iter()
            .rev()
            .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
            .map(|(_, v)| *v);
        assert_eq!(last_tt_vis, Some(true));
    }
    assert_eq!(
        runtime.panels[TOOLTIP_SURFACE_ID].logical_size,
        (expected_rect.width, expected_rect.height)
    );
    assert_eq!(runtime.panels[TOOLTIP_SURFACE_ID].scale, 1.5);
}

fn check_stationary_update(runtime: &mut TestHost) {
    let before = runtime.panels[TOOLTIP_SURFACE_ID].logical_size;
    runtime.handle_action(ShellAction::SyncBarTooltip {
        owner: "kylver.power".to_owned(),
        text: "Charging".to_owned(),
        monitor_global_id: Some(7),
    });
    let active = runtime.tooltips.visible_request().expect("still visible");
    assert_eq!(active.text, "Charging");
    assert!(runtime.panels[TOOLTIP_SURFACE_ID].logical_size.0 < before.0);
}

fn check_watchdog(runtime: &mut TestHost, t_show: Instant) {
    // 3. Stationary pointer (ZERO PointerMove events): tooltip must stay visible at +100ms
    // AND +500ms without self-destructing or busy-spinning.
    for step in 1..=5 {
        let t_tick = t_show + TOOLTIP_WATCHDOG_INTERVAL * step;
        runtime.tick_timers_at(t_tick);
        assert!(
            runtime.tooltips.is_visible(),
            "stationary hover must keep tooltip visible at +{}ms with zero PointerMove events",
            step * 100
        );
        assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
        assert_eq!(
            runtime.next_timeout(t_tick),
            Some(TOOLTIP_WATCHDOG_INTERVAL)
        );
    }
}

fn handoff(runtime: &mut TestHost, bar_key: &SurfaceKey, t_show: Instant) -> Instant {
    // 4. Warm handoff: PointerLeave hides bar-tooltip while keeping the 400ms warm window,
    // then hovering neighbor widget within 400ms reveals immediately in 0ms!
    let t_leave = t_show + Duration::from_millis(520);
    runtime.handle_pointer_leave_at(bar_key.clone(), t_leave);
    assert!(!runtime.tooltips.is_visible());
    assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    assert!(runtime.hovered_panel_id.is_none());

    let t_neighbor = t_leave + Duration::from_millis(150);
    runtime.handle_pointer_move_at(bar_key.clone(), (2420.0, 15.0), t_neighbor);
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "kylver.audio".to_owned(),
            text: "Volume 65%".to_owned(),
            anchor_rect: None,
            monitor_name: Some("DP-1".to_owned()),
            monitor_global_id: Some(7),
            is_panel: false,
        },
        t_neighbor,
    );
    assert!(
        runtime.tooltips.is_visible(),
        "warm handoff within 400ms must reveal neighbor tooltip in 0ms"
    );
    assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
    t_neighbor
}

fn check_neighbor_geometry(
    records: &Records,
    neighbor_anchor: LogicalRect,
    tooltip_style: &crate::overlay_host::TooltipStyle,
) {
    let neighbor_expected = compute_request_tooltip_rect(
        &TooltipRequest {
            owner_id: "kylver.audio".to_owned(),
            text: "Volume 65%".to_owned(),
            anchor_rect: neighbor_anchor,
            bar_edge: BarEdge::Top,
            is_panel: false,
            monitor_size: (2560.0, 1440.0),
            monitor_global_id: Some(7),
        },
        crate::overlay_host::estimate_tooltip_size_with_style("Volume 65%", tooltip_style),
        TOOLTIP_OFFSET_PX,
    )
    .to_protocol_geometry();
    {
        let rec = records.lock().expect("records");
        let last_tt_geom = rec
            .geometries
            .iter()
            .rev()
            .find(|(id, _)| id == TOOLTIP_SURFACE_ID)
            .map(|(_, g)| *g);
        assert_eq!(last_tt_geom, Some(neighbor_expected));
    }
}

fn click_and_rehover(runtime: &mut TestHost, bar_key: &SurfaceKey, t_neighbor: Instant) -> Instant {
    // 5. PointerButton { pressed: true } dismisses immediately and clears warm handoff.
    let t_click = t_neighbor + Duration::from_millis(20);
    runtime.handle_pointer_button_at(
        bar_key.clone(),
        PointerClick {
            x: 2420.0,
            y: 15.0,
            button: PointerButton::Primary,
            pressed: true,
        },
        t_click,
    );
    assert!(!runtime.tooltips.is_visible());
    assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

    // A label change queued by the click must not reopen the dismissed tooltip.
    runtime.handle_action(ShellAction::SyncBarTooltip {
        owner: "kylver.audio".to_owned(),
        text: "Muted".to_owned(),
        monitor_global_id: Some(7),
    });
    assert!(runtime.tooltips.pending_or_visible_request().is_none());

    // 6. Stale hover watchdog: after revealing, if hovered_panel_id becomes None, watchdog
    // hides bar-tooltip at +100ms.
    let t_rehover = t_click + Duration::from_millis(50);
    runtime.handle_pointer_move_at(bar_key.clone(), (2420.0, 15.0), t_rehover);
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "kylver.audio".to_owned(),
            text: "Volume 65%".to_owned(),
            anchor_rect: None,
            monitor_name: Some("DP-1".to_owned()),
            monitor_global_id: Some(7),
            is_panel: false,
        },
        t_rehover,
    );
    let t_reopen = t_rehover + TOOLTIP_INITIAL_DELAY;
    runtime.tick_timers_at(t_reopen);
    assert!(runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

    runtime.hovered_panel_id = None;
    runtime.hovered_panel_surface = None;
    runtime.tick_timers_at(t_reopen + TOOLTIP_WATCHDOG_INTERVAL);
    assert!(
        !runtime.tooltips.is_visible(),
        "stale hover watchdog must hide tooltip when hovered_panel_id is None"
    );
    assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());

    t_reopen
}

fn cancel_pending(runtime: &mut TestHost, bar_key: SurfaceKey, t_reopen: Instant) {
    // 7. Phantom Pending cancellation: if hover is lost while Pending (before 400ms elapses),
    // tick_timers_at must cancel Pending via watchdog_tick(now, false) and NEVER reveal.
    let t_pending =
        t_reopen + TOOLTIP_WATCHDOG_INTERVAL + TOOLTIP_WARM_WINDOW + Duration::from_millis(50);
    runtime.tick_timers_at(t_pending);
    runtime.handle_pointer_move_at(bar_key, (2420.0, 15.0), t_pending);
    runtime.handle_show_tooltip_at(
        ShowTooltipParams {
            owner: "kylver.audio".to_owned(),
            text: "Volume 65%".to_owned(),
            anchor_rect: None,
            monitor_name: Some("DP-1".to_owned()),
            monitor_global_id: Some(7),
            is_panel: false,
        },
        t_pending,
    );
    assert!(runtime.tooltips.pending_or_visible_request().is_some());
    assert!(!runtime.tooltips.is_visible());

    // Lose hover before the 400ms reveal deadline without PointerLeave.
    runtime.hovered_panel_id = None;
    runtime.hovered_panel_surface = None;
    runtime.tick_timers_at(t_pending + TOOLTIP_INITIAL_DELAY);
    assert!(
        !runtime.tooltips.is_visible(),
        "lost hover during Pending phase must cancel tooltip instead of revealing a phantom"
    );
    assert!(runtime.tooltips.pending_or_visible_request().is_none());
    assert!(!runtime.panels[TOOLTIP_SURFACE_ID].driver.is_visible());
}
