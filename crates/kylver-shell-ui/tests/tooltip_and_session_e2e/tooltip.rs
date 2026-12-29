// SPDX-License-Identifier: MIT

use super::*;
use kylver_shell_core::{
    BarEdge, LogicalRect, OutputInfo, RunePanelComponent, TOOLTIP_INITIAL_DELAY, TOOLTIP_OFFSET_PX,
    TOOLTIP_SURFACE_ID, TOOLTIP_WATCHDOG_INTERVAL, TooltipCommand, TooltipManager, TooltipRequest,
    TooltipStyle, compute_request_tooltip_rect, estimate_tooltip_size_with_style,
};
use kylver_shell_ui::bar::status_bar::embedded_shell_fonts;
use kylver_shell_ui::{
    BAR_HEIGHT, LuauBarExtensions, StatusBar, StatusBarState, TooltipSurface, bar_panel_id,
};

fn is_non_dummy_rect(rect: LogicalRect) -> bool {
    rect.width > 10.0 && rect.height > 10.0 && rect.width.is_finite() && rect.height.is_finite()
}

fn write_bar_extensions(tmp: &TempDir) {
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
}

fn check_anchors(bar_anchors: &BarAnchorRegistry) -> LogicalRect {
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
    luau_audio_anchor.rect
}

struct HoverBarResult {
    hides: Vec<Option<String>>,
    shown: Option<(String, String, LogicalRect)>,
}

struct TooltipHarness {
    bar: RunePanelComponent<StatusBarState>,
    extensions: Extensions,
    tooltip_driver: ComponentPanelDriver,
    tooltips: Arc<TooltipManager>,
    dispatcher: ShellDispatcher,
    action_rx: mpsc::Receiver<ShellAction>,
    snap: Arc<ShellSnapshot>,
    output: OutputInfo,
}

impl TooltipHarness {
    fn load_extensions(
        dir: &Path,
        hub: &ServiceHub,
        bar_anchors: &Arc<BarAnchorRegistry>,
        dispatcher: ShellDispatcher,
    ) -> Extensions {
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let bridge = Arc::new(
            RealHostBridge::new(hub.clone(), dispatcher, popups)
                .with_bar_anchors(Arc::clone(bar_anchors))
                .with_offline_io_sandbox(true),
        );
        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            Some(dir.to_path_buf()),
            None,
        )));
        bridge.attach_extensions(&ext_mgr);
        {
            let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
            let errs = mgr.discover_and_load();
            assert!(errs.is_empty(), "unexpected Luau load errors: {errs:?}");
        }
        ext_mgr
    }

    fn mount(dir: &Path, hub: &ServiceHub, bar_anchors: &Arc<BarAnchorRegistry>) -> Self {
        let tooltips = Arc::new(TooltipManager::new());
        let (action_tx, action_rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(action_tx);
        let ext_mgr = Self::load_extensions(dir, hub, bar_anchors, dispatcher.clone());
        let composer = LuauBarExtensions::new(
            Arc::clone(&ext_mgr),
            Arc::clone(bar_anchors),
            dispatcher.clone(),
        );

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
        let bar = StatusBar::for_output(&output)
            .with_bar_anchors(Arc::clone(bar_anchors))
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
        let tooltip_driver = ComponentPanelDriver::new(
            Box::new(TooltipSurface::new(Arc::clone(&tooltips))),
            tt_ctx,
            dispatcher.clone(),
        )
        .expect("create TooltipSurface driver");
        Self {
            bar,
            extensions: ext_mgr,
            tooltip_driver,
            tooltips,
            dispatcher,
            action_rx,
            snap,
            output,
        }
    }

    fn layout(&mut self) {
        // Step two frames so Rune lays out both built-in StatusBar pills and Luau bar extension icons
        // and fires all `El::on_layout` callbacks into `BarAnchorRegistry`.
        let _ = self
            .bar
            .step_frame(0.0, &self.dispatcher)
            .expect("bar frame 1");
        self.bar.cpu_runtime_mut().mark_dirty();
        let _ = self
            .bar
            .step_frame(1.0 / 60.0, &self.dispatcher)
            .expect("bar frame 2");
        while self.action_rx.try_recv().is_ok() {}
    }

    fn render_active_tooltip(&mut self, expected_rect: LogicalRect) {
        let driver = &mut self.tooltip_driver;
        driver.set_viewport((expected_rect.width, expected_rect.height), 1.0);
        driver.set_visible(true);
        let active_ctx = SurfaceContext::new(
            TOOLTIP_SURFACE_ID,
            Arc::clone(&self.snap),
            Some(self.output.clone()),
            (expected_rect.width, expected_rect.height),
            1.0,
            true,
        );
        driver.on_context(&active_ctx);
        let meta = driver
            .step_frame(1.0 / 60.0, &self.dispatcher)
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
    }

    fn hover_bar_at(&mut self, rect: LogicalRect) -> HoverBarResult {
        self.bar
            .on_pointer_move(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
        let _ = self
            .bar
            .step_frame(1.0 / 60.0, &self.dispatcher)
            .expect("hover frame");
        let mut hides = Vec::new();
        let mut shown = None;
        while let Ok(action) = self.action_rx.try_recv() {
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
    }

    fn cold_hover(&mut self) -> Instant {
        // 1. Hover over built-in `bar-ws-1` workspace pill -> hidden at 399ms, revealed at 400ms!
        let ws1_local = self
            .bar
            .cpu_runtime()
            .runtime()
            .state
            .layout_rect("bar-ws-1")
            .expect("bar-ws-1 local rect");
        let ws1_hover = self.hover_bar_at(ws1_local);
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
        let enter_cmd = self.tooltips.hover_enter(ws1_req.clone(), t0);
        assert!(
            matches!(enter_cmd, TooltipCommand::ScheduleTick(at) if at == t0 + TOOLTIP_INITIAL_DELAY),
            "cold hover must schedule 400ms delay, got {enter_cmd:?}"
        );

        // At 399ms: still hidden (0 Rune instances).
        let cmd_399 = self.tooltips.tick(t0 + Duration::from_millis(399));
        assert_eq!(cmd_399, TooltipCommand::Noop);
        assert!(!self.tooltips.is_visible());
        let idle_meta = self
            .tooltip_driver
            .step_frame(0.0, &self.dispatcher)
            .expect("idle tooltip step")
            .expect("initial idle frame");
        assert_eq!(idle_meta.instance_count, 0);

        // At 400ms: reveals `bar-tooltip` offset 6px below `bar-ws-1` with non-zero Rune render output!
        let t_show = t0 + TOOLTIP_INITIAL_DELAY;
        let cmd_400 = self.tooltips.tick(t_show);
        assert!(matches!(cmd_400, TooltipCommand::Show(_)));
        assert!(self.tooltips.is_visible());
        let ws1_tt_rect = self
            .tooltips
            .active_rect()
            .expect("active tooltip rect at 400ms");
        let expected_ws1_tt = compute_request_tooltip_rect(
            &ws1_req,
            estimate_tooltip_size_with_style(
                &ws1_text,
                &TooltipStyle::from_tokens(&self.snap.theme.tokens),
            ),
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(ws1_tt_rect, expected_ws1_tt);
        assert!(
            (ws1_tt_rect.y - (ws1_rect.y + ws1_rect.height + TOOLTIP_OFFSET_PX).round()).abs()
                < 0.01,
            "top-bar tooltip must sit 6px below anchor rect: tt={ws1_tt_rect:?}, anchor={ws1_rect:?}"
        );
        self.render_active_tooltip(ws1_tt_rect);
        t_show
    }

    fn check_stationary_hover(&self, t_show: Instant) {
        // 2. Stationary hover stability (+500ms with zero pointer movement): must stay visible!
        for step in 1..=5 {
            let t_tick = t_show + TOOLTIP_WATCHDOG_INTERVAL * step;
            self.tooltips.hover_heartbeat("bar-ws-1", t_tick);
            let cmd = self.tooltips.watchdog_tick(t_tick, true);
            assert_eq!(cmd, TooltipCommand::Noop);
            assert!(
                self.tooltips.is_visible(),
                "tooltip must stay visible while stationary at +{}ms",
                step * 100
            );
        }
    }

    fn switch_workspace(&mut self, t_show: Instant) -> Instant {
        // 3. Glide to neighboring widget `bar-ws-2` AND then to Luau bar extension icon `test.audio_btn`
        //    within the 400ms warm window -> 0ms instant handoff with real non-dummy anchor rects!
        let t_ws2 = t_show + Duration::from_millis(550);
        let ws2_local = self
            .bar
            .cpu_runtime()
            .runtime()
            .state
            .layout_rect("bar-ws-2")
            .expect("bar-ws-2 local rect");
        let ws2_hover = self.hover_bar_at(ws2_local);
        for id in ws2_hover.hides.into_iter().flatten() {
            let _ = self.tooltips.hover_leave(&id, t_ws2);
        }
        let (ws2_owner, ws2_text, ws2_rect) =
            ws2_hover.shown.expect("ShowTooltip emitted for bar-ws-2");
        assert_eq!(ws2_owner, "bar-ws-2");
        let ws2_cmd = self.tooltips.hover_enter(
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
        assert!(self.tooltips.is_visible());
        t_ws2
    }

    fn switch_to_audio(
        &mut self,
        t_ws2: Instant,
        audio_anchor: LogicalRect,
    ) -> (Instant, TooltipRequest) {
        // Now move pointer onto the Luau bar extension icon (`test.audio_btn`) within the 400ms warm window!
        let t_luau = t_ws2 + Duration::from_millis(120);
        // Note: bar is at top edge (origin y=0), so output-local coordinates map directly to bar-local
        // coordinates (accounting for 0 top bleed on docked top bar).
        let luau_hover = self.hover_bar_at(audio_anchor);
        for id in luau_hover.hides.into_iter().flatten() {
            let _ = self.tooltips.hover_leave(&id, t_luau);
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
        let luau_cmd = self
            .tooltips
            .hover_enter(luau_req.clone(), t_luau + Duration::from_millis(40));
        assert!(
            matches!(luau_cmd, TooltipCommand::Show(_)),
            "Luau bar extension icon within 400ms warm window must reveal in 0ms, got {luau_cmd:?}"
        );
        let luau_tt_rect = self
            .tooltips
            .active_rect()
            .expect("active Luau tooltip rect");
        assert!(
            (luau_tt_rect.y - (luau_rect.y + luau_rect.height + TOOLTIP_OFFSET_PX).round()).abs()
                < 0.01,
            "Luau widget tooltip must sit 6px below widget rect: tt={luau_tt_rect:?}, anchor={luau_rect:?}"
        );
        self.render_active_tooltip(luau_tt_rect);
        (t_luau, luau_req)
    }

    fn check_dismissals(&mut self, t_luau: Instant, luau_req: TooltipRequest) {
        // 4. Dismissal via PointerLeave -> hides immediately while preserving warm cooldown.
        let t_leave = t_luau + Duration::from_millis(80);
        self.bar.on_pointer_leave();
        let _ = self
            .bar
            .step_frame(1.0 / 60.0, &self.dispatcher)
            .expect("leave frame");
        let mut saw_hide_from_bar = false;
        while let Ok(action) = self.action_rx.try_recv() {
            if let ShellAction::HideTooltip { owner } = action {
                saw_hide_from_bar = true;
                let cmd = match owner {
                    Some(id) => self.tooltips.hover_leave(&id, t_leave),
                    None => self.tooltips.dismiss(t_leave, true),
                };
                assert_eq!(cmd, TooltipCommand::Hide);
            }
        }
        assert!(
            saw_hide_from_bar,
            "bar PointerLeave must emit HideTooltip for hovered Luau widget"
        );
        assert!(!self.tooltips.is_visible());

        // 5. Re-hover within warm window (0ms reveal) -> PointerButton dismisses immediately and
        //    clears warm handoff!
        let t_reenter = t_leave + Duration::from_millis(100);
        assert!(matches!(
            self.tooltips.hover_enter(luau_req.clone(), t_reenter),
            TooltipCommand::Show(_)
        ));
        assert!(self.tooltips.is_visible());

        let t_click = t_reenter + Duration::from_millis(20);
        assert_eq!(self.tooltips.dismiss(t_click, false), TooltipCommand::Hide);
        assert!(!self.tooltips.is_visible());

        // Because PointerButton cleared warm handoff, hovering again requires the full 400ms delay.
        let t_after_click = t_click + Duration::from_millis(30);
        assert!(matches!(
            self.tooltips.hover_enter(luau_req, t_after_click),
            TooltipCommand::ScheduleTick(at) if at == t_after_click + TOOLTIP_INITIAL_DELAY
        ));
        assert!(!self.tooltips.is_visible());

        // 6. Reveal at +400ms, then verify 100ms stale hover watchdog hides bar-tooltip when
        //    `hover_alive == false`.
        let t_reopen = t_after_click + TOOLTIP_INITIAL_DELAY;
        assert!(matches!(
            self.tooltips.tick(t_reopen),
            TooltipCommand::Show(_)
        ));
        assert!(self.tooltips.is_visible());
        assert_eq!(
            self.tooltips
                .watchdog_tick(t_reopen + TOOLTIP_WATCHDOG_INTERVAL, false),
            TooltipCommand::Hide
        );
        assert!(
            !self.tooltips.is_visible(),
            "100ms stale hover watchdog must hide tooltip when hover_alive is false"
        );
    }
}

pub(super) fn exercise_hover_transitions() {
    let tmp = TempDir::new().expect("create isolated TempDir");

    write_bar_extensions(&tmp);
    let hub = ServiceHub::offline();
    let anchors = Arc::new(BarAnchorRegistry::new());
    let mut harness = TooltipHarness::mount(tmp.path(), &hub, &anchors);
    harness.layout();
    let audio_anchor = check_anchors(&anchors);
    let shown = harness.cold_hover();
    harness.check_stationary_hover(shown);
    let workspace = harness.switch_workspace(shown);
    let (audio, request) = harness.switch_to_audio(workspace, audio_anchor);
    harness.check_dismissals(audio, request);
}

fn mount_stay_awake() -> (TooltipHarness, LogicalRect) {
    let hub = ServiceHub::offline();
    let mut config = hub.snapshot().config;
    config.bar.layout = Some(kylver_services::BarLayoutConfig {
        left: Vec::new(),
        center_begin: Vec::new(),
        center: Vec::new(),
        center_end: Vec::new(),
        right: vec!["kylver.stay-awake".to_owned()],
    });
    hub.set_config(config);
    let anchors = Arc::new(BarAnchorRegistry::new());
    let mut harness = TooltipHarness::mount(&bundled_extensions_dir(), &hub, &anchors);
    harness.layout();
    let rect = anchors
        .get(Some("DP-1"), Some(7), "kylver.stay-awake")
        .expect("Stay Awake anchor")
        .rect;
    (harness, rect)
}

#[test]
fn stay_awake_same_frame_hover_and_inhibitor_change_reveal_current_text() {
    let (mut harness, rect) = mount_stay_awake();

    // The pointer enters the previous view; the frame rebuild sees the new idle state.
    harness
        .bar
        .on_pointer_move(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
    set_inhibitors(&mut harness, &["Game"]);
    let now = Instant::now();
    let actions = replay_hover_frame(&mut harness, now);
    let reveal = now + TOOLTIP_INITIAL_DELAY;
    let TooltipCommand::Show(request) = harness.tooltips.tick(reveal) else {
        panic!("expected a tooltip at the original reveal deadline after {actions:?}");
    };
    assert_eq!(request.text, "Idle inhibited by Game");

    // After the first drain the stationary hover still receives live updates.
    set_inhibitors(&mut harness, &[]);
    replay_hover_frame(&mut harness, reveal);
    let visible = harness.tooltips.visible_request().expect("still visible");
    assert_eq!(visible.text, "Stay Awake: Off (click to enable)");
    assert_eq!(
        harness.tooltips.dismiss(reveal, false),
        TooltipCommand::Hide
    );
    set_inhibitors(&mut harness, &["Game"]);
    replay_hover_frame(&mut harness, reveal);
    assert!(harness.tooltips.pending_or_visible_request().is_none());
}

fn set_inhibitors(harness: &mut TooltipHarness, apps: &[&str]) {
    harness
        .extensions
        .lock()
        .expect("extensions")
        .deliver_event(
            "idle.changed",
            json!({ "stay_awake": false, "wayland_inhibitors": apps }),
        );
    // A host context push invalidates the Rune view even without pointer input.
    let ctx = harness.bar.cpu_runtime().runtime().state.ctx.clone();
    harness.bar.on_context(&ctx);
}

#[test]
fn same_frame_launcher_to_stay_awake_reveals_stay_awake() {
    let request = cross_bar_in_one_frame(true);
    assert_eq!(request.text, "Stay Awake: Off (click to enable)");
}

#[test]
fn same_frame_stay_awake_to_launcher_reveals_launcher() {
    let request = cross_bar_in_one_frame(false);
    assert_eq!(request.owner_id, "bar-launcher-btn");
}

fn cross_bar_in_one_frame(launcher_first: bool) -> TooltipRequest {
    let (mut harness, stay_awake) = mount_stay_awake();
    let launcher = harness
        .bar
        .cpu_runtime()
        .runtime()
        .state
        .layout_rect("bar-launcher-btn")
        .expect("launcher anchor");
    let path = if launcher_first {
        [launcher, stay_awake]
    } else {
        [stay_awake, launcher]
    };
    for rect in path {
        harness
            .bar
            .on_pointer_move(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
    }
    let now = Instant::now();
    let actions = replay_hover_frame(&mut harness, now);
    let TooltipCommand::Show(request) = harness.tooltips.tick(now + TOOLTIP_INITIAL_DELAY) else {
        panic!("expected the final hovered widget to reveal after {actions:?}");
    };
    let shows: Vec<_> = actions
        .iter()
        .filter_map(|action| match action {
            ShellAction::ShowTooltip { owner, .. } => Some(owner.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        shows.len(),
        2,
        "both widgets must receive hover: {actions:?}"
    );
    assert_eq!(shows[1], request.owner_id);
    assert!(actions.iter().any(|action| matches!(
        action, ShellAction::HideTooltip { owner: Some(owner) } if owner == shows[0]
    )));
    request
}

fn replay_hover_frame(harness: &mut TooltipHarness, now: Instant) -> Vec<ShellAction> {
    let _ = harness
        .bar
        .step_frame(0.016, &harness.dispatcher)
        .expect("hover frame");
    let actions: Vec<_> = harness.action_rx.try_iter().collect();
    for action in &actions {
        apply_tooltip_action(&harness.tooltips, action.clone(), now);
    }
    actions
}

fn apply_tooltip_action(tooltips: &TooltipManager, action: ShellAction, now: Instant) {
    match action {
        ShellAction::ShowTooltip {
            owner,
            text,
            anchor_rect,
            monitor_global_id,
            is_panel,
            ..
        } => {
            let request = TooltipRequest {
                owner_id: owner,
                text,
                anchor_rect: anchor_rect.expect("bar anchor"),
                bar_edge: BarEdge::Top,
                is_panel,
                monitor_size: (1920.0, 1080.0),
                monitor_global_id,
            };
            let _ = tooltips.hover_enter(request, now);
        }
        ShellAction::SyncBarTooltip {
            owner,
            text,
            monitor_global_id,
        } => {
            let _ = tooltips.sync_owner_texts_for_surface(
                monitor_global_id,
                false,
                &[(owner, text)],
                now,
            );
        }
        ShellAction::HideTooltip { owner: Some(owner) } => {
            let _ = tooltips.hover_leave(&owner, now);
        }
        ShellAction::HideTooltip { owner: None } => {
            let _ = tooltips.dismiss(now, false);
        }
        _ => {}
    }
}
