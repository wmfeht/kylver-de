// SPDX-License-Identifier: MIT

use std::sync::mpsc;

use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary, WindowSummary, WorkspaceSnapshot};
use kylver_protocol::shm_ring::ShmRingReader;
use kylver_services::{KylverCompositorSnapshot, ServiceHub};
use kylver_shell_core::{
    KeyboardMode, PanelRole, RunePanelComponent, ShellComponent, SurfaceLayer, SurfaceSpec,
};
use rune::{FontSmoothing, PointerButton, el};

use super::*;

mod anchors;
mod rendering;
mod workspaces;

type TestBar = RunePanelComponent<StatusBarState>;

fn demo_snapshot(
    active_ws: u32,
    floating: bool,
    background: BarBackgroundMode,
) -> Arc<ShellSnapshot> {
    let hub = ServiceHub::offline();
    hub.update_compositor_snapshot(CompositorSnapshot {
        wayland_display: "wayland-test".to_owned(),
        xwayland_display: None,
        available_layouts: vec![
            "master".to_owned(),
            "dwindle".to_owned(),
            "scroll".to_owned(),
            "floating".to_owned(),
        ],
        focused_window_id: Some(77),
        shell_connected: true,
        theme_name: "kylver-dark".to_owned(),
        roundness_percent: 100,
        windows: demo_windows(active_ws, floating),
        outputs: vec![OutputSummary {
            name: "DP-1".to_owned(),
            width: 1440,
            height: 900,
            refresh_mhz: 60_000,
            scale_120: 120,
            focused: true,
            active_workspace: active_ws,
            active_layout: "dwindle".to_owned(),
            workspaces: demo_workspaces(active_ws),
            ..OutputSummary::default()
        }],
        panels: Vec::new(),
        capture: Default::default(),
        overview: None,
        compositor_fps: 60,
        compositor_cpu_tenths: 10,
        ..CompositorSnapshot::default()
    });
    let mut snap = hub.snapshot();
    snap.config.bar.background = background;
    Arc::new(snap)
}

fn demo_workspaces(active_ws: u32) -> Vec<WorkspaceSnapshot> {
    vec![
        WorkspaceSnapshot {
            id: 1,
            name: "1".to_owned(),
            layout_id: "dwindle".to_owned(),
            window_count: 2,
            active: active_ws == 1,
            urgent: false,
        },
        WorkspaceSnapshot {
            id: 3,
            name: "3".to_owned(),
            layout_id: "scroll".to_owned(),
            window_count: 1,
            active: active_ws == 3,
            urgent: false,
        },
        WorkspaceSnapshot {
            id: 7,
            name: "7".to_owned(),
            layout_id: "master".to_owned(),
            window_count: 1,
            active: active_ws == 7,
            urgent: false,
        },
    ]
}

fn demo_windows(active_ws: u32, floating: bool) -> Vec<WindowSummary> {
    vec![
        WindowSummary {
            id: 77,
            app_id: "foot".to_owned(),
            title: "cargo test --workspace — ~/dev/kylver-de".to_owned(),
            workspace_id: active_ws,
            focused: true,
            floating,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [12, 42, 700, 846],
            ..WindowSummary::default()
        },
        WindowSummary {
            id: 78,
            app_id: "firefox".to_owned(),
            title: "Documentation".to_owned(),
            workspace_id: 1,
            focused: false,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry: [724, 42, 704, 846],
            ..WindowSummary::default()
        },
    ]
}

fn make_test_bar(
    active_ws: u32,
    floating: bool,
    background: BarBackgroundMode,
) -> RunePanelComponent<StatusBarState> {
    let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let snap = demo_snapshot(active_ws, floating, background);
    let ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        snap,
        Some(output.clone()),
        (1440.0, 30.0),
        1.0,
        true,
    );
    StatusBar::for_output(&output)
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(ctx)
        .expect("create status bar rune component")
}

fn click_rect_center(
    component: &mut RunePanelComponent<StatusBarState>,
    key: &str,
    dispatcher: &ShellDispatcher,
) {
    let rect = component
        .cpu_runtime()
        .runtime()
        .state
        .layout_rect(key)
        .unwrap_or_else(|| panic!("expected layout rect for `{key}`"));
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    component.on_pointer_move(cx, cy);
    component.on_pointer_button(cx, cy, PointerButton::Primary, true);
    component.on_pointer_button(cx, cy, PointerButton::Primary, false);
    let _ = component
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("step after click");
}

fn next_non_tooltip_action(rx: &mpsc::Receiver<ShellAction>) -> ShellAction {
    while let Ok(action) = rx.try_recv() {
        if !matches!(
            action,
            ShellAction::ShowTooltip { .. } | ShellAction::HideTooltip { .. }
        ) {
            return action;
        }
    }
    panic!("expected a non-tooltip ShellAction")
}

fn settle_layout(bar: &mut TestBar, dispatcher: &ShellDispatcher) {
    let _ = bar.step_frame(0.0, dispatcher).expect("frame 1");
    bar.cpu_runtime_mut().mark_dirty();
    let _ = bar.step_frame(1.0 / 60.0, dispatcher).expect("frame 2");
}

fn assert_bar_role(spec: &SurfaceSpec) {
    assert_eq!(spec.role, PanelRole::Bar);
    assert_eq!(spec.layer, SurfaceLayer::Bar);
    assert_eq!(spec.keyboard_mode, KeyboardMode::None);
}

#[test]
fn bar_commands_show_hide_and_toggle_dispatch_and_update_visibility() {
    let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    let hide = bar
        .on_command("hide", &[], &dispatcher)
        .expect("hide command succeeds");
    assert_eq!(hide["visible"], false);
    assert_eq!(
        rx.try_recv().expect("hide action"),
        ShellAction::HidePanel("bar:DP-1".to_owned())
    );

    let show = bar
        .on_command("show", &[], &dispatcher)
        .expect("show command succeeds");
    assert_eq!(show["visible"], true);
    assert_eq!(
        rx.try_recv().expect("show action"),
        ShellAction::ShowPanel("bar:DP-1".to_owned())
    );

    let toggle = bar
        .on_command("toggle", &[], &dispatcher)
        .expect("toggle command succeeds");
    assert_eq!(toggle["visible"], false);
    assert_eq!(
        rx.try_recv().expect("toggle action"),
        ShellAction::TogglePanel("bar:DP-1".to_owned())
    );

    assert!(bar.on_command("unsupported", &[], &dispatcher).is_err());
}

#[test]
fn shell_component_trait_impl_supports_vertical_and_right_indicator_hook() {
    let output = OutputInfo::new(2, "HDMI-A-1", 1920.0, 1080.0, 1.0, 60_000);
    let hook: RightIndicatorsHook = Arc::new(|_ctx, look, _edge, _metrics| {
        vec![
            el().key("slice2-indicator")
                .w(16.0)
                .h(16.0)
                .fill(look.accent),
        ]
    });
    let bar = StatusBar::for_output(&output)
        .with_edge(BarEdge::Left)
        .with_background(BarBackgroundMode::Glassy)
        .with_right_indicators(hook);

    let spec = bar.spec();
    assert_eq!(spec.panel_id, "bar:HDMI-A-1");
    assert_bar_role(&spec);
    assert_eq!(spec.exclusive_zone, Some((BarEdge::Left, 32)));
    assert!(spec.glass_blur_px > 0);
    assert_eq!(bar.interested_slices(), &STATUS_BAR_SLICES);

    let snap = demo_snapshot(3, false, BarBackgroundMode::Glassy);
    let ctx = SurfaceContext::new(
        spec.panel_id.clone(),
        snap,
        Some(output),
        (32.0, 1080.0),
        1.0,
        true,
    );
    let dispatcher = ShellDispatcher::noop();
    let mut driver =
        kylver_shell_core::ComponentPanelDriver::new(Box::new(bar), ctx, dispatcher.clone())
            .expect("mount StatusBar as ComponentPanelDriver");

    let meta = driver
        .step_frame(0.0, &dispatcher)
        .expect("step vertical bar")
        .expect("initial vertical frame");
    assert!(meta.instance_count > 0);
    assert!(meta.atlas_dirty_y_end > meta.atlas_dirty_y_start);
}

#[test]
fn notched_status_bar_raises_exclusive_zone_and_shifts_clock_clear_of_cutout() {
    let output = OutputInfo::new(1, "eDP-1", 1440.0, 900.0, 1.0, 60_000);
    let notch = NotchSpec {
        connector: "eDP-1".to_owned(),
        height: 37.0,
        width: 200.0,
        edge: BarEdge::Top,
        notch_floor: None,
    };
    let mut snap = demo_snapshot(1, false, BarBackgroundMode::Opaque);
    Arc::make_mut(&mut snap).config.bar.display_cutouts_enabled = true;
    let ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        snap,
        Some(output.clone()),
        (1440.0, 37.0),
        1.0,
        true,
    );
    let mut bar = StatusBar::for_output(&output)
        .with_notch(Some(notch))
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(ctx)
        .expect("create notched bar");

    assert_eq!(bar.spec().exclusive_zone, Some((BarEdge::Top, 37)));
    let dispatcher = ShellDispatcher::noop();
    settle_layout(&mut bar, &dispatcher);

    let clock_rect = bar
        .cpu_runtime()
        .runtime()
        .state
        .layout_rect("bar-clock")
        .expect("clock laid out");
    // Centered 200px notch occupies [620.0, 820.0]; shifted clock must clear x >= 820.0.
    assert!(
        clock_rect.x >= 820.0,
        "expected shifted clock {:?} to clear centered notch [620, 820]",
        clock_rect
    );
}

#[test]
fn context_update_switches_glass_spec_theme_scale_and_active_workspace_behavior() {
    let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    assert_eq!(bar.glass_spec().blur_px, 0);
    assert_eq!(bar.glass_spec().opacity_u8, u8::MAX);

    // Push updated context with active workspace 3, Glassy background, and Tokyo Night theme.
    let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let mut next_snap = (*demo_snapshot(3, false, BarBackgroundMode::Glassy)).clone();
    next_snap.theme.tokens = kylver_tokens::tokyo_night();
    next_snap.theme.tokens.typography.base_size = 15.0;
    next_snap.theme.revision += 1;
    let next_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(next_snap),
        Some(output),
        (1440.0, 38.0),
        1.0,
        true,
    );

    bar.on_context(&next_ctx);
    assert!(
        bar.glass_spec().blur_px > 0,
        "glass_spec must update dynamically to Glassy"
    );
    assert_eq!(bar.cpu_runtime().runtime().state.look.name, "tokyo-night");
    assert!(
        (bar.cpu_runtime()
            .runtime()
            .state
            .effective_metrics()
            .font_scale
            - 1.25)
            .abs()
            < 1e-5
    );

    settle_layout(&mut bar, &dispatcher);

    // Workspace 3 is now active, so clicking it cycles layout; workspace 1 switches to 1.
    click_rect_center(&mut bar, "bar-ws-3", &dispatcher);
    assert_eq!(
        next_non_tooltip_action(&rx),
        ShellAction::CycleLayoutOnOutput("DP-1".to_owned())
    );
    click_rect_center(&mut bar, "bar-ws-1", &dispatcher);
    assert_eq!(
        next_non_tooltip_action(&rx),
        ShellAction::SwitchWorkspaceOnOutput {
            output_name: "DP-1".to_owned(),
            workspace_id: 1,
        }
    );
}

#[test]
fn status_bar_factory_integrates_with_shell_host_builder() {
    let hub = ServiceHub::offline();
    let cutouts = DisplayCutouts::empty();
    let _host = kylver_shell_core::ShellHost::new(hub.clone())
        .with_bar_factory(status_bar_factory(hub, cutouts));
}

#[test]
fn with_metrics_propagates_to_spec_rune_state_and_shell_component_view() {
    let custom_metrics = BarMetrics::from_base_size(18.0)
        .with_corner_radius(6.0)
        .with_border_width(2.0);
    assert_eq!(custom_metrics.size_horizontal, 45.0);

    let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let snap = demo_snapshot(1, false, BarBackgroundMode::Opaque);

    // 1. ShellComponent::spec and ComponentPanelDriver view honor custom metrics.
    let component_bar = StatusBar::for_output(&output).with_metrics(custom_metrics);
    assert_eq!(
        component_bar.spec().exclusive_zone,
        Some((BarEdge::Top, 45))
    );
    let comp_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::clone(&snap),
        Some(output.clone()),
        (1440.0, 45.0),
        1.0,
        true,
    );
    let dispatcher = ShellDispatcher::noop();
    let mut comp_driver = kylver_shell_core::ComponentPanelDriver::new(
        Box::new(component_bar),
        comp_ctx,
        dispatcher.clone(),
    )
    .expect("mount StatusBar with custom metrics");
    let comp_meta = comp_driver
        .step_frame(0.0, &dispatcher)
        .expect("step component driver")
        .expect("initial component commit");
    assert!(comp_meta.instance_count > 0);

    assert_rune_metrics(&output, snap, custom_metrics, &dispatcher);
}

fn assert_rune_metrics(
    output: &OutputInfo,
    snap: Arc<ShellSnapshot>,
    custom_metrics: BarMetrics,
    dispatcher: &ShellDispatcher,
) {
    // 2. RunePanelComponent<StatusBarState> honors custom metrics in spec, state, and layout.
    let rune_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        snap,
        Some(output.clone()),
        (1440.0, 45.0),
        1.0,
        true,
    );
    let mut rune_bar = StatusBar::for_output(output)
        .with_metrics(custom_metrics)
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(rune_ctx)
        .expect("create rune bar with custom metrics");

    assert_eq!(rune_bar.spec().exclusive_zone, Some((BarEdge::Top, 45)));
    assert_eq!(
        rune_bar.cpu_runtime().runtime().state.effective_metrics(),
        custom_metrics
    );

    settle_layout(&mut rune_bar, dispatcher);

    let ws_rect = rune_bar
        .cpu_runtime()
        .runtime()
        .state
        .layout_rect("bar-ws-1")
        .expect("ws-1 laid out");
    assert!(
        (ws_rect.height - 45.0).abs() < 0.5,
        "expected workspace pill height 45.0 from custom metrics, got {}",
        ws_rect.height
    );
    assert!(
        (ws_rect.width - 36.0).abs() < 0.5,
        "expected workspace pill width 24.0 * 1.5 = 36.0, got {}",
        ws_rect.width
    );
}

#[test]
fn status_bar_clock_ticks_settle_in_one_frame_without_spring_storms() {
    let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
    let dispatcher = ShellDispatcher::noop();

    // Settle initial mount + `on_layout` delivery.
    let _ = bar.step_frame(0.0, &dispatcher).expect("initial frame");
    if bar.needs_frame() {
        let _ = bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("layout settle");
    }
    assert!(
        !bar.needs_frame(),
        "settled idle status bar must not request continuous frames"
    );

    let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    for (sec, time_seconds) in ["14:50:11", "14:50:18", "14:50:20", "14:50:49"]
        .into_iter()
        .enumerate()
    {
        let mut snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
        snap.clock.time_seconds = time_seconds.to_owned();
        snap.clock.unix_seconds += i64::try_from(sec + 1).unwrap_or(1);
        let ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap),
            Some(output.clone()),
            (1440.0, 30.0),
            1.0,
            true,
        );
        bar.on_context(&ctx);
        let meta = bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("clock tick frame")
            .expect("clock tick must commit one frame");
        assert!(
            !meta.wants_next_frame,
            "clock tick `{time_seconds}` must settle immediately without triggering a multi-frame layout spring"
        );
        assert!(
            !bar.needs_frame(),
            "status bar must return to idle immediately after clock tick `{time_seconds}`"
        );
    }
}

#[test]
fn floating_bar_applies_cutout_before_margin_and_rounds_once() {
    let mut snap = demo_snapshot(1, false, BarBackgroundMode::Opaque);
    let config = &mut Arc::make_mut(&mut snap).config.bar;
    config.position = BarEdge::Right;
    config.floating = true;
    config.floating_margin_x = 11.25;
    config.display_cutouts_enabled = true;
    let mut ctx = SurfaceContext::new("bar", snap, None, (1440.0, 900.0), 1.0, true);
    let bar = StatusBar::new().with_notch(Some(NotchSpec {
        connector: "eDP-1".to_owned(),
        height: 40.25,
        width: 200.0,
        edge: BarEdge::Right,
        notch_floor: None,
    }));
    let zone = Some((BarEdge::Right, 52));
    assert_eq!(bar.desired_exclusive_zone(&ctx, true, true), Some(zone));
    let mut driver = bar.into_rune_component(ctx.clone()).expect("mount bar");
    assert_eq!(driver.desired_exclusive_zone(true), zone);
    assert_eq!(
        driver.desired_exclusive_zone(false),
        Some((BarEdge::Right, 41))
    );
    Arc::make_mut(&mut ctx.snapshot)
        .config
        .bar
        .display_cutouts_enabled = false;
    driver.on_context(&ctx);
    assert_eq!(
        driver.desired_exclusive_zone(true),
        Some((BarEdge::Right, 44))
    );
}

#[test]
fn status_bar_honors_floating_margins_and_scrollbar_hover_width_config() {
    let mut snap = (*demo_snapshot(1, true, BarBackgroundMode::Opaque)).clone();
    snap.theme.tokens.effects.shell_inherit_decorations = false;
    snap.config.bar.floating = true;
    snap.config.bar.floating_margin_x = 24.0;
    snap.config.bar.floating_margin_y = 14.0;
    snap.config.scrollbars.expand_on_hover = true;
    snap.config.scrollbars.hover_width = 16;

    let output = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(snap.clone()),
        Some(output.clone()),
        (1872.0, 30.0),
        1.0,
        true,
    );
    let mut state = StatusBarState::new(ctx);
    assert_eq!(state.look.scrollbar_hover_width, Some(16.0));
    let rect = state.desired_geometry((1920.0, 1080.0), true);
    assert!((rect.x - 24.0).abs() < 0.01);
    assert!((rect.y - 14.0).abs() < 0.01);
    assert!((rect.width - (1920.0 - 48.0)).abs() < 0.01);

    // Disabling expand_on_hover clears scrollbar_hover_width on sync_context.
    snap.config.scrollbars.expand_on_hover = false;
    let next_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(snap),
        Some(output),
        (1872.0, 30.0),
        1.0,
        true,
    );
    let _ = state.sync_context(&next_ctx);
    assert_eq!(state.look.scrollbar_hover_width, None);
}

#[test]
fn status_bar_live_updates_font_families_on_theme_change() {
    let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    let (init_sans, init_mono) = bar.cpu_runtime().runtime().state.resolved_font_families();
    assert!(init_sans.contains(DEFAULT_UI_FONT_FAMILY));
    assert!(init_mono.contains(DEFAULT_MONO_FONT_FAMILY));

    let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let mut next_snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
    next_snap.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
    next_snap.theme.tokens.typography.mono = "JetBrainsMono Nerd Font".to_owned();
    next_snap.theme.revision += 1;
    let next_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(next_snap),
        Some(output),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );

    bar.on_context(&next_ctx);
    let _ = bar
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step bar after live font change");

    let (updated_sans, updated_mono) = bar.cpu_runtime().runtime().state.resolved_font_families();
    assert!(
        updated_sans.contains("IBM Plex Sans"),
        "StatusBar must live-propagate custom sans font: {updated_sans}"
    );
    assert!(
        updated_mono.contains("JetBrainsMono Nerd Font"),
        "StatusBar must live-propagate custom mono font: {updated_mono}"
    );

    assert_component_fonts(&next_ctx);
}

fn assert_component_fonts(next_ctx: &SurfaceContext) {
    // ShellComponent adapter must also report dynamic glass_spec and font_families.
    let comp = StatusBar::new().with_shell_fonts(embedded_shell_fonts());
    let (comp_sans, comp_mono) = comp
        .font_families(next_ctx)
        .expect("ShellComponent StatusBar font_families");
    assert!(comp_sans.contains("IBM Plex Sans"));
    assert!(comp_mono.contains("JetBrainsMono Nerd Font"));
    assert_component_glass(&comp, next_ctx);
}

fn assert_component_glass(comp: &StatusBar, next_ctx: &SurfaceContext) {
    assert_eq!(comp.glass_spec(next_ctx).blur_px, 0);
    assert_eq!(comp.glass_spec(next_ctx).opacity_u8, u8::MAX);
}

#[test]
fn status_bar_skips_clock_only_redraw_when_clock_extension_owns_slot() {
    let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let base = demo_snapshot(1, false, BarBackgroundMode::Opaque);
    let init_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::clone(&base),
        Some(output.clone()),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    let hook: ZoneIndicatorsHook = Arc::new(|_, _, _, _, _, _| ZoneIndicatorsBatch::default());
    let mut state = StatusBarState::new(init_ctx.clone()).with_zone_indicators(Some(hook));

    let mut next_snap = (*base).clone();
    next_snap.clock.time_seconds = "14:50:11".to_owned();
    next_snap.slices.bump(ServiceSlice::Clock);
    next_snap.revision += 1;
    let clock_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(next_snap.clone()),
        Some(output.clone()),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    assert!(
        !state.sync_context(&clock_ctx),
        "clock-only slice update must not mark dirty when kylver.clock owns the clock"
    );

    // Explicit RequestRedraw pushes the same slices and must still trigger a redraw.
    assert!(state.sync_context(&clock_ctx));

    // A non-clock slice change must always mark dirty.
    next_snap.slices.bump(ServiceSlice::Compositor);
    next_snap.revision += 1;
    let comp_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(next_snap.clone()),
        Some(output.clone()),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    assert!(state.sync_context(&comp_ctx));

    // Built-in horizontal clock without zone_indicators still redraws on second ticks,
    // even when bar.layout mentions kylver.clock.
    let mut builtin_state = StatusBarState::new(init_ctx);
    assert!(builtin_state.sync_context(&clock_ctx));

    let mut layout_snap = (*base).clone();
    layout_snap.config.bar.layout = Some(kylver_services::BarLayoutConfig {
        right: vec!["kylver.clock".to_owned()],
        ..kylver_services::BarLayoutConfig::default()
    });
    let layout_init = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(layout_snap.clone()),
        Some(output.clone()),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    let mut layout_builtin_state = StatusBarState::new(layout_init);
    layout_snap.clock.time_seconds = "14:50:11".to_owned();
    layout_snap.slices.bump(ServiceSlice::Clock);
    layout_snap.revision += 1;
    let layout_next = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(layout_snap),
        Some(output.clone()),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    assert!(layout_builtin_state.sync_context(&layout_next));

    // Built-in bar with show_clock = false skips clock-only ticks.
    let mut hidden_snap = (*base).clone();
    hidden_snap.config.bar.show_clock = false;
    let hidden_init = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(hidden_snap.clone()),
        Some(output.clone()),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    let mut hidden_state = StatusBarState::new(hidden_init);
    hidden_snap.clock.time_seconds = "14:50:12".to_owned();
    hidden_snap.slices.bump(ServiceSlice::Clock);
    let hidden_next = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::new(hidden_snap),
        Some(output),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    assert!(!hidden_state.sync_context(&hidden_next));
}
