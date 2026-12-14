//! Full-stack end-to-end integration tests for Component 07 UI & shell orchestration:
//! 1. Real floating tooltips (`StatusBar` + `LuauBarExtensions` + `BarAnchorRegistry` +
//!    `TooltipManager` + `TooltipSurface`): real `El::on_layout` anchor capture (never dummy
//!    `[0, 0, 1, 1]`), 400ms initial delay (hidden at 399ms, revealed at 400ms with 6px offset
//!    and non-zero Rune render output), 0ms warm-handoff switching across workspace pills and
//!    Luau bar extension icons, stationary stability (+500ms), and dismissal via `PointerLeave`,
//!    `PointerButton`, and 100ms stale-hover watchdog expiry.
//! 2. Session confirmation flow (`StartMenu` + real bundled `extensions/kylver.menu-dialog` +
//!    `LuauModalSurface` + `RealHostBridge`): `PowerActionKind::Logout` opens `kylver.menu-dialog`
//!    in `confirm` mode, `Escape` cancels without emitting `QuitSession`, and `Enter` confirms
//!    and emits `QuitSession`.
//! 3. Multi-domain OSD startup suppression & reactive pills (`ServiceHub::offline()` +
//!    `RealHostBridge` + real bundled `extensions/kylver.osd` + `LuauHudSurface`): stays hidden
//!    through all initial async hydrations across PipeWire, Monitor, Compositor, and Power, then
//!    renders and auto-dismisses (via virtual timers) for mic mute, display brightness, keyboard
//!    brightness, Caps Lock, XKB layout, power profile, and Night Light changes.

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use kylver_luau::{ExtensionManager, HostBridge, OverlayCtx};
use kylver_protocol::ipc::{
    CompositorSnapshot, InputSnapshot, KeyboardLayoutSnapshot, KeyboardLockState, XkbLayoutEntry,
};
use kylver_services::{
    AudioDevice, MprisPlayer, PipeWireSnapshot, PlaybackStatus, PowerActionKind,
    PowerProfileSnapshot, PowerSnapshot, ServiceHub, SessionPowerAction,
};
use kylver_shell_core::{
    ActiveModalState, BarAnchorRegistry, BarEdge, ComponentPanelDriver, LUAU_HUD_SURFACE_ID,
    LUAU_MODAL_SURFACE_ID, LogicalRect, OutputInfo, PanelDriver, PopupCoordinator, RealHostBridge,
    ShellAction, ShellDispatcher, SurfaceContext, TOOLTIP_INITIAL_DELAY, TOOLTIP_OFFSET_PX,
    TOOLTIP_SURFACE_ID, TOOLTIP_WATCHDOG_INTERVAL, TooltipCommand, TooltipManager, TooltipRequest,
    compute_request_tooltip_rect, dispatch_hardware_command, estimate_tooltip_size,
    wire_service_events_to_extensions,
};
use kylver_shell_ui::bar::status_bar::embedded_shell_fonts;
use kylver_shell_ui::{
    BAR_HEIGHT, LuauBarExtensions, LuauHudSurface, LuauModalSurface, StartMenu, StatusBar,
    TooltipSurface, bar_panel_id,
};
use rune::{Key, KeyEvent};
use serde_json::json;
use tempfile::TempDir;

fn bundled_extensions_dir() -> std::path::PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    assert!(
        path.is_dir(),
        "expected bundled extensions directory at {}",
        path.display()
    );
    path
}

fn is_non_dummy_rect(rect: LogicalRect) -> bool {
    rect.width > 10.0 && rect.height > 10.0 && rect.width.is_finite() && rect.height.is_finite()
}

fn poll_until<T>(timeout: Duration, label: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(val) = check() {
            return val;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {}ms waiting for: {label}",
            timeout.as_millis()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn sample_hud_ctx() -> OverlayCtx {
    OverlayCtx {
        monitor_name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

// ============================================================================
// 1. Full-Stack Floating Tooltip E2E (StatusBar + LuauBarExtensions + TooltipSurface)
// ============================================================================

#[test]
fn tooltip_full_stack_status_bar_luau_widget_and_tooltip_surface_e2e() {
    let tmp = TempDir::new().expect("create isolated TempDir");

    // Author two real Luau bar extensions with tooltip-enabled `ui.bar_icon_button` widgets.
    for (id, key, glyph, tooltip, priority) in [
        ("test.audio_btn", "audio_btn", "󰕾", "Volume 65%", 10),
        (
            "test.power_btn",
            "power_btn",
            "󰁹",
            "Power & Battery (92%)",
            20,
        ),
    ] {
        let dir = tmp.path().join(id);
        std::fs::create_dir_all(&dir).expect("mkdir ext");
        std::fs::write(
            dir.join("manifest.toml"),
            format!(
                r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["bar"]

[defaults]
section = "right"
priority = {priority}
"#
            ),
        )
        .expect("write manifest");
        std::fs::write(
            dir.join("init.luau"),
            format!(
                r#"
local ext = {{}}
function ext.render_bar(_state, _ctx)
    return ui.bar_icon_button({{
        key = "{key}",
        glyph = "{glyph}",
        slot = "icon",
        tooltip = "{tooltip}",
    }})
end
return ext
"#
            ),
        )
        .expect("write script");
    }

    let hub = ServiceHub::offline();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bar_anchors = Arc::new(BarAnchorRegistry::new());
    let tooltips = Arc::new(TooltipManager::new());

    let (action_tx, action_rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(action_tx);

    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher.clone(), Arc::clone(&popups))
            .with_bar_anchors(Arc::clone(&bar_anchors))
            .with_offline_io_sandbox(true),
    );
    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(tmp.path().to_path_buf()),
        None,
    )));
    bridge.attach_extensions(&ext_mgr);
    {
        let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "unexpected Luau load errors: {errs:?}");
    }

    let composer = LuauBarExtensions::new(ext_mgr, Arc::clone(&bar_anchors), dispatcher.clone());
    let output = OutputInfo::new(7, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let mut snap = hub.snapshot();
    snap.config.bar.position = BarEdge::Top;
    snap.config.bar.floating = false;
    let snap = Arc::new(snap);

    let bar_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        Arc::clone(&snap),
        Some(output.clone()),
        (1920.0, BAR_HEIGHT),
        1.0,
        true,
    );
    let mut bar = StatusBar::for_output(&output)
        .with_bar_anchors(Arc::clone(&bar_anchors))
        .with_zone_indicators(composer.zone_indicators_hook())
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(bar_ctx)
        .expect("create StatusBar driver");

    let tt_ctx = SurfaceContext::new(
        TOOLTIP_SURFACE_ID,
        Arc::clone(&snap),
        Some(output.clone()),
        (1.0, 1.0),
        1.0,
        false,
    );
    let mut tooltip_driver = ComponentPanelDriver::new(
        Box::new(TooltipSurface::new(Arc::clone(&tooltips))),
        tt_ctx,
        dispatcher.clone(),
    )
    .expect("create TooltipSurface driver");

    // Step two frames so Rune lays out both built-in StatusBar pills and Luau bar extension icons
    // and fires all `El::on_layout` callbacks into `BarAnchorRegistry`.
    let _ = bar.step_frame(0.0, &dispatcher).expect("bar frame 1");
    bar.cpu_runtime_mut().mark_dirty();
    let _ = bar
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("bar frame 2");
    while action_rx.try_recv().is_ok() {}

    // Verify real non-dummy anchors for both built-in workspace pills and Luau bar extension icons.
    let ws1_anchor = bar_anchors
        .get(Some("DP-1"), Some(7), "bar-ws-1")
        .expect("bar-ws-1 anchor recorded");
    let ws2_anchor = bar_anchors
        .get(Some("DP-1"), Some(7), "bar-ws-2")
        .expect("bar-ws-2 anchor recorded");
    let luau_audio_anchor = bar_anchors
        .get(Some("DP-1"), Some(7), "test.audio_btn")
        .expect("test.audio_btn anchor recorded");
    let luau_power_anchor = bar_anchors
        .get(Some("DP-1"), Some(7), "test.power_btn")
        .expect("test.power_btn anchor recorded");

    for (label, rect) in [
        ("bar-ws-1", ws1_anchor.rect),
        ("bar-ws-2", ws2_anchor.rect),
        ("test.audio_btn", luau_audio_anchor.rect),
        ("test.power_btn", luau_power_anchor.rect),
    ] {
        assert!(
            is_non_dummy_rect(rect),
            "anchor `{label}` must be a real laid-out LogicalRect, not [0,0,1,1]: {rect:?}"
        );
    }
    assert!(ws1_anchor.rect.x < ws2_anchor.rect.x);
    assert!(ws2_anchor.rect.x < luau_audio_anchor.rect.x);
    assert!(luau_audio_anchor.rect.x < luau_power_anchor.rect.x);

    // Helper: step TooltipSurface when shown and assert non-zero Rune instance & glyph output.
    let render_active_tooltip = |driver: &mut ComponentPanelDriver, expected_rect: LogicalRect| {
        driver.set_viewport((expected_rect.width, expected_rect.height), 1.0);
        driver.set_visible(true);
        let active_ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::clone(&snap),
            Some(output.clone()),
            (expected_rect.width, expected_rect.height),
            1.0,
            true,
        );
        driver.on_context(&active_ctx);
        let meta = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step active tooltip surface")
            .expect("active tooltip must commit Rune frame");
        assert!(
            meta.instance_count > 0,
            "active bar-tooltip must emit non-zero Rune instances"
        );
        assert!(
            meta.atlas_dirty_y_end > meta.atlas_dirty_y_start,
            "active bar-tooltip must rasterize label glyphs into the R8 atlas"
        );
    };

    struct HoverBarResult {
        hides: Vec<Option<String>>,
        shown: Option<(String, String, LogicalRect)>,
    }

    // Helper: drain ShowTooltip emitted by hovering a bar coordinate.
    let hover_bar_at =
        |bar: &mut kylver_shell_core::RunePanelComponent<kylver_shell_ui::StatusBarState>,
         x: f32,
         y: f32|
         -> HoverBarResult {
            bar.on_pointer_move(x, y);
            let _ = bar
                .step_frame(1.0 / 60.0, &dispatcher)
                .expect("hover frame");
            let mut hides = Vec::new();
            let mut shown = None;
            while let Ok(action) = action_rx.try_recv() {
                match action {
                    ShellAction::HideTooltip { owner } => hides.push(owner),
                    ShellAction::ShowTooltip {
                        owner,
                        text,
                        anchor_rect,
                        monitor_name,
                        monitor_global_id,
                        is_panel,
                    } => {
                        assert_eq!(monitor_name.as_deref(), Some("DP-1"));
                        assert_eq!(monitor_global_id, Some(7));
                        assert!(!is_panel);
                        let rect = anchor_rect.expect("ShowTooltip must carry real anchor_rect");
                        assert!(
                            is_non_dummy_rect(rect),
                            "ShowTooltip anchor_rect must not be dummy [0,0,1,1]: {rect:?}"
                        );
                        shown = Some((owner, text, rect));
                    }
                    _ => {}
                }
            }
            HoverBarResult { hides, shown }
        };

    // 1. Hover over built-in `bar-ws-1` workspace pill -> hidden at 399ms, revealed at 400ms!
    let ws1_local = bar
        .cpu_runtime()
        .runtime()
        .state
        .layout_rect("bar-ws-1")
        .expect("bar-ws-1 local rect");
    let ws1_hover = hover_bar_at(
        &mut bar,
        ws1_local.x + ws1_local.width * 0.5,
        ws1_local.y + ws1_local.height * 0.5,
    );
    let (ws1_owner, ws1_text, ws1_rect) =
        ws1_hover.shown.expect("ShowTooltip emitted for bar-ws-1");
    assert_eq!(ws1_owner, "bar-ws-1");
    assert!(
        ws1_text.contains("Workspace 1"),
        "unexpected workspace tooltip text: `{ws1_text}`"
    );

    let t0 = Instant::now();
    let ws1_req = TooltipRequest {
        owner_id: ws1_owner,
        text: ws1_text.clone(),
        anchor_rect: ws1_rect,
        bar_edge: BarEdge::Top,
        is_panel: false,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(7),
    };
    let enter_cmd = tooltips.hover_enter(ws1_req.clone(), t0);
    assert!(
        matches!(enter_cmd, TooltipCommand::ScheduleTick(at) if at == t0 + TOOLTIP_INITIAL_DELAY),
        "cold hover must schedule 400ms delay, got {enter_cmd:?}"
    );

    // At 399ms: still hidden (0 Rune instances).
    let cmd_399 = tooltips.tick(t0 + Duration::from_millis(399));
    assert_eq!(cmd_399, TooltipCommand::Noop);
    assert!(!tooltips.is_visible());
    let idle_meta = tooltip_driver
        .step_frame(0.0, &dispatcher)
        .expect("idle tooltip step")
        .expect("initial idle frame");
    assert_eq!(idle_meta.instance_count, 0);

    // At 400ms: reveals `bar-tooltip` offset 6px below `bar-ws-1` with non-zero Rune render output!
    let t_show = t0 + TOOLTIP_INITIAL_DELAY;
    let cmd_400 = tooltips.tick(t_show);
    assert!(matches!(cmd_400, TooltipCommand::Show(_)));
    assert!(tooltips.is_visible());
    let ws1_tt_rect = tooltips
        .active_rect()
        .expect("active tooltip rect at 400ms");
    let expected_ws1_tt = compute_request_tooltip_rect(
        &ws1_req,
        estimate_tooltip_size(&ws1_text),
        TOOLTIP_OFFSET_PX,
    );
    assert_eq!(ws1_tt_rect, expected_ws1_tt);
    assert!(
        (ws1_tt_rect.y - (ws1_rect.y + ws1_rect.height + TOOLTIP_OFFSET_PX).round()).abs() < 0.01,
        "top-bar tooltip must sit 6px below anchor rect: tt={ws1_tt_rect:?}, anchor={ws1_rect:?}"
    );
    render_active_tooltip(&mut tooltip_driver, ws1_tt_rect);

    // 2. Stationary hover stability (+500ms with zero pointer movement): must stay visible!
    for step in 1..=5 {
        let t_tick = t_show + TOOLTIP_WATCHDOG_INTERVAL * step;
        tooltips.hover_heartbeat("bar-ws-1", t_tick);
        let cmd = tooltips.watchdog_tick(t_tick, true);
        assert_eq!(cmd, TooltipCommand::Noop);
        assert!(
            tooltips.is_visible(),
            "tooltip must stay visible while stationary at +{}ms",
            step * 100
        );
    }

    // 3. Glide to neighboring widget `bar-ws-2` AND then to Luau bar extension icon `test.audio_btn`
    //    within the 400ms warm window -> 0ms instant handoff with real non-dummy anchor rects!
    let t_ws2 = t_show + Duration::from_millis(550);
    let ws2_local = bar
        .cpu_runtime()
        .runtime()
        .state
        .layout_rect("bar-ws-2")
        .expect("bar-ws-2 local rect");
    let ws2_hover = hover_bar_at(
        &mut bar,
        ws2_local.x + ws2_local.width * 0.5,
        ws2_local.y + ws2_local.height * 0.5,
    );
    for id in ws2_hover.hides.into_iter().flatten() {
        let _ = tooltips.hover_leave(&id, t_ws2);
    }
    let (ws2_owner, ws2_text, ws2_rect) =
        ws2_hover.shown.expect("ShowTooltip emitted for bar-ws-2");
    assert_eq!(ws2_owner, "bar-ws-2");
    let ws2_cmd = tooltips.hover_enter(
        TooltipRequest {
            owner_id: ws2_owner,
            text: ws2_text,
            anchor_rect: ws2_rect,
            bar_edge: BarEdge::Top,
            is_panel: false,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(7),
        },
        t_ws2 + Duration::from_millis(50),
    );
    assert!(
        matches!(ws2_cmd, TooltipCommand::Show(_)),
        "neighboring StatusBar pill within warm window must reveal in 0ms, got {ws2_cmd:?}"
    );
    assert!(tooltips.is_visible());

    // Now move pointer onto the Luau bar extension icon (`test.audio_btn`) within the 400ms warm window!
    let t_luau = t_ws2 + Duration::from_millis(120);
    // Note: bar is at top edge (origin y=0), so output-local coordinates map directly to bar-local
    // coordinates (accounting for 0 top bleed on docked top bar).
    let luau_hover = hover_bar_at(
        &mut bar,
        luau_audio_anchor.rect.x + luau_audio_anchor.rect.width * 0.5,
        luau_audio_anchor.rect.y + luau_audio_anchor.rect.height * 0.5,
    );
    for id in luau_hover.hides.into_iter().flatten() {
        let _ = tooltips.hover_leave(&id, t_luau);
    }
    let (luau_owner, luau_text, luau_rect) = luau_hover
        .shown
        .expect("ShowTooltip emitted when hovering Luau bar extension icon");
    assert_eq!(luau_text, "Volume 65%");
    assert!(
        is_non_dummy_rect(luau_rect),
        "Luau bar extension tooltip anchor must be real non-dummy rect: {luau_rect:?}"
    );
    let luau_req = TooltipRequest {
        owner_id: luau_owner.clone(),
        text: luau_text.clone(),
        anchor_rect: luau_rect,
        bar_edge: BarEdge::Top,
        is_panel: false,
        monitor_size: (1920.0, 1080.0),
        monitor_global_id: Some(7),
    };
    let luau_cmd = tooltips.hover_enter(luau_req.clone(), t_luau + Duration::from_millis(40));
    assert!(
        matches!(luau_cmd, TooltipCommand::Show(_)),
        "Luau bar extension icon within 400ms warm window must reveal in 0ms, got {luau_cmd:?}"
    );
    let luau_tt_rect = tooltips.active_rect().expect("active Luau tooltip rect");
    assert!(
        (luau_tt_rect.y - (luau_rect.y + luau_rect.height + TOOLTIP_OFFSET_PX).round()).abs()
            < 0.01,
        "Luau widget tooltip must sit 6px below widget rect: tt={luau_tt_rect:?}, anchor={luau_rect:?}"
    );
    render_active_tooltip(&mut tooltip_driver, luau_tt_rect);

    // 4. Dismissal via PointerLeave -> hides immediately while preserving warm cooldown.
    let t_leave = t_luau + Duration::from_millis(80);
    bar.on_pointer_leave();
    let _ = bar
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("leave frame");
    let mut saw_hide_from_bar = false;
    while let Ok(action) = action_rx.try_recv() {
        if let ShellAction::HideTooltip { owner } = action {
            saw_hide_from_bar = true;
            let cmd = match owner {
                Some(id) => tooltips.hover_leave(&id, t_leave),
                None => tooltips.dismiss(t_leave, true),
            };
            assert_eq!(cmd, TooltipCommand::Hide);
        }
    }
    assert!(
        saw_hide_from_bar,
        "bar PointerLeave must emit HideTooltip for hovered Luau widget"
    );
    assert!(!tooltips.is_visible());

    // 5. Re-hover within warm window (0ms reveal) -> PointerButton dismisses immediately and
    //    clears warm handoff!
    let t_reenter = t_leave + Duration::from_millis(100);
    assert!(matches!(
        tooltips.hover_enter(luau_req.clone(), t_reenter),
        TooltipCommand::Show(_)
    ));
    assert!(tooltips.is_visible());

    let t_click = t_reenter + Duration::from_millis(20);
    assert_eq!(tooltips.dismiss(t_click, false), TooltipCommand::Hide);
    assert!(!tooltips.is_visible());

    // Because PointerButton cleared warm handoff, hovering again requires the full 400ms delay.
    let t_after_click = t_click + Duration::from_millis(30);
    assert!(matches!(
        tooltips.hover_enter(luau_req, t_after_click),
        TooltipCommand::ScheduleTick(at) if at == t_after_click + TOOLTIP_INITIAL_DELAY
    ));
    assert!(!tooltips.is_visible());

    // 6. Reveal at +400ms, then verify 100ms stale hover watchdog hides bar-tooltip when
    //    `hover_alive == false`.
    let t_reopen = t_after_click + TOOLTIP_INITIAL_DELAY;
    assert!(matches!(tooltips.tick(t_reopen), TooltipCommand::Show(_)));
    assert!(tooltips.is_visible());
    assert_eq!(
        tooltips.watchdog_tick(t_reopen + TOOLTIP_WATCHDOG_INTERVAL, false),
        TooltipCommand::Hide
    );
    assert!(
        !tooltips.is_visible(),
        "100ms stale hover watchdog must hide tooltip when hover_alive is false"
    );
}

// ============================================================================
// 2. Session Confirmation E2E (StartMenu -> kylver.menu-dialog confirm -> Escape / Enter)
// ============================================================================

#[test]
fn session_confirmation_start_menu_to_kylver_menu_dialog_escape_and_enter_e2e() {
    let hub = ServiceHub::offline();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bar_anchors = Arc::new(BarAnchorRegistry::new());
    let active_modal = ActiveModalState::new();

    let (action_tx, action_rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(action_tx);

    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher.clone(), Arc::clone(&popups))
            .with_active_modal(active_modal.clone())
            .with_bar_anchors(bar_anchors)
            .with_offline_io_sandbox(true),
    );
    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    )));
    bridge.attach_extensions(&ext_mgr);
    {
        let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "bundled extensions load errors: {errs:?}");
        bridge.refresh_modal_cache_from(&mgr);
    }

    let snap = Arc::new(hub.snapshot());
    let mut start_menu = StartMenu::from_snapshot(&snap)
        .into_rune_panel()
        .expect("create StartMenu driver");
    let modal_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::clone(&snap),
        None,
        (1920.0, 1080.0),
        1.0,
        false,
    );
    let mut modal_driver = ComponentPanelDriver::new(
        Box::new(LuauModalSurface::new(
            Arc::clone(&ext_mgr),
            active_modal.clone(),
            dispatcher.clone(),
        )),
        modal_ctx,
        dispatcher.clone(),
    )
    .expect("create LuauModalSurface driver");

    // Helper: route queued ShellActions the same way `HostRuntime::handle_action` does,
    // returning whether `QuitSession` was dispatched to the compositor transport plus all actions.
    let pump_session_actions =
        |modal_driver: &mut ComponentPanelDriver| -> (bool, Vec<ShellAction>) {
            let mut quit_session_sent = false;
            let mut seen = Vec::new();
            while let Ok(action) = action_rx.try_recv() {
                seen.push(action.clone());
                match action {
                    ShellAction::RequestSessionAction {
                        action: SessionPowerAction::Logout,
                        skip_confirm: false,
                    } => {
                        let args_json = json!({
                            "mode": "confirm",
                            "session_action": "logout",
                            "countdown_secs": 0,
                        })
                        .to_string();
                        let res = modal_driver
                            .on_command(
                                "open",
                                &["kylver.menu-dialog".to_owned(), args_json],
                                &dispatcher,
                            )
                            .expect("open kylver.menu-dialog in confirm mode");
                        assert_eq!(res["modal_id"], json!("kylver.menu-dialog"));
                        assert_eq!(res["visible"], json!(true));
                        modal_driver.set_visible(true);
                    }
                    ShellAction::RequestSessionAction {
                        action: SessionPowerAction::Logout,
                        skip_confirm: true,
                    }
                    | ShellAction::ExecuteSessionAction(SessionPowerAction::Logout)
                    | ShellAction::QuitSession => {
                        quit_session_sent = true;
                    }
                    ShellAction::HidePanel(ref id) if id == LUAU_MODAL_SURFACE_ID => {
                        modal_driver.set_visible(false);
                    }
                    _ => {}
                }
            }
            (quit_session_sent, seen)
        };

    // 1. Trigger StartMenu Logout -> opens `kylver.menu-dialog` in `confirm` mode.
    start_menu.set_visible(true);
    start_menu
        .cpu_runtime_mut()
        .runtime_mut()
        .state
        .trigger_power_action(PowerActionKind::Logout, None);
    let _ = start_menu
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step StartMenu after Logout trigger");

    let (quit_on_open, open_actions) = pump_session_actions(&mut modal_driver);
    assert!(
        !quit_on_open,
        "triggering Logout must open confirmation modal instead of quitting immediately: {open_actions:?}"
    );
    assert!(
        active_modal.is_active("kylver.menu-dialog"),
        "kylver.menu-dialog must be active in confirm mode"
    );
    assert!(modal_driver.is_visible());

    let confirm_meta = modal_driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step confirm modal")
        .expect("confirm modal must commit Rune frame");
    assert!(
        confirm_meta.instance_count > 0,
        "confirm modal must render non-zero Rune instances"
    );

    // 2. Press Escape -> closes modal and does NOT emit `quit_session`!
    modal_driver.on_keyboard_enter();
    assert!(modal_driver.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher));
    let _ = modal_driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step modal after Escape");
    let (quit_on_escape, escape_actions) = pump_session_actions(&mut modal_driver);
    assert!(
        !quit_on_escape,
        "Escape in confirmation modal must NOT emit quit_session: {escape_actions:?}"
    );
    assert!(
        !active_modal.is_open(),
        "Escape must close kylver.menu-dialog"
    );
    assert!(!modal_driver.is_visible());

    // 3. Re-trigger StartMenu Logout -> press Enter -> confirms and emits `quit_session`!
    start_menu.set_visible(true);
    start_menu
        .cpu_runtime_mut()
        .runtime_mut()
        .state
        .trigger_power_action(PowerActionKind::Logout, None);
    let _ = start_menu
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step StartMenu after second Logout trigger");

    let (quit_on_reopen, reopen_actions) = pump_session_actions(&mut modal_driver);
    assert!(
        !quit_on_reopen,
        "re-opening Logout confirm modal must not quit immediately: {reopen_actions:?}"
    );
    assert!(active_modal.is_active("kylver.menu-dialog"));
    let _ = modal_driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step re-opened confirm modal");

    modal_driver.on_keyboard_enter();
    assert!(modal_driver.on_key(KeyEvent::from(Key::Enter), true, false, &dispatcher));
    let _ = modal_driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step modal after Enter");
    let (quit_on_enter, enter_actions) = pump_session_actions(&mut modal_driver);
    assert!(
        quit_on_enter,
        "Enter in confirmation modal must dispatch quit_session to transport: {enter_actions:?}"
    );
    assert!(
        !active_modal.is_open(),
        "confirming action must settle and close kylver.menu-dialog"
    );
}

// ============================================================================
// 3. Multi-Domain OSD Startup Suppression & Reactive Pills E2E
// ============================================================================

#[test]
fn multi_domain_osd_startup_suppression_and_reactive_pills_e2e() {
    let tmp = TempDir::new().expect("create isolated TempDir");

    // Set up isolated mock sysfs roots for both display backlight and keyboard LED backlight.
    let backlight_root = tmp.path().join("backlight");
    let intel_bl = backlight_root.join("intel_backlight");
    std::fs::create_dir_all(&intel_bl).expect("mkdir intel_backlight");
    std::fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");
    std::fs::write(intel_bl.join("brightness"), "500\n").expect("write brightness");

    let leds_root = tmp.path().join("leds");
    let kbd_led = leds_root.join("tpacpi::kbd_backlight");
    std::fs::create_dir_all(&kbd_led).expect("mkdir kbd_backlight");
    std::fs::write(kbd_led.join("max_brightness"), "2\n").expect("write kbd max_brightness");
    std::fs::write(kbd_led.join("brightness"), "1\n").expect("write kbd brightness");

    let hub = ServiceHub::offline();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let (action_tx, _action_rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(action_tx);

    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher.clone(), popups)
            .with_offline_io_sandbox(true)
            .with_virtual_timers(true),
    );
    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    )));
    bridge.attach_extensions(&ext_mgr);
    {
        let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "bundled extensions load errors: {errs:?}");
    }

    let _event_guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), dispatcher.clone());

    let hud_ctx_surface = SurfaceContext::new(
        LUAU_HUD_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1920.0, 1080.0),
        1.0,
        true,
    );
    let mut hud_driver = ComponentPanelDriver::new(
        Box::new(LuauHudSurface::new(
            Arc::clone(&ext_mgr),
            dispatcher.clone(),
        )),
        hud_ctx_surface,
        dispatcher.clone(),
    )
    .expect("create LuauHudSurface driver");

    let render_osd_json = || -> Option<String> {
        let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
        let node = mgr.render_hud("kylver.osd", &sample_hud_ctx())?;
        Some(serde_json::to_string(&node).expect("serialize ViewNode"))
    };

    // --- Phase A: Async initial hydration across PipeWire, Monitor, Compositor, and Power ---
    // PipeWire initial hydration (default sink 60% unmuted + default source 80% unmuted).
    let mut pw_snap = PipeWireSnapshot {
        available: true,
        default_sink_id: Some(10),
        default_source_id: Some(20),
        sinks: vec![AudioDevice {
            id: 10,
            name: "alsa_output.test".to_owned(),
            description: "Built-in Speaker".to_owned(),
            volume: 0.60,
            volume_pct: 60,
            muted: false,
            is_default: true,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }],
        sources: vec![AudioDevice {
            id: 20,
            name: "alsa_input.test".to_owned(),
            description: "Built-in Mic".to_owned(),
            volume: 0.80,
            volume_pct: 80,
            muted: false,
            is_default: true,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }],
        ..PipeWireSnapshot::default()
    };
    hub.pipewire().set_snapshot(pw_snap.clone());
    hub.sync_service_snapshots();

    // Monitor initial hydration (display 50%, kbd 50%, Night Light off @ 6500K).
    hub.set_monitor_sysfs_roots(Some(backlight_root), Some(leds_root));
    let _ = hub.set_night_light(false, 6500);

    // Compositor initial hydration (connected, US XKB layout, Caps/Num Lock off).
    let mut comp_snap = CompositorSnapshot {
        shell_connected: true,
        keyboard_locks: KeyboardLockState {
            caps_lock: false,
            num_lock: false,
        },
        input: InputSnapshot {
            keyboard: KeyboardLayoutSnapshot {
                active_index: 0,
                active_name: "English (US)".to_owned(),
                active_short_code: "US".to_owned(),
                layouts: vec![
                    XkbLayoutEntry {
                        index: 0,
                        code: "us".to_owned(),
                        variant: String::new(),
                        name: "English (US)".to_owned(),
                        short_code: "US".to_owned(),
                    },
                    XkbLayoutEntry {
                        index: 1,
                        code: "de".to_owned(),
                        variant: String::new(),
                        name: "German".to_owned(),
                        short_code: "DE".to_owned(),
                    },
                ],
                ..KeyboardLayoutSnapshot::default()
            },
            ..InputSnapshot::default()
        },
        ..CompositorSnapshot::default()
    };
    hub.update_compositor_snapshot(comp_snap.clone());

    // Power initial hydration (`balanced` profile).
    let mut power_snap = PowerSnapshot {
        available: true,
        power_profiles: PowerProfileSnapshot {
            available: true,
            active_profile: "balanced".to_owned(),
            profiles: vec![
                "power-saver".to_owned(),
                "balanced".to_owned(),
                "performance".to_owned(),
            ],
        },
        ..PowerSnapshot::default()
    };
    hub.power().set_snapshot(power_snap.clone());
    hub.sync_service_snapshots();

    // Allow the async event worker to drain all 4 initial hydration snapshots, then assert
    // `kylver.osd` remained strictly hidden throughout!
    std::thread::sleep(Duration::from_millis(120));
    assert!(
        render_osd_json().is_none(),
        "kylver.osd must stay hidden (render_hud == None) through all initial service hydrations"
    );
    let idle_hud = hud_driver
        .step_frame(0.0, &dispatcher)
        .expect("step idle LuauHudSurface")
        .expect("initial HUD frame");
    assert_eq!(
        idle_hud.instance_count, 0,
        "hidden kylver.osd must emit 0 Rune instances during startup hydration"
    );

    // Helper: wait for expected OSD pill text, verify non-zero Rune render, then auto-dismiss via
    // virtual timer advancement.
    let mut virtual_now_ms: u64 = 0;
    let mut expect_osd_and_auto_dismiss = |domain_label: &str, expected_substrings: &[&str]| {
        let rendered = poll_until(Duration::from_secs(3), domain_label, || {
            let json = render_osd_json()?;
            expected_substrings
                .iter()
                .all(|needle| json.contains(needle))
                .then_some(json)
        });
        assert!(
            !rendered.is_empty(),
            "expected non-empty ViewNode JSON for {domain_label}"
        );

        let ctx = SurfaceContext::new(
            LUAU_HUD_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1920.0, 1080.0),
            1.0,
            true,
        );
        hud_driver.on_context(&ctx);
        let meta = hud_driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step active LuauHudSurface")
            .expect("active OSD must commit Rune frame");
        assert!(
            meta.instance_count > 0,
            "active OSD for {domain_label} must emit non-zero Rune instances"
        );

        // Advance monotonic virtual clock past default 1500ms dismiss timeout -> auto-dismisses!
        virtual_now_ms += 1_600;
        let fired = bridge.advance_virtual_timers(virtual_now_ms);
        assert!(
            fired >= 1,
            "expected OSD dismiss virtual timer to fire for {domain_label}"
        );
        assert!(
            render_osd_json().is_none(),
            "OSD for {domain_label} must auto-dismiss after virtual timer expires"
        );
    };

    // --- Phase B: Trigger all 7 reactive domains and verify OSD pill + auto-dismiss ---

    // 1. Mic mute change.
    pw_snap.sources[0].muted = true;
    hub.pipewire().set_snapshot(pw_snap);
    hub.sync_service_snapshots();
    expect_osd_and_auto_dismiss("mic mute", &["Mic Muted"]);

    // 2. Display brightness change (50% -> 60%).
    let _ = hub
        .adjust_display_brightness(10)
        .expect("adjust display brightness");
    expect_osd_and_auto_dismiss("display brightness", &["Brightness", "60%"]);

    // 3. Keyboard brightness change (50% -> 100%).
    let _ = hub
        .adjust_kbd_brightness(50)
        .expect("adjust keyboard brightness");
    expect_osd_and_auto_dismiss("keyboard brightness", &["Keyboard", "100%"]);

    // 4. Caps Lock toggle (`keyboard_locks.caps_lock: false -> true`).
    comp_snap.keyboard_locks.caps_lock = true;
    hub.update_compositor_snapshot(comp_snap.clone());
    expect_osd_and_auto_dismiss("caps lock", &["Caps Lock On"]);

    // 5. XKB keyboard layout switch (`US` -> `DE` / `German`).
    comp_snap.input.keyboard.active_index = 1;
    comp_snap.input.keyboard.active_name = "German".to_owned();
    comp_snap.input.keyboard.active_short_code = "DE".to_owned();
    hub.update_compositor_snapshot(comp_snap);
    expect_osd_and_auto_dismiss("xkb layout", &["DE", "German"]);

    // 6. Power profile change (`balanced` -> `performance`).
    power_snap.power_profiles.active_profile = "performance".to_owned();
    hub.power().set_snapshot(power_snap);
    hub.sync_service_snapshots();
    expect_osd_and_auto_dismiss("power profile", &["Performance"]);

    // 7. Night Light change (`false` -> `true` @ `4200K`).
    let _ = hub.set_night_light(true, 4200);
    expect_osd_and_auto_dismiss("night light", &["Night Light", "4200K"]);
}

// ============================================================================
// 4. Hardware Command Dispatch -> ServiceHub + kylver.osd + kylver.menu-dialog
// ============================================================================

#[test]
fn hardware_command_dispatch_drives_service_hub_osd_and_menu_dialog_modes_e2e() {
    let tmp = TempDir::new().expect("create isolated TempDir");

    let backlight_root = tmp.path().join("backlight");
    let intel_bl = backlight_root.join("intel_backlight");
    std::fs::create_dir_all(&intel_bl).expect("mkdir intel_backlight");
    std::fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");
    std::fs::write(intel_bl.join("brightness"), "500\n").expect("write brightness");

    let hub = ServiceHub::offline();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let active_modal = ActiveModalState::new();
    let (action_tx, _action_rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(action_tx);

    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher.clone(), popups)
            .with_active_modal(active_modal.clone())
            .with_offline_io_sandbox(true)
            .with_virtual_timers(true),
    );
    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    )));
    bridge.attach_extensions(&ext_mgr);
    {
        let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "bundled extensions load errors: {errs:?}");
        bridge.refresh_modal_cache_from(&mgr);
    }

    let _event_guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), dispatcher.clone());

    // Hydrate initial PipeWire, Monitor, and MPRIS baselines silently (startup suppression).
    hub.set_monitor_sysfs_roots(Some(backlight_root), None);
    hub.pipewire().set_snapshot(PipeWireSnapshot {
        available: true,
        default_sink_id: Some(10),
        default_source_id: Some(20),
        sinks: vec![AudioDevice {
            id: 10,
            name: "alsa_output.test".to_owned(),
            description: "Built-in Speaker".to_owned(),
            volume: 0.50,
            volume_pct: 50,
            muted: false,
            is_default: true,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }],
        sources: vec![AudioDevice {
            id: 20,
            name: "alsa_input.test".to_owned(),
            description: "Built-in Mic".to_owned(),
            volume: 0.80,
            volume_pct: 80,
            muted: false,
            is_default: true,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }],
        ..PipeWireSnapshot::default()
    });
    let _ = hub.media().set_players(
        vec![MprisPlayer {
            bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
            key: "spotify".to_owned(),
            identity: "Spotify".to_owned(),
            desktop_entry: None,
            owner_pid: None,
            playback_status: PlaybackStatus::Paused,
            title: "Track".to_owned(),
            artist: "Artist".to_owned(),
            album: String::new(),
            art_url: None,
            track_id: None,
            length_us: None,
            position_us: None,
            position_updated_at_ms: None,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: false,
            can_control: true,
            has_active_audio_stream: false,
            is_proxy: false,
        }],
        true,
    );
    hub.sync_service_snapshots();

    let render_osd_json = || -> Option<String> {
        let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
        let node = mgr.render_hud("kylver.osd", &sample_hud_ctx())?;
        Some(serde_json::to_string(&node).expect("serialize ViewNode"))
    };

    // Wait for initial hydration events to settle while asserting startup suppression.
    std::thread::sleep(Duration::from_millis(120));
    assert!(render_osd_json().is_none());

    // 1. `XF86AudioRaiseVolume` -> `audio/volume-step ["5"]` updates sink 50% -> 55% + shows OSD.
    let _ = dispatch_hardware_command(&hub, &dispatcher, "audio", "volume-step", &["5".to_owned()])
        .expect("audio volume-step +5");
    assert_eq!(
        hub.snapshot().pipewire.default_sink().map(|s| s.volume_pct),
        Some(55)
    );
    let vol_json = poll_until(Duration::from_secs(3), "volume OSD pill", || {
        let json = render_osd_json()?;
        json.contains("55%").then_some(json)
    });
    assert!(vol_json.contains("Volume"));

    // 2. `XF86AudioMute` -> `audio/toggle-mute` mutes default sink + updates OSD pill to Muted.
    let _ = dispatch_hardware_command(&hub, &dispatcher, "audio", "toggle-mute", &[])
        .expect("audio toggle-mute");
    assert_eq!(
        hub.snapshot().pipewire.default_sink().map(|s| s.muted),
        Some(true)
    );
    let _ = poll_until(Duration::from_secs(3), "muted OSD pill", || {
        let json = render_osd_json()?;
        json.contains("Muted").then_some(json)
    });

    // 3. `XF86AudioMicMute` -> `audio/toggle-mic-mute` mutes default source + shows Mic Muted OSD.
    let _ = dispatch_hardware_command(&hub, &dispatcher, "audio", "toggle-mic-mute", &[])
        .expect("audio toggle-mic-mute");
    assert_eq!(
        hub.snapshot().pipewire.default_source().map(|s| s.muted),
        Some(true)
    );
    let _ = poll_until(Duration::from_secs(3), "mic mute OSD pill", || {
        let json = render_osd_json()?;
        json.contains("Mic Muted").then_some(json)
    });

    // 4. `XF86AudioPlay` -> `media/play-pause` transitions Paused -> Playing on offline MPRIS.
    let media_res = dispatch_hardware_command(&hub, &dispatcher, "media", "play-pause", &[])
        .expect("media play-pause");
    assert_eq!(media_res["status"], json!("playing"));
    assert_eq!(
        hub.snapshot().media.active.map(|p| p.playback_status),
        Some(PlaybackStatus::Playing)
    );

    // 5. `XF86MonBrightnessUp` -> `brightness/display-step ["5"]` updates backlight 50% -> 55% + OSD.
    let _ = dispatch_hardware_command(
        &hub,
        &dispatcher,
        "brightness",
        "display-step",
        &["5".to_owned()],
    )
    .expect("brightness display-step +5");
    assert_eq!(hub.snapshot().monitor.display_backlight.percent, 55);
    let _ = poll_until(Duration::from_secs(3), "brightness OSD pill", || {
        let json = render_osd_json()?;
        (json.contains("Brightness") && json.contains("55%")).then_some(json)
    });

    // 6. `Mod+Shift+P` (`menu.power`) and `Mod+Slash` (`menu.keybindings`) open `kylver.menu-dialog`
    //    in `power` and `keybindings` modes with non-zero Rune frames.
    let modal_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1920.0, 1080.0),
        1.0,
        false,
    );
    let mut modal_driver = ComponentPanelDriver::new(
        Box::new(LuauModalSurface::new(
            Arc::clone(&ext_mgr),
            active_modal.clone(),
            dispatcher.clone(),
        )),
        modal_ctx,
        dispatcher.clone(),
    )
    .expect("create LuauModalSurface driver");

    let power_res = modal_driver
        .on_command(
            "open",
            &["menu.power".to_owned(), "{}".to_owned()],
            &dispatcher,
        )
        .expect("open menu.power");
    assert_eq!(power_res["modal_id"], json!("kylver.menu-dialog"));
    assert_eq!(power_res["visible"], json!(true));
    assert!(active_modal.is_active("kylver.menu-dialog"));
    modal_driver.set_visible(true);
    let power_meta = modal_driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step power modal")
        .expect("power modal frame");
    assert!(power_meta.instance_count > 0);

    let kb_res = modal_driver
        .on_command("toggle", &["menu.keybindings".to_owned()], &dispatcher)
        .expect("open menu.keybindings");
    assert_eq!(kb_res["modal_id"], json!("kylver.menu-dialog"));
    assert_eq!(kb_res["visible"], json!(true));
    let kb_meta = modal_driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step keybindings modal")
        .expect("keybindings modal frame");
    assert!(kb_meta.instance_count > 0);
}
