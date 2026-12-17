// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn status_bar_captures_real_anchors_and_emits_hover_tooltips() {
    let anchors = Arc::new(BarAnchorRegistry::new());
    let output = OutputInfo::new(42, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let mut snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
    snap.config.bar.position = BarEdge::Bottom;
    let ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(snap),
        Some(output.clone()),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );

    let mut bar = StatusBar::for_output(&output)
        .with_bar_anchors(Arc::clone(&anchors))
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(ctx)
        .expect("create status bar");
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    // Settle layout + on_layout callbacks.
    settle_layout(&mut bar, &dispatcher);
    assert_bottom_anchors(&anchors);
    let hover_expect = |bar: &mut TestBar, key: &str, expected_text: &str| {
        let local = bar
            .cpu_runtime()
            .runtime()
            .state
            .layout_rect(key)
            .unwrap_or_else(|| panic!("missing layout rect for `{key}`"));
        bar.on_pointer_move(local.x + local.width * 0.5, local.y + local.height * 0.5);
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("hover step");
        assert_bottom_tooltip(&rx, key, expected_text)
    };
    let launcher_rect = hover_expect(&mut bar, "bar-launcher-btn", "Start Menu (Mod+Space)");
    let ws1_rect = hover_expect(
        &mut bar,
        "bar-ws-1",
        "Workspace 1 (dwindle) — Click to cycle layout",
    );
    let ws2_rect = hover_expect(&mut bar, "bar-ws-2", "Workspace 2 (0 windows)");
    let ws3_rect = hover_expect(&mut bar, "bar-ws-3", "Workspace 3 (1 window)");

    // Distinct buttons must have distinct horizontal anchor positions.
    assert!(launcher_rect.x < ws1_rect.x);
    assert!(ws1_rect.x < ws2_rect.x);
    assert!(ws2_rect.x < ws3_rect.x);

    // Moving pointer off the bar emits HideTooltip for the last hovered owner.
    bar.on_pointer_leave();
    let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("leave step");
    let mut saw_hide = false;
    while let Ok(action) = rx.try_recv() {
        if action
            == (ShellAction::HideTooltip {
                owner: Some("bar-ws-3".to_owned()),
            })
        {
            saw_hide = true;
        }
    }
    assert!(saw_hide, "pointer leave must emit HideTooltip for bar-ws-3");
}

fn assert_bottom_anchors(anchors: &BarAnchorRegistry) {
    // All built-in controls must record real translated bottom-edge anchors (y >= 870.0).
    for key in [
        "bar-launcher-btn",
        "bar-ws-1",
        "bar-ws-2",
        "bar-ws-3",
        "bar-clock",
    ] {
        let entry = anchors
            .get(Some("DP-1"), Some(42), key)
            .unwrap_or_else(|| panic!("expected BarAnchorRegistry entry for `{key}`"));
        assert!(
            entry.rect.width > 10.0 && entry.rect.height > 10.0,
            "anchor `{key}` must not be dummy [0,0,1,1]: {:?}",
            entry.rect
        );
        assert!(
            entry.rect.y >= 865.0,
            "bottom bar anchor `{key}` must be translated to bottom output coordinates: {:?}",
            entry.rect
        );
    }
    assert!(
        anchors
            .get(Some("DP-1"), Some(42), "bar-layout-chip")
            .is_none(),
        "bar-layout-chip must not be registered in BarAnchorRegistry"
    );
    assert!(
        anchors
            .get(Some("DP-1"), Some(42), "bar-window-count")
            .is_none(),
        "bar-window-count must not be registered in BarAnchorRegistry"
    );
}

fn assert_bottom_tooltip(
    rx: &mpsc::Receiver<ShellAction>,
    key: &str,
    expected_text: &str,
) -> LogicalRect {
    let action = rx
        .try_iter()
        .filter(|action| matches!(action, ShellAction::ShowTooltip { .. }))
        .last();
    let Some(ShellAction::ShowTooltip {
        owner,
        text,
        anchor_rect,
        monitor_name: mon_name,
        monitor_global_id: mon_gid,
        is_panel,
    }) = action
    else {
        panic!("expected ShowTooltip on hover for `{key}`")
    };
    assert_eq!(owner, key);
    assert_eq!(text, expected_text);
    assert_tooltip_monitor(mon_name.as_deref(), mon_gid, is_panel);
    let rect = anchor_rect.expect("ShowTooltip must carry real anchor_rect");
    assert!(rect.width > 10.0 && rect.height > 10.0 && rect.y >= 865.0);
    rect
}

fn assert_tooltip_monitor(mon_name: Option<&str>, mon_gid: Option<u32>, is_panel: bool) {
    assert_eq!(mon_name, Some("DP-1"));
    assert_eq!(mon_gid, Some(42));
    assert!(!is_panel);
}

fn last_launcher_rect(rx: &mpsc::Receiver<ShellAction>) -> Option<LogicalRect> {
    let mut hovered_rect = None;
    while let Ok(action) = rx.try_recv() {
        if let ShellAction::ShowTooltip {
            owner, anchor_rect, ..
        } = action
            && owner == "bar-launcher-btn"
        {
            hovered_rect = anchor_rect;
        }
    }
    hovered_rect
}

#[test]
fn status_bar_edge_switch_retranslates_anchors_and_tooltips_without_relayout() {
    let anchors = Arc::new(BarAnchorRegistry::new());
    let output = OutputInfo::new(42, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let mut snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
    snap.config.bar.position = BarEdge::Top;
    let top_ctx = bar_context(output.clone(), snap.clone());

    let mut bar = StatusBar::for_output(&output)
        .with_bar_anchors(Arc::clone(&anchors))
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(top_ctx)
        .expect("create top status bar");
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    // Settle layout on Top edge.
    settle_layout(&mut bar, &dispatcher);

    let top_entry = anchors
        .get(Some("DP-1"), Some(42), "bar-launcher-btn")
        .expect("top launcher anchor");
    assert!(
        top_entry.rect.y.abs() < 1.0,
        "top bar anchor must start near y=0: {:?}",
        top_entry.rect
    );

    // Switch BarEdge::Top -> BarEdge::Bottom with identical panel-local dimensions so Rune
    // does not re-fire `on_layout` for unchanged controls.
    snap.config.bar.position = BarEdge::Bottom;
    let bottom_ctx = bar_context(output, snap);
    bar.on_context(&bottom_ctx);
    let _ = bar
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step after edge switch");

    // BarAnchorRegistry must be immediately re-translated to Bottom coordinates.
    let bottom_entry = anchors
        .get(Some("DP-1"), Some(42), "bar-launcher-btn")
        .expect("bottom launcher anchor");
    assert!(
        bottom_entry.rect.y >= 865.0,
        "sync_context must re-translate BarAnchorRegistry to bottom edge: {:?}",
        bottom_entry.rect
    );

    // Hovering bar-launcher-btn must immediately emit Bottom-translated anchor_rect.
    let local = bar
        .cpu_runtime()
        .runtime()
        .state
        .layout_rect("bar-launcher-btn")
        .expect("local launcher rect");
    bar.on_pointer_move(local.x + local.width * 0.5, local.y + local.height * 0.5);
    let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("hover step");
    let hovered_rect = last_launcher_rect(&rx);
    let rect = hovered_rect.expect("ShowTooltip must carry translated anchor_rect");
    assert!(
        rect.y >= 865.0,
        "hover ShowTooltip must use updated Bottom edge coordinates: {rect:?}"
    );
}

fn bar_context(output: OutputInfo, snap: ShellSnapshot) -> SurfaceContext {
    SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(snap),
        Some(output),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    )
}

#[test]
fn status_bar_shell_component_preserves_tooltip_anchors_across_rebuilds_without_registry() {
    let output = OutputInfo::new(7, "eDP-1", 1440.0, 900.0, 1.0, 60_000);
    let mut snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
    snap.config.bar.position = BarEdge::Top;
    let ctx = bar_context(output.clone(), snap.clone());

    // Mount StatusBar as a ShellComponent with bar_anchors: None.
    let bar = StatusBar::for_output(&output);
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let mut driver =
        kylver_shell_core::ComponentPanelDriver::new(Box::new(bar), ctx, dispatcher.clone())
            .expect("mount StatusBar ShellComponent");

    // Frame 1 & 2 capture initial panel-local rects.
    let _ = driver.step_frame(0.0, &dispatcher).expect("frame 1");
    let _ = driver.step_frame(1.0 / 60.0, &dispatcher).expect("frame 2");

    // Trigger a Frame 3 rebuild (e.g. 1 Hz clock tick) where panel-local rects do not move.
    snap.clock.time_seconds = "12:34:57".to_owned();
    let tick_ctx = bar_context(output.clone(), snap.clone());
    driver.on_context(&tick_ctx);
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("frame 3 clock rebuild");

    // Hover over the leftmost launcher button: must still emit Some(anchor_rect) even without
    // BarAnchorRegistry attached.
    driver.on_pointer_move(18.0, 15.0);
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("hover frame after rebuild");
    let top_rect = last_launcher_rect(&rx);
    let rect = top_rect
            .expect("ShellComponent StatusBar must preserve anchor_rect across rebuilds even when bar_anchors is None");
    assert!(
        rect.width > 10.0 && rect.height > 10.0 && rect.y.abs() < 1.0,
        "expected valid top-edge launcher rect: {rect:?}"
    );

    // Now switch BarEdge::Top -> BarEdge::Bottom and hover again without relayout: must
    // dynamically re-translate the persisted panel-local rect to bottom coordinates.
    driver.on_pointer_leave();
    let _ = driver.step_frame(1.0 / 60.0, &dispatcher).expect("leave");
    snap.config.bar.position = BarEdge::Bottom;
    let bottom_ctx = bar_context(output, snap);
    driver.on_context(&bottom_ctx);
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("bottom rebuild");

    while rx.try_recv().is_ok() {}
    driver.on_pointer_move(18.0, 15.0);
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("bottom hover");
    let bottom_rect = last_launcher_rect(&rx);
    let bottom =
        bottom_rect.expect("ShellComponent StatusBar must emit anchor_rect after edge switch");
    assert!(
        bottom.y >= 865.0,
        "ShellComponent StatusBar must dynamically re-translate to Bottom edge: {bottom:?}"
    );
}
