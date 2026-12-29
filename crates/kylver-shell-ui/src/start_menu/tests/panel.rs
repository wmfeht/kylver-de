// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::shm_ring::ShmRingReader;
use kylver_shell_core::{ComponentPanelDriver, PanelRole, SurfaceLayer};

#[test]
fn start_menu_metadata_excludes_clock_and_toggles_exclusive_keyboard_mode() {
    let menu = StartMenu::new();
    let spec = menu.spec();
    assert_launcher_surface(&spec);
    assert!(!spec.initially_visible);
    assert_eq!(spec.keyboard_mode, KeyboardMode::Exclusive);

    let slices = menu.interested_slices();
    for required in [
        ServiceSlice::Launcher,
        ServiceSlice::Compositor,
        ServiceSlice::Theme,
        ServiceSlice::Config,
    ] {
        assert!(
            slices.contains(&required),
            "missing subscription to {required:?}"
        );
    }
    assert!(
        !slices.contains(&ServiceSlice::Clock),
        "hidden launcher must never subscribe to ServiceSlice::Clock"
    );

    let mut panel = menu.into_rune_panel().expect("rune panel");
    assert!(!panel.is_visible());
    assert_eq!(panel.keyboard_mode(), KeyboardMode::None);

    panel.set_visible(true);
    assert!(panel.is_visible());
    assert_eq!(panel.keyboard_mode(), KeyboardMode::Exclusive);

    panel.set_visible(false);
    assert!(!panel.is_visible());
    assert_eq!(panel.keyboard_mode(), KeyboardMode::None);
}

fn assert_launcher_surface(spec: &SurfaceSpec) {
    assert_eq!(spec.panel_id, START_MENU_ID);
    assert_eq!(spec.role, PanelRole::Launcher);
    assert_eq!(spec.layer, SurfaceLayer::Overlay);
}

#[test]
fn cpu_panel_runtime_renders_home_view_instances_and_r8_glyph_atlas_into_memfd() {
    let mut tokens = kylver_tokens::SemanticTokens::default();
    tokens.transparency.enabled = Some(true);
    let state = StartMenuState::new(
        KylverLook::from_tokens(&tokens),
        fixture_launcher(),
        LauncherConfig::default(),
    );
    let mut rt = CpuPanelRuntime::new(START_MENU_ID, state, view::view, (1440.0, 900.0), 1.0)
        .expect("create cpu runtime");
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

    let spec = StartMenu::surface_spec();
    let glass = rt.runtime().state.glass_spec(&spec);
    let meta = rt
        .step_frame(0.0, glass)
        .expect("step frame")
        .expect("initial commit");

    assert!(
        meta.instance_count > 10,
        "expected rich Start Menu instances"
    );
    assert!(
        meta.atlas_dirty_y_end > meta.atlas_dirty_y_start,
        "expected CPU R8 glyph atlas rows for rendered labels"
    );
    let glass = meta.glass;
    assert!(glass.blur_px > 0);
    assert!(glass.opacity_u8 > 0);

    let fd = rt.try_clone_ring_fd().expect("clone memfd");
    let reader = ShmRingReader::from_fd(fd, rt.ring_byte_size() as usize).expect("reader");
    reader.layout().validate_commit(&meta).expect("valid meta");

    let mut inst_bytes = Vec::new();
    reader
        .read_slot_instances(meta.slot_idx as usize, meta.instance_count, &mut inst_bytes)
        .expect("read instances");
    assert_eq!(inst_bytes.len(), meta.instance_count as usize * 128);

    let mut atlas_bytes = Vec::new();
    reader
        .read_slot_atlas_rows(
            meta.slot_idx as usize,
            meta.atlas_dirty_y_start,
            meta.atlas_dirty_y_end,
            &mut atlas_bytes,
        )
        .expect("read atlas rows");
    assert!(
        atlas_bytes.iter().any(|&b| b > 0),
        "expected non-zero R8 glyph coverage in memfd"
    );
}

#[test]
fn shell_component_adapter_renders_and_handles_commands() {
    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (1440.0, 900.0), 1.0, true);
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    let mut driver = ComponentPanelDriver::new(Box::new(StartMenu::new()), ctx, dispatcher.clone())
        .expect("component panel driver");

    let meta = driver
        .step_frame(0.0, &dispatcher)
        .expect("step")
        .expect("commit");
    assert!(meta.instance_count > 0);
    assert!(meta.atlas_dirty_y_end > meta.atlas_dirty_y_start);

    let status = driver
        .on_command("status", &[], &dispatcher)
        .expect("status command");
    assert_eq!(status["panel_id"], START_MENU_ID);

    driver.on_keyboard_enter();
    send_key(
        &mut driver,
        KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        },
        &dispatcher,
    );
    assert_eq!(drain_rx(&rx), vec![ShellAction::HideLauncher]);
}

#[test]
fn panel_background_click_absorbs_without_dismissing_and_preserves_child_clicks() {
    let mut menu = MenuPanel::default_visible();
    menu.panel.on_keyboard_enter();

    // Focus the query input by typing a character first, then click a non-interactive area
    // inside `startmenu-panel` (the passive pinned column heading).
    menu.type_text("a");
    menu.press(Key::Escape);
    assert!(menu.state().query.text.is_empty());
    assert!(menu.actions().is_empty());

    // Click a non-interactive empty region inside `startmenu-panel` (the shelf padding area).
    let ([px, py, pw, _], _) = menu
        .panel
        .cpu_runtime()
        .runtime()
        .presented("startmenu-panel")
        .expect("startmenu-panel rect");
    menu.click_at((px + pw * 0.5, py + SHELF_HEADER_HEIGHT + 8.0), FRAME);

    assert!(
        menu.state().visible,
        "clicking a non-interactive region inside startmenu-panel must not dismiss"
    );
    assert!(
        menu.actions().is_empty(),
        "non-interactive panel click must emit no HideLauncher"
    );

    // Clicking an interactive control inside `startmenu-panel` must fire normally.
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-reload-theme-btn")
            .is_none(),
        "duplicate footer reload-theme button must not be rendered"
    );

    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-all-apps-btn")
            .is_some(),
        "All apps button must be rendered in header"
    );
    assert!(
        menu.panel
            .cpu_runtime()
            .runtime()
            .find(SETTINGS_BUTTON_KEY)
            .is_some(),
        "footer Settings button must be rendered"
    );

    menu.click(ALL_APPS_BUTTON_KEY, FRAME);
    assert!(matches!(
        &menu.state().mode,
        ViewMode::Browse { route, .. } if route == "root"
    ));

    menu.click(LOCK_BUTTON_KEY, FRAME);
    assert_eq!(
        menu.actions(),
        vec![
            ShellAction::HideLauncher,
            ShellAction::RequestSessionAction {
                action: SessionPowerAction::Lock,
                skip_confirm: true,
            },
        ]
    );

    assert_component_panel_clicks();
}

fn assert_component_panel_clicks() {
    // Also verify component_view absorbs interior clicks and dismisses on scrim clicks.
    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (1440.0, 900.0), 1.0, true);
    let (comp_tx, comp_rx) = mpsc::channel();
    let comp_disp = ShellDispatcher::from_mpsc(comp_tx);
    let mut comp_driver =
        ComponentPanelDriver::new(Box::new(StartMenu::new()), ctx, comp_disp.clone())
            .expect("component panel driver");
    let _ = comp_driver.step_frame(0.0, &comp_disp).expect("frame");

    let panel_top = PanelAnchor::new(900.0, 0.0).top_for_height(SHELF_ONE_ROW_HEIGHT);
    click(
        &mut comp_driver,
        (720.0, panel_top + SHELF_ONE_ROW_HEIGHT * 0.5),
    );
    let _ = comp_driver
        .step_frame(1.0 / 60.0, &comp_disp)
        .expect("step");
    assert!(
        drain_rx(&comp_rx).is_empty(),
        "component_view interior click must not dismiss"
    );

    // Top-left corner (10, 10) is on the scrim outside the centered panel.
    click(&mut comp_driver, (10.0, 10.0));
    let _ = comp_driver
        .step_frame(1.0 / 60.0, &comp_disp)
        .expect("step");
    assert_eq!(drain_rx(&comp_rx), vec![ShellAction::HideLauncher]);
}

#[test]
fn start_menu_respects_pinned_layout_top_inset_backdrop_dim_and_scrollbars() {
    use kylver_services::BarPosition;

    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    snap.config.launcher.top_inset_auto = true;
    snap.config.launcher.top_inset_px = 72.0;
    snap.config.launcher.backdrop_dim = 55;
    snap.config.bar.position = BarPosition::Top;
    snap.config.bar.floating = true;
    snap.config.bar.floating_margin_y = 12.0;
    snap.config.scrollbars.expand_on_hover = true;
    snap.config.scrollbars.hover_width = 14;

    let mut state = StartMenuState::from_snapshot(&snap);
    assert_list_with_auto_inset(&state);

    // Switching to explicit top_inset_px & disabled scrollbar hover expansion updates live.
    snap.config.launcher.top_inset_auto = false;
    snap.config.scrollbars.expand_on_hover = false;
    snap.slices.bump(ServiceSlice::Config);
    let ctx = context(snap, true);
    assert!(state.apply_context(&ctx));
    assert_list_with_fixed_inset(&state);
}

fn assert_list_with_auto_inset(state: &StartMenuState) {
    assert_eq!(state.pinned_cols(), SHELF_COLUMNS);
    assert_eq!(state.effective_top_inset(), 30.0 + 12.0);
    assert_eq!(state.look.scrollbar_hover_width, Some(14.0));
}

fn assert_list_with_fixed_inset(state: &StartMenuState) {
    assert_eq!(state.pinned_cols(), SHELF_COLUMNS);
    assert!((state.effective_top_inset() - 72.0).abs() < 0.01);
    assert_eq!(state.look.scrollbar_hover_width, None);
}

#[test]
fn selecting_a_theme_keeps_the_menu_toned_until_the_hub_publishes_its_variant() {
    use kylver_services::launcher::{LauncherActionKind, MenuItem, MenuKind};

    let hub = ServiceHub::offline();
    hub.update_config(|cfg| {
        cfg.theme_variants
            .insert("nord".into(), kylver_tokens::ThemeTone::Contrast);
    })
    .expect("select variant");
    let mut snap = hub.snapshot();
    Arc::make_mut(&mut snap.launcher)
        .menu_tree
        .insert(MenuItem {
            id: "appearance.themes.nord".to_owned(),
            parent: "appearance".to_owned(),
            kind: MenuKind::Action,
            label: "Nord".to_owned(),
            action_kind: LauncherActionKind::SwitchTheme {
                preset: "nord".to_owned(),
            },
            ..MenuItem::default()
        });
    let mut state = StartMenuState::from_snapshot(&snap);
    state.open_route("appearance", None);
    let index = state
        .browse_rows
        .iter()
        .position(|row| row.item_id == "appearance.themes.nord")
        .expect("nord row");
    let previous = state.look.bg_base;
    state.activate_browse_index(index, None);
    assert_eq!(state.look.bg_base, previous);
    let theme = hub.apply_theme_preset("nord").expect("apply");
    assert!(state.apply_context(&context(hub.snapshot(), true)));
    assert_eq!(
        state.look.bg_base,
        KylverLook::from_tokens(&theme.tokens).bg_base
    );
}

#[test]
fn scrollbars_only_config_change_marks_dirty_and_switch_theme_preserves_hover_width() {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    snap.config.scrollbars.expand_on_hover = true;
    snap.config.scrollbars.hover_width = 12;

    let mut state = StartMenuState::from_snapshot(&snap);
    assert_eq!(state.look.scrollbar_hover_width, Some(12.0));

    // 1. Changing ONLY `config.scrollbars.hover_width` (with theme, launcher, bar unchanged)
    //    must still return `true` from `apply_context` and refresh `look.scrollbar_hover_width`.
    snap.config.scrollbars.hover_width = 18;
    snap.slices.bump(ServiceSlice::Config);
    let ctx_widen = context(snap.clone(), true);
    assert!(
        state.apply_context(&ctx_widen),
        "changing only config.scrollbars.hover_width must mark StartMenuState dirty"
    );
    assert_eq!(state.look.scrollbar_hover_width, Some(18.0));

    // 2. Disabling ONLY `config.scrollbars.expand_on_hover` must also mark dirty.
    snap.config.scrollbars.expand_on_hover = false;
    snap.slices.bump(ServiceSlice::Config);
    let ctx_disable = context(snap.clone(), true);
    assert!(
        state.apply_context(&ctx_disable),
        "disabling only config.scrollbars.expand_on_hover must mark StartMenuState dirty"
    );
    assert_eq!(state.look.scrollbar_hover_width, None);

    // 3. Re-enabling scrollbar hover expansion and switching theme inline must preserve
    //    `scrollbar_hover_width`.
    snap.config.scrollbars.expand_on_hover = true;
    snap.config.scrollbars.hover_width = 15;
    snap.slices.bump(ServiceSlice::Config);
    let ctx_enable = context(snap, true);
    assert!(state.apply_context(&ctx_enable));
    assert_eq!(state.look.scrollbar_hover_width, Some(15.0));

    state.open_route("themes", None);
    assert!(
        matches!(
            state.take_actions().as_slice(),
            [ShellAction::OpenModal { modal_id, .. }, ShellAction::HideLauncher]
                if modal_id == "kylver.theme-picker"
        ),
        "themes route must redirect to kylver.theme-picker modal"
    );
    assert_eq!(
        state.look.scrollbar_hover_width,
        Some(15.0),
        "theme redirect must preserve configured scrollbar_hover_width"
    );
}

#[test]
fn start_menu_rune_panel_handles_ime_preedit_commit_and_touch() {
    use rune::TouchPhase;

    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    let mut panel = StartMenu::from_snapshot(&snap)
        .into_rune_panel()
        .expect("build start menu rune panel");
    let dispatcher = ShellDispatcher::noop();

    panel.set_viewport((1440.0, 900.0), 1.0);
    panel.set_visible(true);
    panel.on_keyboard_enter();
    let _ = panel.step_frame(0.0, &dispatcher).expect("initial layout");

    let ime_state = panel.ime_state();
    assert!(
        ime_state.enabled && !ime_state.secure && ime_state.cursor_rect.is_some(),
        "visible StartMenu search text_input must publish enabled non-secure PanelImeState with caret rect; got {ime_state:?}"
    );

    panel.on_ime_focus(true);
    panel.on_ime_preedit(Some("ふ".to_owned()), 0, 3);
    let _ = panel
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("preedit frame");
    assert!(
        panel.cpu_runtime().runtime().state.query.is_composing(),
        "StartMenu search field must show active IME composition during preedit"
    );

    panel.on_ime_commit("Foot".to_owned());
    let _ = panel
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("commit frame");
    assert_eq!(panel.cpu_runtime().runtime().state.query.text, "Foot");
    assert!(!panel.cpu_runtime().runtime().state.query.is_composing());
    assert!(panel.cpu_runtime().runtime().state.is_searching());

    // Forward a touch tap on the backdrop scrim (top-left corner) to dismiss cleanly.
    panel.on_touch(0, TouchPhase::Started, 8.0, 8.0, 100);
    let _ = panel
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("touch start");
    panel.on_touch(0, TouchPhase::Ended, 8.0, 8.0, 130);
    let _ = panel
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("touch end");
}

#[test]
fn start_menu_blur_rect_tracks_launcher_card_when_visible_and_clears_when_hidden() {
    let hub = ServiceHub::offline();
    hub.apply_theme_toml("roundness = 1.0\n")
        .expect("rounded theme");
    let snap = hub.snapshot();
    let mut panel = StartMenu::from_snapshot(&snap)
        .into_rune_panel()
        .expect("rune panel");
    let dispatcher = ShellDispatcher::noop();

    panel.set_viewport((1920.0, 1080.0), 1.0);
    assert_eq!(panel.blur_rect(), None);

    panel.set_visible(true);
    let _ = panel.step_frame(0.0, &dispatcher).expect("initial layout");
    let blur = panel
        .blur_rect()
        .expect("visible StartMenu must report card blur_rect");
    assert!(blur.x > 0 && blur.y > 0);
    assert!(blur.width > 0 && blur.width < 1920);
    assert!(blur.height > 0 && blur.height < 1080);
    assert!(blur.corner_radius_px > 0);

    panel.set_visible(false);
    assert_eq!(panel.blur_rect(), None);

    // Re-show before step_frame must not leak stale Rune elements from the previous show.
    panel.set_visible(true);
    assert_eq!(panel.blur_rect(), None);

    let _ = panel
        .step_frame(0.0, &dispatcher)
        .expect("re-layout after re-show");
    let reshown = panel
        .blur_rect()
        .expect("StartMenu must emit blur_rect after step_frame on re-show");
    assert!(reshown.width > 0 && reshown.width < 1920);
    assert!(reshown.height > 0 && reshown.height < 1080);
}

#[test]
fn sync_launcher_redraws_and_updates_last_launched_on_history_record_and_clear() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = kylver_services::ServicePaths::in_dir(tmp.path());
    let app_dir = paths.app_dirs[0].clone();
    std::fs::create_dir_all(&app_dir).expect("mkdir apps");
    std::fs::write(
        app_dir.join("foot.desktop"),
        "[Desktop Entry]\nType=Application\nName=Foot\nExec=foot\n",
    )
    .expect("write foot desktop");

    let hub = ServiceHub::with_paths(paths);
    let _ = hub.refresh_launcher_with_report();
    assert!(hub.record_launcher_activation("foot"));

    let mut state = StartMenuState::from_snapshot(&hub.snapshot());
    state.visible = true;
    state.set_query("foot");
    let initial_ts = state
        .search_rows
        .iter()
        .find(|row| row.row.app_id == "foot")
        .and_then(|row| row.row.last_launched);
    assert!(initial_ts.is_some());

    hub.clear_launcher_history();
    assert!(
        state.apply_context(&context(hub.snapshot(), true)),
        "clearing history must trigger redraw while launcher is open"
    );
    let cleared_ts = state
        .search_rows
        .iter()
        .find(|row| row.row.app_id == "foot")
        .and_then(|row| row.row.last_launched);
    assert_eq!(cleared_ts, None);

    assert!(hub.record_launcher_activation("foot"));
    assert!(
        state.apply_context(&context(hub.snapshot(), true)),
        "recording activation must trigger redraw while launcher is open"
    );
    let recorded_ts = state
        .search_rows
        .iter()
        .find(|row| row.row.app_id == "foot")
        .and_then(|row| row.row.last_launched);
    assert!(recorded_ts.is_some());

    assert!(!state.apply_context(&context(hub.snapshot(), true)));
    let _ = hub.launcher_history().flush_default();
}
