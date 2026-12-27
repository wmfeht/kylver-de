// SPDX-License-Identifier: MIT

use super::*;

struct TrayTooltipTestState {
    tree: Option<ViewNode>,
    sink: Arc<RecordingSink>,
    tooltip_anchors: Arc<TooltipAnchorCache>,
    actions: Vec<ShellAction>,
}

impl LuauHostTarget for TrayTooltipTestState {
    fn emit_shell_action(&mut self, action: ShellAction) {
        self.actions.push(action);
    }
}

fn tray_row() -> ViewNode {
    let make_tray_btn = |key: &str, tip: &str| ViewNode::BarIconButton {
        props: NodeProps {
            style: NodeStyle::default(),
            events: ActionBinding {
                key: Some(key.to_owned()),
                tooltip: Some(tip.to_owned()),
                ..ActionBinding::default()
            },
        },
        glyph: Some("bell".to_owned()),
        svg: None,
        font_family: None,
        slot: LuauBarSlotKind::Icon,
        active: false,
        opacity: None,
        color: None,
        label: None,
    };

    ViewNode::Row {
        props: NodeProps {
            style: NodeStyle {
                gap: Some(4.0),
                ..NodeStyle::default()
            },
            events: ActionBinding::default(),
        },
        children: vec![
            make_tray_btn("tray-discord", "Discord"),
            make_tray_btn("tray-slack", "Slack"),
            make_tray_btn("tray-obs", "OBS Studio"),
        ],
    }
}

fn tray_runtime() -> CpuPanelRuntime<TrayTooltipTestState> {
    let sink = Arc::new(RecordingSink::default());
    let tooltip_anchors = Arc::new(TooltipAnchorCache::default());

    let tray_row = tray_row();

    let state = TrayTooltipTestState {
        tree: Some(tray_row),
        sink: Arc::clone(&sink),
        tooltip_anchors: Arc::clone(&tooltip_anchors),
        actions: Vec::new(),
    };
    CpuPanelRuntime::new(
        "test-tray-tooltips",
        state,
        |s: &TrayTooltipTestState, _cx| {
            let look = KylverLook::default();
            let metrics = BarMetrics::from_look(&look);
            let ctx = RenderViewCtx::bar(
                &look,
                BarEdge::Top,
                metrics,
                "kylver.tray",
                Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
            )
            .with_monitor(Some("DP-1".to_owned()), Some(11))
            .with_bar_geometry(30.0, Some((16.0, 8.0)), (1920.0, 1080.0), 0.0)
            .with_tooltip_anchors(Arc::clone(&s.tooltip_anchors));
            s.tree.as_ref().map_or_else(el, |node| {
                render_view_node_for::<TrayTooltipTestState>(node, &ctx)
            })
        },
        (1888.0, 30.0),
        1.0,
    )
    .expect("create tray tooltip runtime")
}

struct Tooltip {
    owner: String,
    text: String,
    anchor: Option<LogicalRect>,
    monitor: Option<String>,
    id: Option<u32>,
    is_panel: bool,
}

fn tooltip(actions: &[ShellAction]) -> Option<Tooltip> {
    actions.iter().find_map(|action| match action {
        ShellAction::ShowTooltip {
            owner,
            text,
            anchor_rect,
            monitor_name,
            monitor_global_id,
            is_panel,
        } => Some(Tooltip {
            owner: owner.clone(),
            text: text.clone(),
            anchor: *anchor_rect,
            monitor: monitor_name.clone(),
            id: *monitor_global_id,
            is_panel: *is_panel,
        }),
        _ => None,
    })
}

fn settle_layout<S: 'static>(rt: &mut CpuPanelRuntime<S>) {
    // Settle layout + on_layout callbacks across two frames.
    let _ = rt.step_frame(0.0, Default::default()).expect("frame 1");
    rt.mark_dirty();
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("frame 2");
}

fn capture_icon(
    rt: &mut CpuPanelRuntime<TrayTooltipTestState>,
    px: f32,
    expected_tip: &str,
) -> (String, LogicalRect) {
    rt.runtime_mut().state.actions.clear();
    rt.pointer_move(px, 15.0);
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("hover frame");

    let show = tooltip(&rt.runtime().state.actions)
        .unwrap_or_else(|| panic!("expected ShowTooltip for `{expected_tip}` at x={px}"));

    assert_eq!(show.text, expected_tip);

    check_tray_monitor(&show);

    let rect = show.anchor.expect("captured anchor_rect must be Some");
    assert!(
        rect.width > 10.0 && rect.height > 10.0,
        "captured rect must not be dummy [0,0,1,1]: {rect:?}"
    );
    // Floating margin_x=16, margin_y=8 shifts bar origin to (16, 8).
    assert!(
        rect.x >= 16.0 && (rect.y - 8.0).abs() < 1.0,
        "bar rect must be translated by floating margins: {rect:?}"
    );

    (show.owner, rect)
}

fn check_tray_monitor(show: &Tooltip) {
    assert_eq!(show.monitor.as_deref(), Some("DP-1"));
    assert_eq!(show.id, Some(11));
    assert!(!show.is_panel);
}

#[test]
fn multi_button_luau_bar_extension_captures_distinct_per_icon_tooltip_anchors() {
    let mut rt = tray_runtime();
    settle_layout(&mut rt);

    // Icon slot width is ~28px with 4px gap -> centers at ~14, ~46, ~78.
    let mut captured = Vec::new();
    for (px, expected_tip) in [(14.0, "Discord"), (46.0, "Slack"), (78.0, "OBS Studio")] {
        captured.push(capture_icon(&mut rt, px, expected_tip));
    }

    // All 3 icons must have distinct owner keys and strictly increasing x coordinates.
    assert_ne!(captured[0].0, captured[1].0);
    assert_ne!(captured[1].0, captured[2].0);

    let [first, second, third] = [captured[0].1, captured[1].1, captured[2].1];
    assert!(first.x < second.x);
    assert!(second.x < third.x);

    // Pointer leave emits HideTooltip for the last hovered icon owner.
    rt.runtime_mut().state.actions.clear();
    rt.pointer_leave();
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("leave frame");
    assert!(
        rt.runtime()
            .state
            .actions
            .contains(&ShellAction::HideTooltip {
                owner: Some(captured[2].0.clone()),
            })
    );
}

fn panel_runtime() -> CpuPanelRuntime<TestRuntimeState> {
    let sink = Arc::new(RecordingSink::default());
    let btn_node = ViewNode::Button {
        props: NodeProps {
            style: NodeStyle {
                width: Some(120.0),
                height: Some(32.0),
                ..NodeStyle::default()
            },
            events: ActionBinding {
                key: Some("power-lock".to_owned()),
                tooltip: Some("Lock Screen".to_owned()),
                ..ActionBinding::default()
            },
        },
        label: "Lock".to_owned(),
        icon: None,
        icon_color: None,
        variant: ButtonVariant::Default,
        disabled: false,
        active: false,
    };

    let state = TestRuntimeState {
        tree: Some(btn_node),
        sink: Arc::clone(&sink),
        actions: Vec::new(),
    };
    CpuPanelRuntime::new(
        "test-panel-tooltip",
        state,
        |s: &TestRuntimeState, _cx| {
            let look = KylverLook::default();
            let ctx = RenderViewCtx::panel(
                &look,
                "kylver.power",
                Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
            )
            .with_monitor(Some("eDP-1".to_owned()), Some(3))
            .with_panel_surface(true, (1000.0, 42.0), (1440.0, 900.0));
            s.tree.as_ref().map_or_else(el, |node| {
                render_view_node_for::<TestRuntimeState>(node, &ctx)
            })
        },
        (320.0, 200.0),
        1.0,
    )
    .expect("create panel tooltip runtime")
}

#[test]
fn luau_panel_button_captures_panel_origin_translated_tooltip_anchor() {
    let mut rt = panel_runtime();
    settle_layout(&mut rt);

    rt.pointer_move(40.0, 16.0);
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("hover frame");

    let found =
        tooltip(&rt.runtime().state.actions).expect("expected ShowTooltip for panel button");

    assert_eq!(found.owner, "luau:kylver.power:power-lock");
    assert_eq!(found.text, "Lock Screen");

    check_panel_anchor(&found);
}

fn check_panel_anchor(found: &Tooltip) {
    assert_eq!(found.monitor.as_deref(), Some("eDP-1"));
    assert_eq!(found.id, Some(3));
    assert!(
        found.is_panel,
        "panel control tooltip must set is_panel = true"
    );
    let rect = found.anchor.expect("panel button must capture anchor_rect");

    let translated = rect.x >= 1000.0 && rect.y >= 42.0;
    let sized = rect.width >= 100.0 && rect.height >= 24.0;
    assert!(
        translated && sized,
        "panel tooltip anchor must include panel_origin offset: {rect:?}"
    );
}

struct DynamicEdgeState {
    tree: ViewNode,
    sink: Arc<RecordingSink>,
    tooltip_anchors: Arc<TooltipAnchorCache>,
    bar_edge: BarEdge,
    floating_margins: Option<(f32, f32)>,
    actions: Vec<ShellAction>,
}

impl LuauHostTarget for DynamicEdgeState {
    fn emit_shell_action(&mut self, action: ShellAction) {
        self.actions.push(action);
    }
}

fn dynamic_runtime() -> CpuPanelRuntime<DynamicEdgeState> {
    let btn = ViewNode::BarIconButton {
        props: NodeProps {
            style: NodeStyle::default(),
            events: ActionBinding {
                key: Some("net-btn".to_owned()),
                tooltip: Some("Wi-Fi Connected".to_owned()),
                ..ActionBinding::default()
            },
        },
        glyph: Some("wifi".to_owned()),
        svg: None,
        font_family: None,
        slot: LuauBarSlotKind::Icon,
        active: false,
        opacity: None,
        color: None,
        label: None,
    };

    let state = DynamicEdgeState {
        tree: btn,
        sink: Arc::new(RecordingSink::default()),
        tooltip_anchors: Arc::new(TooltipAnchorCache::default()),
        bar_edge: BarEdge::Top,
        floating_margins: None,
        actions: Vec::new(),
    };

    CpuPanelRuntime::new(
        "test-dynamic-edge-tooltip",
        state,
        |s: &DynamicEdgeState, _cx| {
            let look = KylverLook::default();
            let metrics = BarMetrics::from_look(&look);
            let ctx = RenderViewCtx::bar(
                &look,
                s.bar_edge,
                metrics,
                "kylver.network",
                Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
            )
            .with_monitor(Some("DP-1".to_owned()), Some(9))
            .with_bar_geometry(30.0, s.floating_margins, (1440.0, 900.0), 0.0)
            .with_tooltip_anchors(Arc::clone(&s.tooltip_anchors));
            render_view_node_for::<DynamicEdgeState>(&s.tree, &ctx)
        },
        (1440.0, 30.0),
        1.0,
    )
    .expect("create dynamic edge tooltip runtime")
}

#[test]
fn luau_bar_tooltip_retranslates_immediately_on_bar_edge_change_without_relayout() {
    let mut rt = dynamic_runtime();

    // Frame 1 & 2 lay out the widget at panel-local (0, 0) on BarEdge::Top.
    settle_layout(&mut rt);

    // Hover while on Top edge: anchor_rect.y must be ~0.0.
    rt.pointer_move(14.0, 15.0);
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("top hover");
    let top_rect = rt
        .runtime()
        .state
        .actions
        .iter()
        .find_map(|a| match a {
            ShellAction::ShowTooltip { anchor_rect, .. } => *anchor_rect,
            _ => None,
        })
        .expect("top edge ShowTooltip must include anchor_rect");
    assert!(
        top_rect.y.abs() < 1.0,
        "top bar tooltip anchor must sit near y=0: {top_rect:?}"
    );

    // Leave, then switch BarEdge::Top -> BarEdge::Bottom + floating margins without moving the
    // widget's panel-local rect (so Rune does NOT re-fire on_layout).
    rt.pointer_leave();
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("leave");
    let _ = rt.update_state(|s, _tx| {
        s.actions.clear();
        s.bar_edge = BarEdge::Bottom;
        s.floating_margins = Some((12.0, 8.0));
        true
    });
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("rebuild after edge switch");

    // Hover again at the exact same panel-local coordinates: anchor_rect must immediately
    // reflect Bottom edge (y = 900 - 30 - 8 = 862) and floating x offset (12).
    rt.pointer_move(14.0, 15.0);
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("bottom hover");
    let bottom_rect = rt
        .runtime()
        .state
        .actions
        .iter()
        .find_map(|a| match a {
            ShellAction::ShowTooltip { anchor_rect, .. } => *anchor_rect,
            _ => None,
        })
        .expect("bottom edge ShowTooltip must include anchor_rect");
    assert!(
        (bottom_rect.x - 12.0).abs() < 1.0 && (bottom_rect.y - 862.0).abs() < 1.0,
        "bottom floating bar tooltip anchor must re-translate dynamically without relayout: {bottom_rect:?}"
    );
}

#[test]
fn tooltip_anchor_cache_lru_preserves_active_widgets_under_capacity_pressure() {
    let cache = TooltipAnchorCache::new(3);
    let rect = |x: f32| LogicalRect {
        x,
        y: 0.0,
        width: 28.0,
        height: 30.0,
    };

    cache.insert("mounted-a".to_owned(), rect(10.0));
    cache.insert("stale-b".to_owned(), rect(40.0));
    cache.insert("mounted-c".to_owned(), rect(70.0));
    assert_eq!(cache.len(), 3);

    // Simulate view rebuild touching actively mounted widgets `mounted-a` and `mounted-c`
    // while `stale-b` is unmounted and untouched.
    assert_eq!(cache.get_and_touch("mounted-a"), Some(rect(10.0)));
    assert_eq!(cache.get_and_touch("mounted-c"), Some(rect(70.0)));

    // Inserting a new entry at capacity must evict ONLY the oldest untouched key (`stale-b`),
    // never clearing actively mounted entries.
    cache.insert("new-d".to_owned(), rect(100.0));
    assert_eq!(cache.len(), 3);

    for (key, expected) in [
        ("stale-b", None),
        ("mounted-a", Some(rect(10.0))),
        ("mounted-c", Some(rect(70.0))),
        ("new-d", Some(rect(100.0))),
    ] {
        assert_eq!(cache.get(key), expected);
    }
}

struct DisableTooltipState {
    enabled: bool,
    sink: Arc<RecordingSink>,
    tooltip_anchors: Arc<TooltipAnchorCache>,
    actions: Vec<ShellAction>,
}

impl LuauHostTarget for DisableTooltipState {
    fn emit_shell_action(&mut self, action: ShellAction) {
        self.actions.push(action);
    }
}

fn disable_tooltip_runtime(
    tooltip_anchors: Arc<TooltipAnchorCache>,
) -> CpuPanelRuntime<DisableTooltipState> {
    let state = DisableTooltipState {
        enabled: true,
        sink: Arc::new(RecordingSink::default()),
        tooltip_anchors,
        actions: Vec::new(),
    };
    CpuPanelRuntime::new(
        "test-disable-tooltip",
        state,
        |s: &DisableTooltipState, _cx| {
            let look = KylverLook::default();
            let ctx = RenderViewCtx::panel(
                &look,
                "kylver.theme-picker",
                Arc::clone(&s.sink) as Arc<dyn LuauActionSink>,
            )
            .with_tooltip_anchors(Arc::clone(&s.tooltip_anchors));
            let tooltip = s.enabled.then(|| "Previous theme".to_owned());
            let node = ViewNode::Box {
                props: NodeProps {
                    style: NodeStyle {
                        width: Some(48.0),
                        height: Some(64.0),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("theme-nav-prev".to_owned()),
                        tooltip,
                        ..ActionBinding::default()
                    },
                },
                children: Vec::new(),
            };
            render_view_node_for::<DisableTooltipState>(&node, &ctx)
        },
        (160.0, 120.0),
        1.0,
    )
    .expect("create disable tooltip runtime")
}

#[test]
fn hovered_tooltip_clears_immediately_when_control_loses_tooltip_while_stationary() {
    let (tx, rx) = std::sync::mpsc::channel();
    let cache = Arc::new(TooltipAnchorCache::for_panel(ShellDispatcher::from_mpsc(
        tx,
    )));
    let mut rt = disable_tooltip_runtime(cache);
    settle_layout(&mut rt);

    rt.pointer_move(24.0, 32.0);
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("hover frame");
    let shown = tooltip(&rt.runtime().state.actions).expect("expected ShowTooltip");
    assert_eq!(shown.owner, "luau:kylver.theme-picker:theme-nav-prev");
    assert_eq!(shown.text, "Previous theme");
    assert!(rx.try_recv().is_err());

    let _ = rt.update_state(|s, _tx| {
        s.actions.clear();
        s.enabled = false;
        true
    });
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("rebuild after disabling button");

    let dispatched: Vec<ShellAction> = rx.try_iter().collect();
    assert_eq!(
        dispatched,
        vec![ShellAction::HideTooltip {
            owner: Some("luau:kylver.theme-picker:theme-nav-prev".to_owned()),
        }],
        "disabling a hovered button must immediately emit HideTooltip under a stationary pointer"
    );
}

struct CountingTooltipState {
    view_calls: Arc<std::sync::atomic::AtomicUsize>,
    tooltip_anchors: Arc<TooltipAnchorCache>,
    actions: Vec<ShellAction>,
}

impl LuauHostTarget for CountingTooltipState {
    fn emit_shell_action(&mut self, action: ShellAction) {
        self.actions.push(action);
    }
}

fn counting_tooltip_runtime(
    view_calls: Arc<std::sync::atomic::AtomicUsize>,
) -> CpuPanelRuntime<CountingTooltipState> {
    let state = CountingTooltipState {
        view_calls,
        tooltip_anchors: Arc::new(TooltipAnchorCache::default()),
        actions: Vec::new(),
    };
    CpuPanelRuntime::new(
        "test-tooltip-live-only",
        state,
        |s: &CountingTooltipState, _cx| {
            s.view_calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let look = KylverLook::default();
            let ctx = RenderViewCtx::panel(&look, "kylver.audio", Arc::new(NoopActionSink))
                .with_tooltip_anchors(Arc::clone(&s.tooltip_anchors));
            let node = ViewNode::Box {
                props: NodeProps {
                    style: NodeStyle {
                        width: Some(64.0),
                        height: Some(32.0),
                        bg: Some("surface.card".to_owned()),
                        hover_bg: Some("surface.hover".to_owned()),
                        ..NodeStyle::default()
                    },
                    events: ActionBinding {
                        key: Some("mute-btn".to_owned()),
                        tooltip: Some("Mute audio".to_owned()),
                        ..ActionBinding::default()
                    },
                },
                children: Vec::new(),
            };
            render_view_node_for::<CountingTooltipState>(&node, &ctx)
        },
        (160.0, 64.0),
        1.0,
    )
    .expect("create runtime")
}

#[test]
fn hovering_tooltipped_luau_button_stays_live_only_without_view_rebuilds() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let view_calls = Arc::new(AtomicUsize::new(0));
    let mut rt = counting_tooltip_runtime(Arc::clone(&view_calls));

    settle_layout(&mut rt);
    let views_after_layout = view_calls.load(Ordering::Relaxed);
    assert_eq!(views_after_layout, 1);

    rt.pointer_move(32.0, 16.0);
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("hover frame");
    assert!(tooltip(&rt.runtime().state.actions).is_some());
    assert_eq!(view_calls.load(Ordering::Relaxed), views_after_layout);

    rt.pointer_leave();
    let _ = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("leave frame");
    assert_eq!(view_calls.load(Ordering::Relaxed), views_after_layout);
}
