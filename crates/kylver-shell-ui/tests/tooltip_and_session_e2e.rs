// SPDX-License-Identifier: MIT

//! Full-stack end-to-end integration tests for Component 07 UI & shell orchestration:
//! 1. Real floating tooltips (`StatusBar` + `LuauBarExtensions` + `BarAnchorRegistry` +
//!    `TooltipManager` + `TooltipSurface`): real `El::on_layout` anchor capture (never dummy
//!    `[0, 0, 1, 1]`), 400ms initial delay (hidden at 399ms, revealed at 400ms with 6px offset
//!    and non-zero Rune render output), 0ms warm-handoff switching across workspace pills and
//!    Luau bar extension icons, stationary stability (+500ms), and dismissal via `PointerLeave`,
//!    `PointerButton`, and 100ms stale-hover watchdog expiry.
//! 2. Session confirmation flow (`StartMenu` + real bundled `extensions/kylver.menu-dialog` +
//!    `LuauModalSurface` + `RealHostBridge`): `PowerActionKind::Logout` opens `kylver.menu-dialog`
//!    in `confirm` mode, `Escape` cancels without emitting `QuitSession`, default `Enter` cancels
//!    because Cancel starts focused, and explicit `Tab` + `Enter` confirms and emits `QuitSession`.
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
use kylver_services::ShellSnapshot;
use kylver_services::{
    AudioDevice, MprisPlayer, PipeWireSnapshot, PlaybackStatus, PowerActionKind,
    PowerProfileSnapshot, PowerSnapshot, ServiceHub, SessionPowerAction,
};
use kylver_shell_core::{
    ActiveModalState, BarAnchorRegistry, ComponentPanelDriver, LUAU_HUD_SURFACE_ID,
    LUAU_MODAL_SURFACE_ID, PanelDriver, PopupCoordinator, RealHostBridge, ShellAction,
    ShellDispatcher, SurfaceContext, dispatch_hardware_command, wire_service_events_to_extensions,
};
use kylver_shell_ui::{LuauHudSurface, LuauModalSurface, StartMenu};
use rune::{Key, KeyEvent};
use serde_json::json;
use tempfile::TempDir;

#[path = "tooltip_and_session_e2e/tooltip.rs"]
mod tooltip;

fn bundled_extensions_dir() -> std::path::PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    assert!(
        path.is_dir(),
        "expected bundled extensions directory at {}",
        path.display()
    );
    path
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
    tooltip::exercise_hover_transitions();
}

// ============================================================================
// 2. Session Confirmation E2E (StartMenu -> kylver.menu-dialog confirm -> Escape / Enter)
// ============================================================================

type Extensions = Arc<Mutex<ExtensionManager>>;

fn load_bundled(bridge: &Arc<RealHostBridge>, refresh_modals: bool) -> Extensions {
    let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(bridge) as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    )));
    bridge.attach_extensions(&ext_mgr);
    {
        let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "bundled extensions load errors: {errs:?}");
        if refresh_modals {
            bridge.refresh_modal_cache_from(&mgr);
        }
    }
    ext_mgr
}

fn mount_modal(
    snap: Arc<ShellSnapshot>,
    ext_mgr: &Extensions,
    active_modal: &ActiveModalState,
    dispatcher: &ShellDispatcher,
) -> ComponentPanelDriver {
    let modal_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        snap,
        None,
        (1920.0, 1080.0),
        1.0,
        false,
    );
    ComponentPanelDriver::new(
        Box::new(LuauModalSurface::new(
            Arc::clone(ext_mgr),
            active_modal.clone(),
            dispatcher.clone(),
        )),
        modal_ctx,
        dispatcher.clone(),
    )
    .expect("create LuauModalSurface driver")
}

// Helper: route queued ShellActions the same way `HostRuntime::handle_action` does,
// returning whether `QuitSession` was dispatched to the compositor transport plus all actions.
fn pump_session_actions(
    modal_driver: &mut ComponentPanelDriver,
    action_rx: &mpsc::Receiver<ShellAction>,
    dispatcher: &ShellDispatcher,
) -> (bool, Vec<ShellAction>) {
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
                    "default_focus": "cancel",
                })
                .to_string();
                let res = modal_driver
                    .on_command(
                        "open",
                        &["kylver.menu-dialog".to_owned(), args_json],
                        dispatcher,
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
}

struct LogoutDialog {
    start_menu: kylver_shell_core::RunePanelComponent<kylver_shell_ui::StartMenuState>,
    modal_driver: ComponentPanelDriver,
    active_modal: ActiveModalState,
    dispatcher: ShellDispatcher,
    action_rx: mpsc::Receiver<ShellAction>,
}

impl LogoutDialog {
    fn trigger_logout(&mut self, frame_label: &str) {
        self.start_menu.set_visible(true);
        self.start_menu
            .cpu_runtime_mut()
            .runtime_mut()
            .state
            .trigger_power_action(PowerActionKind::Logout, None);
        let _ = self
            .start_menu
            .step_frame(1.0 / 60.0, &self.dispatcher)
            .expect(frame_label);
    }

    fn open_and_cancel(&mut self) {
        self.trigger_logout("step StartMenu after Logout trigger");
        let Self {
            modal_driver,
            dispatcher,
            active_modal,
            action_rx,
            ..
        } = self;
        let (quit_on_open, open_actions) =
            pump_session_actions(modal_driver, action_rx, dispatcher);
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
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("step confirm modal")
            .expect("confirm modal must commit Rune frame");
        assert!(
            confirm_meta.instance_count > 0,
            "confirm modal must render non-zero Rune instances"
        );

        // 2. Press Escape -> closes modal and does NOT emit `quit_session`!
        modal_driver.on_keyboard_enter();
        assert!(modal_driver.on_key(KeyEvent::from(Key::Escape), true, false, dispatcher));
        let _ = modal_driver
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("step modal after Escape");
        let (quit_on_escape, escape_actions) =
            pump_session_actions(modal_driver, action_rx, dispatcher);
        assert!(
            !quit_on_escape,
            "Escape in confirmation modal must NOT emit quit_session: {escape_actions:?}"
        );
        assert!(
            !active_modal.is_open(),
            "Escape must close kylver.menu-dialog"
        );
        assert!(!modal_driver.is_visible());
    }

    fn reopen_and_confirm(&mut self) {
        self.trigger_logout("step StartMenu after second Logout trigger");
        let Self {
            modal_driver,
            dispatcher,
            active_modal,
            action_rx,
            ..
        } = self;
        let (quit_on_reopen, reopen_actions) =
            pump_session_actions(modal_driver, action_rx, dispatcher);
        assert!(
            !quit_on_reopen,
            "re-opening Logout confirm modal must not quit immediately: {reopen_actions:?}"
        );
        assert!(active_modal.is_active("kylver.menu-dialog"));
        let _ = modal_driver
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("step re-opened confirm modal");

        modal_driver.on_keyboard_enter();
        assert!(modal_driver.on_key(KeyEvent::from(Key::Enter), true, false, dispatcher));
        let _ = modal_driver
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("step modal after Enter on Cancel");
        let (quit_on_default_enter, default_enter_actions) =
            pump_session_actions(modal_driver, action_rx, dispatcher);
        assert!(
            !quit_on_default_enter,
            "Enter on default Cancel focus must NOT emit quit_session: {default_enter_actions:?}"
        );
        assert!(!active_modal.is_open());

        self.trigger_logout("step StartMenu after third Logout trigger");
        let Self {
            modal_driver,
            dispatcher,
            active_modal,
            action_rx,
            ..
        } = self;
        let (quit_on_third, _) = pump_session_actions(modal_driver, action_rx, dispatcher);
        assert!(!quit_on_third);
        assert!(active_modal.is_active("kylver.menu-dialog"));
        let _ = modal_driver
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("step third confirm modal");

        modal_driver.on_keyboard_enter();
        assert!(modal_driver.on_key(KeyEvent::from(Key::Tab), true, false, dispatcher));
        assert!(modal_driver.on_key(KeyEvent::from(Key::Enter), true, false, dispatcher));
        let _ = modal_driver
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("step modal after explicit Confirm");
        let (quit_on_enter, enter_actions) =
            pump_session_actions(modal_driver, action_rx, dispatcher);
        assert!(
            quit_on_enter,
            "Enter on focused Confirm button must dispatch quit_session to transport: {enter_actions:?}"
        );
        assert!(
            !active_modal.is_open(),
            "confirming action must settle and close kylver.menu-dialog"
        );
    }
}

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
    let ext_mgr = load_bundled(&bridge, true);
    let snap = Arc::new(hub.snapshot());
    let start_menu = StartMenu::from_snapshot(&snap)
        .into_rune_panel()
        .expect("create StartMenu driver");
    let modal_driver = mount_modal(Arc::clone(&snap), &ext_mgr, &active_modal, &dispatcher);
    let mut dialog = LogoutDialog {
        start_menu,
        modal_driver,
        active_modal,
        dispatcher,
        action_rx,
    };
    dialog.open_and_cancel();
    dialog.reopen_and_confirm();
}

// ============================================================================
// 3. Multi-Domain OSD Startup Suppression & Reactive Pills E2E
// ============================================================================

fn mock_display(tmp: &TempDir) -> std::path::PathBuf {
    let backlight_root = tmp.path().join("backlight");
    let intel_bl = backlight_root.join("intel_backlight");
    std::fs::create_dir_all(&intel_bl).expect("mkdir intel_backlight");
    std::fs::write(intel_bl.join("max_brightness"), "1000\n").expect("write max_brightness");
    std::fs::write(intel_bl.join("brightness"), "500\n").expect("write brightness");
    backlight_root
}

fn audio_snapshot(volume: f64, volume_pct: u16) -> PipeWireSnapshot {
    PipeWireSnapshot {
        available: true,
        default_sink_id: Some(10),
        default_source_id: Some(20),
        sinks: vec![AudioDevice {
            id: 10,
            name: "alsa_output.test".to_owned(),
            description: "Built-in Speaker".to_owned(),
            volume,
            volume_pct,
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
    }
}

fn initial_keyboard() -> CompositorSnapshot {
    CompositorSnapshot {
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
    }
}

fn balanced_power() -> PowerSnapshot {
    PowerSnapshot {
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
    }
}

fn render_osd_json(ext_mgr: &Extensions) -> Option<String> {
    let mut mgr = ext_mgr.lock().expect("lock ext_mgr");
    let node = mgr.render_hud("kylver.osd", &sample_hud_ctx())?;
    Some(serde_json::to_string(&node).expect("serialize ViewNode"))
}

fn hud_context(hub: &ServiceHub) -> SurfaceContext {
    SurfaceContext::new(
        LUAU_HUD_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1920.0, 1080.0),
        1.0,
        true,
    )
}

struct Osd<'a> {
    hub: &'a ServiceHub,
    ext_mgr: &'a Extensions,
    bridge: &'a RealHostBridge,
    dispatcher: &'a ShellDispatcher,
    hud_driver: ComponentPanelDriver,
    virtual_now_ms: u64,
}

impl<'a> Osd<'a> {
    fn mount(
        hub: &'a ServiceHub,
        ext_mgr: &'a Extensions,
        bridge: &'a RealHostBridge,
        dispatcher: &'a ShellDispatcher,
    ) -> Self {
        let hud_ctx_surface = hud_context(hub);
        let hud_driver = ComponentPanelDriver::new(
            Box::new(LuauHudSurface::new(Arc::clone(ext_mgr), dispatcher.clone())),
            hud_ctx_surface,
            dispatcher.clone(),
        )
        .expect("create LuauHudSurface driver");
        Self {
            hub,
            ext_mgr,
            bridge,
            dispatcher,
            hud_driver,
            virtual_now_ms: 0,
        }
    }

    fn check_startup(&mut self) {
        // Allow the async event worker to drain all 4 initial hydration snapshots, then assert
        // `kylver.osd` remained strictly hidden throughout!
        std::thread::sleep(Duration::from_millis(120));
        assert!(
            render_osd_json(self.ext_mgr).is_none(),
            "kylver.osd must stay hidden (render_hud == None) through all initial service hydrations"
        );
        let idle_hud = self
            .hud_driver
            .step_frame(0.0, self.dispatcher)
            .expect("step idle LuauHudSurface")
            .expect("initial HUD frame");
        assert_eq!(
            idle_hud.instance_count, 0,
            "hidden kylver.osd must emit 0 Rune instances during startup hydration"
        );
    }

    fn expect_and_auto_dismiss(&mut self, domain_label: &str, expected_substrings: &[&str]) {
        let rendered = poll_until(Duration::from_secs(3), domain_label, || {
            let json = render_osd_json(self.ext_mgr)?;
            expected_substrings
                .iter()
                .all(|needle| json.contains(needle))
                .then_some(json)
        });
        assert!(
            !rendered.is_empty(),
            "expected non-empty ViewNode JSON for {domain_label}"
        );

        let ctx = hud_context(self.hub);
        self.hud_driver.on_context(&ctx);
        let meta = self
            .hud_driver
            .step_frame(1.0 / 60.0, self.dispatcher)
            .expect("step active LuauHudSurface")
            .expect("active OSD must commit Rune frame");
        assert!(
            meta.instance_count > 0,
            "active OSD for {domain_label} must emit non-zero Rune instances"
        );

        // Advance monotonic virtual clock past default 1500ms dismiss timeout -> auto-dismisses!
        self.virtual_now_ms += 1_600;
        let fired = self.bridge.advance_virtual_timers(self.virtual_now_ms);
        assert!(
            fired >= 1,
            "expected OSD dismiss virtual timer to fire for {domain_label}"
        );
        assert!(
            render_osd_json(self.ext_mgr).is_none(),
            "OSD for {domain_label} must auto-dismiss after virtual timer expires"
        );
    }

    fn exercise_changes(
        &mut self,
        mut pw_snap: PipeWireSnapshot,
        mut comp_snap: CompositorSnapshot,
        mut power_snap: PowerSnapshot,
    ) {
        let hub = self.hub;
        // --- Phase B: Trigger all 7 reactive domains and verify OSD pill + auto-dismiss ---

        // 1. Mic mute change.
        pw_snap.sources[0].muted = true;
        hub.pipewire().set_snapshot(pw_snap);
        hub.sync_service_snapshots();
        self.expect_and_auto_dismiss("mic mute", &["Mic Muted"]);

        // 2. Display brightness change (50% -> 60%).
        let _ = hub
            .adjust_display_brightness(10)
            .expect("adjust display brightness");
        self.expect_and_auto_dismiss("display brightness", &["Brightness", "60%"]);

        // 3. Keyboard brightness change (50% -> 100%).
        let _ = hub
            .adjust_kbd_brightness(50)
            .expect("adjust keyboard brightness");
        self.expect_and_auto_dismiss("keyboard brightness", &["Keyboard", "100%"]);

        // 4. Caps Lock toggle (`keyboard_locks.caps_lock: false -> true`).
        comp_snap.keyboard_locks.caps_lock = true;
        hub.update_compositor_snapshot(comp_snap.clone());
        self.expect_and_auto_dismiss("caps lock", &["Caps Lock On"]);

        // 5. XKB keyboard layout switch (`US` -> `DE` / `German`).
        comp_snap.input.keyboard.active_index = 1;
        comp_snap.input.keyboard.active_name = "German".to_owned();
        comp_snap.input.keyboard.active_short_code = "DE".to_owned();
        hub.update_compositor_snapshot(comp_snap);
        self.expect_and_auto_dismiss("xkb layout", &["DE", "German"]);

        // 6. Power profile change (`balanced` -> `performance`).
        power_snap.power_profiles.active_profile = "performance".to_owned();
        hub.power().set_snapshot(power_snap);
        hub.sync_service_snapshots();
        self.expect_and_auto_dismiss("power profile", &["Performance"]);

        // 7. Night Light change (`false` -> `true` @ `4200K`).
        let _ = hub.set_night_light(true, 4200);
        self.expect_and_auto_dismiss("night light", &["Night Light", "4200K"]);
    }
}

#[test]
fn multi_domain_osd_startup_suppression_and_reactive_pills_e2e() {
    let tmp = TempDir::new().expect("create isolated TempDir");

    // Set up isolated mock sysfs roots for both display backlight and keyboard LED backlight.
    let backlight_root = mock_display(&tmp);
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
    let ext_mgr = load_bundled(&bridge, false);
    let _event_guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), dispatcher.clone());

    let mut osd = Osd::mount(&hub, &ext_mgr, &bridge, &dispatcher);
    // --- Phase A: Async initial hydration across PipeWire, Monitor, Compositor, and Power ---
    // PipeWire initial hydration (default sink 60% unmuted + default source 80% unmuted).
    let pw_snap = audio_snapshot(0.60, 60);
    hub.pipewire().set_snapshot(pw_snap.clone());
    hub.sync_service_snapshots();

    // Monitor initial hydration (display 50%, kbd 50%, Night Light off @ 6500K).
    hub.set_monitor_sysfs_roots(Some(backlight_root), Some(leds_root));
    let _ = hub.set_night_light(false, 6500);

    // Compositor initial hydration (connected, US XKB layout, Caps/Num Lock off).
    let comp_snap = initial_keyboard();
    hub.update_compositor_snapshot(comp_snap.clone());

    // Power initial hydration (`balanced` profile).
    let power_snap = balanced_power();
    hub.power().set_snapshot(power_snap.clone());
    hub.sync_service_snapshots();

    osd.check_startup();
    osd.exercise_changes(pw_snap, comp_snap, power_snap);
}

// ============================================================================
// 4. Hardware Command Dispatch -> ServiceHub + kylver.osd + kylver.menu-dialog
// ============================================================================

fn hydrate_hardware(hub: &ServiceHub, backlight_root: std::path::PathBuf) {
    // Hydrate initial PipeWire, Monitor, and MPRIS baselines silently (startup suppression).
    hub.set_monitor_sysfs_roots(Some(backlight_root), None);
    hub.pipewire().set_snapshot(audio_snapshot(0.50, 50));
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
}

fn check_hardware_commands(hub: &ServiceHub, dispatcher: &ShellDispatcher, ext_mgr: &Extensions) {
    // 1. `XF86AudioRaiseVolume` -> `audio/volume-step ["5"]` updates sink 50% -> 55% + shows OSD.
    let _ = dispatch_hardware_command(hub, dispatcher, "audio", "volume-step", &["5".to_owned()])
        .expect("audio volume-step +5");
    assert_eq!(
        hub.snapshot().pipewire.default_sink().map(|s| s.volume_pct),
        Some(55)
    );
    let vol_json = poll_until(Duration::from_secs(3), "volume OSD pill", || {
        let json = render_osd_json(ext_mgr)?;
        json.contains("55%").then_some(json)
    });
    assert!(vol_json.contains("Volume"));

    // 2. `XF86AudioMute` -> `audio/toggle-mute` mutes default sink + updates OSD pill to Muted.
    let _ = dispatch_hardware_command(hub, dispatcher, "audio", "toggle-mute", &[])
        .expect("audio toggle-mute");
    assert_eq!(
        hub.snapshot().pipewire.default_sink().map(|s| s.muted),
        Some(true)
    );
    let _ = poll_until(Duration::from_secs(3), "muted OSD pill", || {
        let json = render_osd_json(ext_mgr)?;
        json.contains("Muted").then_some(json)
    });

    // 3. `XF86AudioMicMute` -> `audio/toggle-mic-mute` mutes default source + shows Mic Muted OSD.
    let _ = dispatch_hardware_command(hub, dispatcher, "audio", "toggle-mic-mute", &[])
        .expect("audio toggle-mic-mute");
    assert_eq!(
        hub.snapshot().pipewire.default_source().map(|s| s.muted),
        Some(true)
    );
    let _ = poll_until(Duration::from_secs(3), "mic mute OSD pill", || {
        let json = render_osd_json(ext_mgr)?;
        json.contains("Mic Muted").then_some(json)
    });

    // 4. `XF86AudioPlay` -> `media/play-pause` transitions Paused -> Playing on offline MPRIS.
    let media_res = dispatch_hardware_command(hub, dispatcher, "media", "play-pause", &[])
        .expect("media play-pause");
    assert_eq!(media_res["status"], json!("playing"));
    assert_eq!(
        hub.snapshot().media.active.map(|p| p.playback_status),
        Some(PlaybackStatus::Playing)
    );

    // 5. `XF86MonBrightnessUp` -> `brightness/display-step ["5"]` updates backlight 50% -> 55% + OSD.
    let _ = dispatch_hardware_command(
        hub,
        dispatcher,
        "brightness",
        "display-step",
        &["5".to_owned()],
    )
    .expect("brightness display-step +5");
    assert_eq!(hub.snapshot().monitor.display_backlight.percent, 55);
    let _ = poll_until(Duration::from_secs(3), "brightness OSD pill", || {
        let json = render_osd_json(ext_mgr)?;
        (json.contains("Brightness") && json.contains("55%")).then_some(json)
    });
}

fn check_menu_modes(
    modal_driver: &mut ComponentPanelDriver,
    active_modal: &ActiveModalState,
    dispatcher: &ShellDispatcher,
) {
    // 6. `Mod+Shift+P` (`menu.power`) and `Mod+Slash` (`menu.keybindings`) open `kylver.menu-dialog`
    //    in `power` and `keybindings` modes with non-zero Rune frames.
    let power_res = modal_driver
        .on_command(
            "open",
            &["menu.power".to_owned(), "{}".to_owned()],
            dispatcher,
        )
        .expect("open menu.power");
    assert_eq!(power_res["modal_id"], json!("kylver.menu-dialog"));
    assert_eq!(power_res["visible"], json!(true));
    assert!(active_modal.is_active("kylver.menu-dialog"));
    modal_driver.set_visible(true);
    let power_meta = modal_driver
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("step power modal")
        .expect("power modal frame");
    assert!(power_meta.instance_count > 0);

    let kb_res = modal_driver
        .on_command("toggle", &["menu.keybindings".to_owned()], dispatcher)
        .expect("open menu.keybindings");
    assert_eq!(kb_res["modal_id"], json!("kylver.menu-dialog"));
    assert_eq!(kb_res["visible"], json!(true));
    let kb_meta = modal_driver
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("step keybindings modal")
        .expect("keybindings modal frame");
    assert!(kb_meta.instance_count > 0);
}

#[test]
fn hardware_command_dispatch_drives_service_hub_osd_and_menu_dialog_modes_e2e() {
    let tmp = TempDir::new().expect("create isolated TempDir");

    let backlight_root = mock_display(&tmp);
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
    let ext_mgr = load_bundled(&bridge, true);
    let _event_guard =
        wire_service_events_to_extensions(&hub, Arc::clone(&ext_mgr), dispatcher.clone());

    hydrate_hardware(&hub, backlight_root);
    // Wait for initial hydration events to settle while asserting startup suppression.
    std::thread::sleep(Duration::from_millis(120));
    assert!(render_osd_json(&ext_mgr).is_none());

    check_hardware_commands(&hub, &dispatcher, &ext_mgr);
    let mut modal_driver = mount_modal(
        Arc::new(hub.snapshot()),
        &ext_mgr,
        &active_modal,
        &dispatcher,
    );
    check_menu_modes(&mut modal_driver, &active_modal, &dispatcher);
}
