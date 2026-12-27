// SPDX-License-Identifier: MIT

use super::*;
use kylver_settings::ConfigChange;
use kylver_settings::shortcut_conflicts::{LAYOUT_SWITCH_CONFLICT_ID, layout_switch_conflicts};

fn keybind<'a>(state: &'a SettingsState, id: &str) -> &'a kylver_settings::KeybindEntry {
    state
        .keybinds
        .iter()
        .find(|kb| kb.id == id)
        .unwrap_or_else(|| panic!("missing keybind {id}"))
}

fn open_page_sized(page: SettingsPage, size: (f32, f32)) -> (Arc<InMemorySettingsHost>, Panel) {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let state = SettingsState::new(trait_host, page);
    let rt = CpuPanelRuntime::new(kylver_settings::APP_ID, state, view, size, 1.0)
        .expect("create sized headless panel");
    (host, rt)
}

fn super_space_event() -> KeyEvent {
    KeyEvent {
        key: Key::Text(" ".to_owned()),
        mods: Mods {
            logo: true,
            ..Mods::default()
        },
    }
}

fn assert_visible_in_page_scroll(rt: &Panel, key: &str, ctx: &str) {
    let elements = rt.runtime().elements();
    let find_rect = |target: &str| {
        elements
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some(target))
            .map(|el| el.rect)
            .unwrap_or_else(|| panic!("{ctx}: missing element `{target}`"))
    };
    let viewport = find_rect("settings-page-scroll");
    let item = find_rect(key);
    let eps = 2.0;
    assert!(
        item[1] >= viewport[1] - eps && item[1] + item[3] <= viewport[1] + viewport[3] + eps,
        "{ctx}: `{key}` rect {item:?} must be fully visible inside viewport {viewport:?}"
    );
}

#[test]
fn two_layout_fixture_links_conflicts_across_pages() {
    let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, (760.0, 520.0));
    step_expect_frame(&mut rt, "keybinds two-layout initial 760x520");

    rt.inspect_state(|s| {
        let launcher = keybind(s, "launcher_toggle");
        assert_eq!(launcher.current_chord, "Mod+Space");
        assert_eq!(launcher.conflict_with, vec![LAYOUT_SWITCH_CONFLICT_ID]);
    });
    assert!(
        rt.runtime()
            .find("keybind-conflict-link-launcher_toggle-input-xkb-layout-switch")
            .is_some()
    );

    click_control(
        &mut rt,
        "keybind-conflict-link-launcher_toggle-input-xkb-layout-switch",
        "jump to Input layout switch shortcut",
    );
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Input);
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(&mut rt, "input layout switch conflict strip");
    assert_visible_in_page_scroll(
        &rt,
        "input-layout-switch-conflict-launcher_toggle",
        "input conflict link visible",
    );

    click_control(
        &mut rt,
        "input-layout-switch-conflict-launcher_toggle",
        "jump back to Toggle Launcher",
    );
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Keybinds);
}

#[test]
fn single_layout_hides_picker_explains_saved_shortcut_and_clears_conflict() {
    let (host, mut rt) = open_page_sized(SettingsPage::Input, (760.0, 520.0));
    let mut one_layout = host.load_input_config().config;
    one_layout.keyboard.layout = "us".to_owned();
    one_layout.keyboard.variant.clear();
    host.save_input_config(&one_layout)
        .expect("save single-layout config");

    let _ = rt.update_state(|state, _| {
        state.reload_for_change(ConfigChange::Input);
        true
    });
    rt.inspect_state(|s| {
        assert!(keybind(s, "launcher_toggle").conflict_with.is_empty());
    });
    step_expect_frame(&mut rt, "input single layout saved shortcut inactive");
    assert!(
        rt.runtime()
            .find("input-xkb-layout-switch-inactive-badge")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("settings-choice-input-xkb-layout-switch-toggle")
            .is_none()
    );

    click_control(
        &mut rt,
        "input-xkb-layout-switch-clear",
        "clear inactive saved layout switch shortcut",
    );
    step_expect_frame(&mut rt, "input single layout shortcut cleared");
    assert!(
        rt.runtime()
            .find("settings-row-input-xkb-layout-switch")
            .is_none()
    );
    assert_eq!(host.load_input_config().config.keyboard.options, "");
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("layout switch".to_owned());
        true
    });
    assert!(!rt.inspect_state(|s| s.page_matches_search(SettingsPage::Input)));
}

#[test]
fn keybinds_category_and_lockscreen_jumps_scroll_targets_into_view() {
    let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, (760.0, 520.0));
    step_expect_frame(&mut rt, "keybinds compact initial 760x520");

    for (jump_key, target_key) in [
        (
            "keybinds-jump-lockscreen-keys",
            "settings-row-keybinds-lockscreen-hardware-keys",
        ),
        ("keybinds-jump-workflows", "keybinds-section-workflows"),
        ("keybinds-jump-shell-apps", "keybinds-section-shell-apps"),
    ] {
        click_control(&mut rt, jump_key, &format!("jump via {jump_key}"));
        rt.runtime_mut().settle_all();
        rt.mark_dirty();
        step_expect_frame(&mut rt, &format!("settled after {jump_key}"));
        assert_visible_in_page_scroll(&rt, target_key, jump_key);
    }
}

#[test]
fn keybinds_shortcut_capture_search_filters_and_clears() {
    let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, (760.0, 520.0));
    step_expect_frame(&mut rt, "keybinds initial");

    let super_space = super_space_event();
    let _ = rt.update_state(|state, tx| {
        state.start_recording_keybind_search();
        assert!(state.is_recording_shortcut());
        assert!(state.handle_key(&KeyEvent::from(Key::Escape), tx));
        assert!(!state.is_recording_shortcut());
        state.start_recording_keybind_search();
        assert!(state.handle_key(&super_space, tx));
        true
    });
    assert_eq!(
        rt.inspect_state(|s| s.keybind_search_state().chord.clone()),
        Some("Mod+Space".to_owned())
    );
    step_expect_frame(&mut rt, "keybinds filtered by Mod+Space");
    assert!(rt.runtime().find("settings-row-launcher_toggle").is_some());
    assert!(
        rt.runtime()
            .find("settings-row-keybinds-layout-switch-row")
            .is_some()
    );
    assert!(rt.runtime().find("settings-row-terminal_open").is_none());

    click_control(
        &mut rt,
        "keybinds-search-capture-clear",
        "clear chord filter",
    );
    step_expect_frame(&mut rt, "keybinds chord filter cleared");
    assert!(rt.runtime().find("settings-row-terminal_open").is_some());
}

#[test]
fn keybinds_changed_and_conflicting_filters_update_after_resolution_reload() {
    let (host, mut rt) = open_page_sized(SettingsPage::Keybinds, (760.0, 520.0));
    step_expect_frame(&mut rt, "keybinds initial");

    click_control(&mut rt, "keybinds-filter-2", "filter Conflicting");
    step_expect_frame(&mut rt, "keybinds conflicting filter");
    assert!(rt.runtime().find("settings-row-launcher_toggle").is_some());
    assert!(rt.runtime().find("settings-row-terminal_open").is_none());

    click_control(&mut rt, "keybinds-filter-1", "filter Changed");
    step_expect_frame(&mut rt, "keybinds changed filter empty");
    assert!(
        rt.runtime()
            .find("settings-row-keybinds-empty-filters")
            .is_some()
    );

    let _ = rt.update_state(|state, _| {
        state.set_keybind("launcher_toggle", "Mod+D");
        true
    });
    step_expect_frame(&mut rt, "keybinds changed filter after rebind");
    assert!(rt.runtime().find("settings-row-launcher_toggle").is_some());
    rt.inspect_state(|s| {
        assert!(keybind(s, "launcher_toggle").conflict_with.is_empty());
        assert!(layout_switch_conflicts(&s.keybinds, &s.input_config.config.keyboard).is_empty());
    });

    let _ = rt.update_state(|state, _| {
        state.reload_for_change(ConfigChange::Keybinds);
        true
    });
    assert!(
        host.keybinds()
            .iter()
            .find(|kb| kb.id == "launcher_toggle")
            .is_some_and(|kb| kb.current_chord == "Mod+D")
    );
    rt.inspect_state(|s| {
        let launcher = keybind(s, "launcher_toggle");
        assert_eq!(launcher.current_chord, "Mod+D");
        assert!(launcher.conflict_with.is_empty());
        assert!(layout_switch_conflicts(&s.keybinds, &s.input_config.config.keyboard).is_empty());
    });
    let _ = rt.update_state(|state, _| {
        state.navigate_to(SettingsPage::Input);
        true
    });
    step_expect_frame(&mut rt, "input after keybinds resolution reload");
    assert!(
        rt.runtime()
            .find("input-xkb-layout-switch-conflicts")
            .is_none()
    );
    assert!(
        rt.runtime()
            .find("input-layout-switch-conflict-launcher_toggle")
            .is_none()
    );
}

#[test]
fn resolving_two_layout_conflict_from_input_updates_both_pages_after_reload() {
    let (host, mut rt) = open_page_sized(SettingsPage::Input, (760.0, 520.0));
    step_expect_frame(&mut rt, "input two-layout conflict initial");
    assert!(
        rt.runtime()
            .find("input-xkb-layout-switch-conflicts")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("input-layout-switch-conflict-launcher_toggle")
            .is_some()
    );

    click_control(
        &mut rt,
        "settings-choice-input-xkb-layout-switch-toggle",
        "open layout switch shortcut menu",
    );
    click_control(
        &mut rt,
        "settings-choice-input-xkb-layout-switch-opt-1",
        "select Alt + Shift layout switch shortcut",
    );
    let saved = host.load_input_config().config.keyboard;
    assert_eq!(saved.layout, "us,de");
    assert!(saved.options.contains("grp:alt_shift_toggle"));
    assert!(!saved.options.contains("grp:win_space_toggle"));

    let _ = rt.update_state(|state, _| {
        state.reload_for_change(ConfigChange::Input);
        state.reload_for_change(ConfigChange::Keybinds);
        true
    });
    step_expect_frame(&mut rt, "input after layout switch change reload");
    assert!(
        rt.runtime()
            .find("input-xkb-layout-switch-conflicts")
            .is_none()
    );
    assert!(
        rt.runtime()
            .find("input-layout-switch-conflict-launcher_toggle")
            .is_none()
    );

    let _ = rt.update_state(|state, _| {
        state.navigate_to(SettingsPage::Keybinds);
        true
    });
    step_expect_frame(&mut rt, "keybinds after input layout switch reload");
    rt.inspect_state(|s| {
        assert_eq!(s.input_config.config.keyboard.layout, "us,de");
        assert!(keybind(s, "launcher_toggle").conflict_with.is_empty());
        assert!(layout_switch_conflicts(&s.keybinds, &s.input_config.config.keyboard).is_empty());
    });
    assert!(rt.runtime().find("keybinds-layout-switch-card").is_none());
    assert!(
        rt.runtime()
            .find("keybind-conflict-link-launcher_toggle-input-xkb-layout-switch")
            .is_none()
    );
}

#[test]
fn conflicting_filter_hides_non_conflicting_layout_switch_when_chord_captured() {
    let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, (760.0, 520.0));
    let _ = rt.update_state(|state, tx| {
        state.set_keybind("launcher_toggle", "Mod+D");
        state.set_keybind_filter(kylver_settings::KeybindFilter::Conflicting);
        state.start_recording_keybind_search();
        assert!(state.handle_key(&super_space_event(), tx));
        true
    });
    step_expect_frame(&mut rt, "conflicting filter with Mod+Space after resolve");
    assert!(rt.runtime().find("keybinds-layout-switch-card").is_none());
    assert!(
        rt.runtime()
            .find("settings-row-keybinds-layout-switch-row")
            .is_none()
    );
    assert!(
        rt.runtime()
            .find("settings-row-keybinds-empty-filters")
            .is_some()
    );
}

#[test]
fn changed_filter_count_includes_overridden_static_settings() {
    let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, (760.0, 520.0));
    let changed_pill_label = |rt: &Panel| {
        rt.runtime()
            .elements()
            .into_iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some("keybinds-filter-1"))
            .and_then(|el| el.label)
            .expect("changed filter pill label")
    };
    step_expect_frame(&mut rt, "keybinds initial changed count");
    assert_eq!(changed_pill_label(&rt), "Changed (0)");

    let _ = rt.update_state(|state, _| {
        state.set_resize_step_px(48);
        state.set_lockscreen_audio_keys_allowed(false);
        state.set_universal_copy_paste_enabled(true);
        if let Some(wf) = state
            .luau_configs
            .iter_mut()
            .find(|cfg| cfg.id == "kylver.keybinds")
        {
            wf.is_user_override = true;
        }
        state.set_keybind_filter(kylver_settings::KeybindFilter::Changed);
        true
    });
    step_expect_frame(&mut rt, "keybinds changed static settings");
    assert_eq!(changed_pill_label(&rt), "Changed (4)");
    assert!(
        rt.runtime()
            .find("settings-row-keybinds-resize-step")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("settings-row-keybinds-lockscreen-hardware-keys")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("settings-row-keybinds-universal-copy-paste")
            .is_some()
    );
    assert!(
        rt.runtime()
            .find("settings-row-keybinds-workflow-script")
            .is_some()
    );
}

fn keybinds_page_view(state: &SettingsState, _cx: &mut rune::Cx<SettingsState>) -> rune::El {
    let content = pages::keybinds::build(state);
    rune::col().w_full().h_full().children(content)
}

#[test]
fn keybinds_text_search_normalizes_super_and_mod_chords() {
    let (_host, mut state_rt) = open_page_sized(SettingsPage::Keybinds, (760.0, 520.0));
    let state =
        state_rt.inspect_state(|s| SettingsState::new(Arc::clone(&s.host), SettingsPage::Keybinds));
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        keybinds_page_view,
        (760.0, 520.0),
        1.0,
    )
    .expect("create keybinds page runtime");
    for needle in ["Super+Space", "Super + Space", "Mod + Space"] {
        let _ = rt.update_state(|state, _| {
            state.search_query.replace_text(needle.to_owned());
            true
        });
        step_expect_frame(&mut rt, &format!("keybinds search {needle}"));
        assert!(
            rt.runtime().find("settings-row-launcher_toggle").is_some(),
            "query `{needle}` must match Toggle Launcher (Mod+Space)"
        );
        assert!(
            rt.runtime()
                .find("settings-row-keybinds-layout-switch-row")
                .is_some(),
            "query `{needle}` must match Layout Switch Shortcut card"
        );
        assert!(
            rt.runtime().find("settings-row-terminal_open").is_none(),
            "query `{needle}` must hide unrelated Terminal binding"
        );
    }
}

#[test]
fn enabled_alias_collision_links_and_clears_after_override_reload() {
    let (host, mut rt) = open_page(SettingsPage::Keybinds);
    let _ = rt.update_state(|state, _| {
        state.set_keybind("launcher_toggle", "Super+U");
        true
    });
    rt.inspect_state(|s| {
        assert_eq!(
            keybind(s, "launcher_toggle").conflict_with,
            vec!["workspace_up"]
        );
        assert_eq!(
            keybind(s, "workspace_up").conflict_with,
            vec!["launcher_toggle"]
        );
    });
    step_expect_frame(&mut rt, "alias collision strip");
    assert!(
        rt.runtime()
            .find("keybind-conflict-link-launcher_toggle-workspace_up")
            .is_some()
    );

    host.set_keybind("workspace_up", "Mod+K")
        .expect("override workspace_up");
    let _ = rt.update_state(|state, _| {
        state.reload_for_change(ConfigChange::Keybinds);
        true
    });
    rt.inspect_state(|s| {
        assert!(keybind(s, "launcher_toggle").conflict_with.is_empty());
        assert!(keybind(s, "workspace_up").conflict_with.is_empty());
    });
}

struct JumpCheck {
    jump: &'static str,
    heading: &'static str,
    row: String,
    focus: String,
}

impl JumpCheck {
    fn static_target(
        jump: &'static str,
        heading: &'static str,
        row: &'static str,
        focus: &'static str,
    ) -> Self {
        Self {
            jump,
            heading,
            row: row.to_owned(),
            focus: focus.to_owned(),
        }
    }

    fn category_first(rt: &mut Panel, category: kylver_luau::KeybindCategory) -> Self {
        let (jump, heading) = category_keys(category);
        let id = first_entry_for_category(rt, category);
        Self {
            jump,
            heading,
            row: format!("settings-row-{id}"),
            focus: format!("keybind-capture-{id}"),
        }
    }
}

fn category_keys(c: kylver_luau::KeybindCategory) -> (&'static str, &'static str) {
    use kylver_luau::KeybindCategory as K;
    match c {
        K::ShellApps => ("keybinds-jump-shell-apps", "keybinds-section-shell-apps"),
        K::WindowsLayout => (
            "keybinds-jump-windows-layout",
            "keybinds-section-windows-layout",
        ),
        K::WorkspacesSession => (
            "keybinds-jump-workspaces-session",
            "keybinds-section-workspaces-session",
        ),
        K::HardwareMedia => (
            "keybinds-jump-hardware-media",
            "keybinds-section-hardware-media",
        ),
        K::SystemOverlays => (
            "keybinds-jump-system-overlays",
            "keybinds-section-system-overlays",
        ),
    }
}

fn find_el<'a>(elements: &'a [rune::ElementInfo], key: &str) -> &'a rune::ElementInfo {
    elements
        .iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
}

fn find_rect_in(rt: &Panel, key: &str) -> [f32; 4] {
    find_el(&rt.runtime().elements(), key).rect
}

fn find_radius(rt: &Panel, key: &str) -> f32 {
    find_el(&rt.runtime().elements(), key).radius
}

fn find_checked(rt: &mut Panel, key: &str) -> bool {
    rt.inspect_state(|s| s.keybind_search_state().active_jump == Some(key))
}

fn focused_el_key(rt: &Panel) -> Option<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.focused)
        .and_then(|el| el.key)
}

fn row_texts(rt: &Panel, id: &str) -> Vec<String> {
    let elements = rt.runtime().elements();
    let row_key = format!("settings-row-{id}");
    let row_path = elements
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(row_key.as_str()))
        .map(|e| e.path.clone())
        .unwrap_or_else(|| panic!("missing rendered row {row_key}"));
    let prefix = format!("{row_path}/");
    elements
        .iter()
        .filter(|e| !e.exiting && e.path.starts_with(&prefix))
        .filter_map(|e| e.text.clone())
        .collect()
}

fn settle_keybinds(rt: &mut Panel, ctx: &str) {
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(rt, ctx);
}

fn first_entry_for_category(rt: &mut Panel, category: kylver_luau::KeybindCategory) -> String {
    rt.inspect_state(|s| {
        s.keybinds
            .iter()
            .find(|kb| kb.category == category)
            .map(|kb| kb.id.clone())
            .unwrap_or_else(|| panic!("missing keybind in category {category:?}"))
    })
}

fn assert_jump_reveals(rt: &mut Panel, check: &JumpCheck, ctx: &str) {
    let toolbar = find_rect_in(rt, "keybinds-toolbar-bar");
    let viewport = find_rect_in(rt, "settings-page-scroll");
    assert!(
        viewport[1] >= toolbar[1] + toolbar[3] - 2.0,
        "{ctx}: viewport {viewport:?} must start clear of pinned toolbar {toolbar:?}"
    );
    assert_visible_in_page_scroll(rt, check.heading, &format!("{ctx} heading"));
    assert_visible_in_page_scroll(rt, &check.row, &format!("{ctx} first row"));
    assert_visible_in_page_scroll(rt, &check.focus, &format!("{ctx} focus target"));
    assert!(
        find_checked(rt, check.jump),
        "{ctx}: active jump `{}` must be marked active",
        check.jump
    );
    assert_eq!(
        focused_el_key(rt).as_deref(),
        Some(check.focus.as_str()),
        "{ctx}: focus must land on `{}`",
        check.focus
    );
}

fn click_and_check_jump(rt: &mut Panel, check: &JumpCheck, ctx: &str) {
    click_control(rt, check.jump, ctx);
    settle_keybinds(rt, ctx);
    assert_jump_reveals(rt, check, ctx);
}

fn workflows_jump() -> JumpCheck {
    JumpCheck::static_target(
        "keybinds-jump-workflows",
        "keybinds-section-workflows",
        "settings-row-keybinds-workflow-script",
        "keybinds-open-luau",
    )
}

fn all_bidirectional_jumps(rt: &mut Panel) -> Vec<JumpCheck> {
    use kylver_luau::KeybindCategory as K;
    let lock = JumpCheck::static_target(
        "keybinds-jump-lockscreen-keys",
        "settings-row-keybinds-lockscreen-hardware-keys",
        "settings-row-keybinds-lockscreen-hardware-keys",
        "keybinds-open-power-lock",
    );
    vec![
        workflows_jump(),
        JumpCheck::category_first(rt, K::HardwareMedia),
        JumpCheck::category_first(rt, K::WorkspacesSession),
        JumpCheck::category_first(rt, K::SystemOverlays),
        lock,
        JumpCheck::category_first(rt, K::ShellApps),
        workflows_jump(),
    ]
}

fn assert_desktop_toolbar_alignment(rt: &Panel) {
    let elements = rt.runtime().elements();
    let filter_btn = find_el(&elements, "keybinds-filter-0");
    let all_label = elements
        .iter()
        .find(|e| {
            !e.exiting
                && e.path.starts_with(&format!("{}/", filter_btn.path))
                && e.text.as_deref() == Some("All")
        })
        .expect("missing All label");
    let card = find_el(&elements, "keybinds-card-shell-apps");
    let card_title = elements
        .iter()
        .find(|e| !e.exiting && e.path.starts_with(&format!("{}/", card.path)) && e.text.is_some())
        .expect("missing Shell & Apps row title");
    let find_btn = find_el(&elements, "keybinds-search-capture").rect;
    let shell = JumpView::read(&elements, JumpBtn::ShellApps);
    shell.assert_inactive();
    let [win, ws, sys, lock, wf] = [
        "keybinds-jump-windows-layout",
        "keybinds-jump-workspaces-session",
        "keybinds-jump-system-overlays",
        "keybinds-jump-lockscreen-keys",
        "keybinds-jump-workflows",
    ]
    .map(|k| find_el(&elements, k).rect);
    let card_right = card.rect[0] + card.rect[2];
    let find_right = find_btn[0] + find_btn[2];
    assert!(
        (card_right - find_right).abs() <= 2.0,
        "Find by shortcut right {find_right} != card right {card_right}"
    );
    assert!(
        (shell.btn.rect[0] - (filter_btn.rect[0] - 3.0)).abs() <= 4.0,
        "Shell & Apps left {:?} != filter strip {:?}",
        shell.btn.rect,
        filter_btn.rect
    );
    assert!(
        (shell.label.rect[0] - all_label.rect[0]).abs() <= 5.0
            && (shell.label.rect[0] - card_title.rect[0]).abs() <= 8.0,
        "Shell & Apps label x {} misaligned with All {} / card title {}",
        shell.label.rect[0],
        all_label.rect[0],
        card_title.rect[0]
    );
    for (upper, lower) in [(shell.btn.rect, sys), (win, lock), (ws, wf)] {
        assert!((upper[0] - lower[0]).abs() <= 1.0 && lower[1] > upper[1] + upper[3]);
    }
}

fn child_keys_of(rt: &Panel, parent_key: &str) -> Vec<(Option<String>, Option<String>)> {
    let elements = rt.runtime().elements();
    let parent_path = elements
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(parent_key))
        .map(|e| e.path.clone())
        .unwrap_or_else(|| panic!("missing element `{parent_key}`"));
    let prefix = format!("{parent_path}/");
    elements
        .iter()
        .filter(|e| !e.exiting && e.path.starts_with(&prefix))
        .filter(|e| !e.path[prefix.len()..].contains('/'))
        .map(|e| (e.key.clone(), e.text.clone()))
        .collect()
}

const JUMP_PAD_X: f32 = 10.0;
const JUMP_CHECK_GAP: f32 = 6.0;

#[derive(Clone, Copy)]
enum JumpBtn {
    Workflows,
    ShellApps,
}

impl JumpBtn {
    fn key(self) -> &'static str {
        match self {
            Self::Workflows => "keybinds-jump-workflows",
            Self::ShellApps => "keybinds-jump-shell-apps",
        }
    }
}

struct JumpView<'a> {
    btn: &'a rune::ElementInfo,
    label: &'a rune::ElementInfo,
    check: Option<&'a rune::ElementInfo>,
}

impl<'a> JumpView<'a> {
    fn read(elements: &'a [rune::ElementInfo], target: JumpBtn) -> Self {
        let btn = find_el(elements, target.key());
        let prefix = format!("{}/", btn.path);
        let child = |key| {
            elements
                .iter()
                .find(|e| e.path.starts_with(&prefix) && e.key.as_deref() == Some(key))
        };
        let label = child("label")
            .filter(|e| !e.exiting)
            .unwrap_or_else(|| panic!("missing label under `{}`", target.key()));
        Self {
            btn,
            label,
            check: child("check"),
        }
    }

    fn assert_inactive(&self) {
        assert!(self.check.is_none(), "inactive jump button must omit check");
        let expected_x = self.btn.rect[0] + JUMP_PAD_X;
        assert!(
            (self.label.rect[0] - expected_x).abs() <= 0.5,
            "inactive label x {} != btn.x + {JUMP_PAD_X} ({expected_x})",
            self.label.rect[0]
        );
    }

    fn assert_active(&self, size: [f32; 2], colors: (rune::Color, rune::Color), frame: usize) {
        let check = self
            .check
            .filter(|e| !e.exiting)
            .unwrap_or_else(|| panic!("frame {frame}: active jump button missing check"));
        let check_right = check.rect[0] + check.rect[2];
        assert!(
            (self.btn.rect[2] - size[0]).abs() <= 0.01
                && (self.btn.rect[3] - size[1]).abs() <= 0.01,
            "frame {frame}: size {:?} -> {:?}",
            size,
            self.btn.rect
        );
        assert!(
            check_right <= self.label.rect[0]
                && check_right + JUMP_CHECK_GAP <= self.label.rect[0] + 0.5
                && check.opacity >= 0.99,
            "frame {frame}: check {check_right} (opacity {}) vs label {}",
            check.opacity,
            self.label.rect[0]
        );
        assert!(
            colors_close(self.btn.fill, colors.0)
                && self
                    .btn
                    .border_color
                    .is_some_and(|c| colors_close(c, colors.1)),
            "frame {frame}: fill {:?} / border {:?} did not snap",
            self.btn.fill,
            self.btn.border_color
        );
    }
}

fn step_animation_frame(rt: &mut Panel) {
    let glass = rt.inspect_state(|s| s.glass_spec());
    if let Some(meta) = rt.step_frame(0.016, glass).expect("animation frame") {
        rt.on_frame_done(meta.slot_idx, meta.frame_seq);
    }
}

fn colors_close(a: rune::Color, b: rune::Color) -> bool {
    (a.r - b.r).abs() <= 0.01
        && (a.g - b.g).abs() <= 0.01
        && (a.b - b.b).abs() <= 0.01
        && (a.a - b.a).abs() <= 0.01
}

fn verify_active_snap(rt: &mut Panel, active: JumpBtn, prev: Option<JumpBtn>) {
    let colors = rt.inspect_state(|s| {
        (
            s.look.kit.alpha(s.look.kit.c.bg_accent, 0.18),
            s.look.border_accent,
        )
    });
    let initial = rt.runtime().elements();
    let r = JumpView::read(&initial, active).btn.rect;
    let size = [r[2], r[3]];
    for frame in 1..=8 {
        if frame > 1 {
            step_animation_frame(rt);
        }
        if !matches!(frame, 1 | 2 | 4 | 6 | 8) {
            continue;
        }
        let elements = rt.runtime().elements();
        JumpView::read(&elements, active).assert_active(size, colors, frame);
        if let Some(p) = prev {
            JumpView::read(&elements, p).assert_inactive();
        }
    }
}

#[test]
fn keybinds_jump_active_state_snaps_without_overlap_or_shift() {
    for (label, size) in [("desktop", (1440.0, 900.0)), ("compact", (760.0, 520.0))] {
        let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, size);
        settle_keybinds(&mut rt, &format!("{label} initial"));
        let elements = rt.runtime().elements();
        let wf = JumpView::read(&elements, JumpBtn::Workflows);
        wf.assert_inactive();
        let (wf_w, wf_lx) = (wf.btn.rect[2], wf.label.rect[0]);
        JumpView::read(&elements, JumpBtn::ShellApps).assert_inactive();

        click_control(&mut rt, JumpBtn::Workflows.key(), label);
        verify_active_snap(&mut rt, JumpBtn::Workflows, None);

        click_control(&mut rt, JumpBtn::ShellApps.key(), label);
        verify_active_snap(&mut rt, JumpBtn::ShellApps, Some(JumpBtn::Workflows));

        let after = rt.runtime().elements();
        let wf_after = JumpView::read(&after, JumpBtn::Workflows);
        wf_after.assert_inactive();
        assert!(
            (wf_after.btn.rect[2] - wf_w).abs() <= 0.01
                && (wf_after.label.rect[0] - wf_lx).abs() <= 0.01,
            "{label}: previous jump button did not snap back"
        );
    }
}

#[test]
fn keybinds_jumps_reveal_heading_and_first_action_across_widths() {
    for (label, size) in [("desktop", (1440.0, 900.0)), ("compact", (760.0, 520.0))] {
        let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, size);
        settle_keybinds(&mut rt, &format!("{label} initial"));
        if label == "desktop" {
            assert_desktop_toolbar_alignment(&rt);
        }
        assert_eq!(
            child_keys_of(&rt, JumpBtn::Workflows.key()),
            vec![(Some("label".to_owned()), Some("Workflows".to_owned()))],
            "{label}: inactive jump button must omit check and key its label"
        );
        let steps = all_bidirectional_jumps(&mut rt);
        for (idx, check) in steps.iter().enumerate() {
            click_and_check_jump(
                &mut rt,
                check,
                &format!("{label} step {idx} {}", check.jump),
            );
        }
        assert_eq!(
            child_keys_of(&rt, JumpBtn::Workflows.key()),
            vec![
                (Some("check".to_owned()), None),
                (Some("label".to_owned()), Some("Workflows".to_owned())),
            ],
            "{label}: active jump button must mount check before label"
        );
        assert_eq!(
            child_keys_of(&rt, JumpBtn::ShellApps.key()),
            vec![(Some("label".to_owned()), Some("Shell & Apps".to_owned()))],
            "{label}: previous jump button must drop check when inactive"
        );
        assert!(
            !find_checked(&mut rt, JumpBtn::ShellApps.key()),
            "{label}: previous jump button must clear checked state"
        );
    }
}

fn press_focused_enter(rt: &mut Panel, key: &str, ctx: &str) {
    let target = key.to_owned();
    let _ = rt.update_state(|_, tx| {
        tx.focus(target, true);
        true
    });
    settle_keybinds(rt, &format!("{ctx} focus"));
    rt.runtime_mut().key(KeyEvent::from(Key::Enter));
    settle_keybinds(rt, ctx);
}

#[test]
fn keybinds_keyboard_jump_and_bidirectional_navigation_preserve_focus() {
    use kylver_luau::KeybindCategory;

    let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, (1440.0, 900.0));
    settle_keybinds(&mut rt, "keyboard jumps initial");
    let steps = [
        workflows_jump(),
        JumpCheck::category_first(&mut rt, KeybindCategory::ShellApps),
        JumpCheck::category_first(&mut rt, KeybindCategory::HardwareMedia),
        workflows_jump(),
    ];
    for (idx, check) in steps.iter().enumerate() {
        let ctx = format!("kbd step {idx} {}", check.jump);
        press_focused_enter(&mut rt, check.jump, &ctx);
        assert_jump_reveals(&mut rt, check, &ctx);
    }
}

#[test]
fn keybinds_empty_states_under_changed_and_conflicting_filters() {
    let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, (1440.0, 900.0));
    settle_keybinds(&mut rt, "filters initial");

    click_control(&mut rt, "keybinds-filter-1", "open empty Changed filter");
    settle_keybinds(&mut rt, "empty Changed filter");
    assert!(rt.runtime().find("keybinds-category-jumps").is_none());
    assert!(
        row_texts(&rt, "keybinds-empty-filters")
            .iter()
            .any(|t| t.contains("No changed shortcuts"))
    );

    click_control(&mut rt, "keybinds-filter-2", "open Conflicting filter");
    settle_keybinds(&mut rt, "Conflicting filter with layout switch");
    assert!(rt.runtime().find("keybinds-jump-workflows").is_none());
    let conflict_check = JumpCheck::static_target(
        "keybinds-jump-shell-apps",
        "keybinds-section-shell-apps",
        "settings-row-launcher_toggle",
        "keybind-capture-launcher_toggle",
    );
    click_and_check_jump(&mut rt, &conflict_check, "conflicting shell jump");

    let _ = rt.update_state(|s, _| {
        s.set_keybind("launcher_toggle", "Mod+D");
        true
    });
    settle_keybinds(&mut rt, "empty Conflicting filter after resolve");
    assert!(rt.runtime().find("keybinds-category-jumps").is_none());
    assert!(
        row_texts(&rt, "keybinds-empty-filters")
            .iter()
            .any(|t| t.contains("No conflicting shortcuts"))
    );
}

fn assert_jump_state_cleared(rt: &mut Panel, ctx: &str) {
    assert!(
        rt.inspect_state(|s| s.keybind_search_state().active_jump.is_none()),
        "{ctx} must clear stale active_jump"
    );
    assert!(
        rt.inspect_state(|s| s.revealed_row_key().is_none()),
        "{ctx} must clear stale revealed_row_key"
    );
}

#[test]
fn keybinds_changed_filter_jumps_reveal_static_rows_and_clear_active_jump() {
    let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.set_resize_step_px(48);
        s.set_lockscreen_audio_keys_allowed(false);
        s.set_universal_copy_paste_enabled(true);
        if let Some(wf) = s
            .luau_configs
            .iter_mut()
            .find(|cfg| cfg.id == "kylver.keybinds")
        {
            wf.is_user_override = true;
        }
        s.set_keybind_filter(kylver_settings::KeybindFilter::Changed);
        true
    });
    settle_keybinds(&mut rt, "populated Changed filter");
    let checks = [
        (workflows_jump(), "changed workflows jump"),
        (
            JumpCheck::static_target(
                "keybinds-jump-hardware-media",
                "keybinds-section-hardware-media",
                "settings-row-keybinds-lockscreen-hardware-keys",
                "keybinds-open-power-lock",
            ),
            "changed media static jump",
        ),
        (
            JumpCheck::static_target(
                "keybinds-jump-system-overlays",
                "keybinds-section-system-overlays",
                "settings-row-keybinds-universal-copy-paste",
                "settings-switch-keybinds-universal-copy-paste",
            ),
            "changed system static jump",
        ),
    ];
    for (check, ctx) in &checks {
        click_and_check_jump(&mut rt, check, ctx);
    }
    assert_eq!(
        rt.inspect_state(|s| s.revealed_row_key().map(str::to_owned)),
        Some("settings-row-keybinds-universal-copy-paste".to_owned()),
        "jumping must reveal the target static row"
    );
    let _ = rt.update_state(|s, _| {
        s.set_keybind_filter(kylver_settings::KeybindFilter::All);
        true
    });
    assert_jump_state_cleared(&mut rt, "switching filters");

    click_and_check_jump(&mut rt, &workflows_jump(), "workflows jump before chord");
    let _ = rt.update_state(|s, _| {
        s.set_keybind_search_chord(Some("Mod+Space".to_owned()));
        true
    });
    assert_jump_state_cleared(&mut rt, "setting search chord");

    let _ = rt.update_state(|s, _| {
        s.set_keybind_search_chord(None);
        true
    });
    settle_keybinds(&mut rt, "chord cleared before clear_keybind_filters");
    click_and_check_jump(&mut rt, &workflows_jump(), "workflows jump before clear");
    let _ = rt.update_state(|s, _| {
        s.clear_keybind_filters();
        true
    });
    assert_jump_state_cleared(&mut rt, "clearing filters");
}

#[test]
fn keybinds_square_and_rounded_modes_respect_look_radii() {
    for (mode, roundness, sans, mono) in [
        ("rounded-inter", 1.0_f32, "Inter", "JetBrainsMono Nerd Font"),
        (
            "square-firacode",
            0.0_f32,
            "FiraCode Nerd Font",
            "FiraCode Nerd Font",
        ),
    ] {
        let (_host, mut rt) = open_page_sized(SettingsPage::Keybinds, (1440.0, 900.0));
        let _ = rt.update_state(|state, _| {
            state.patch_theme(ThemeOverride {
                roundness: Some(roundness),
                typography: Some(kylver_tokens::TypeOverride {
                    sans: Some(sans.to_owned()),
                    mono: Some(mono.to_owned()),
                    base_size: None,
                }),
                ..ThemeOverride::default()
            });
            true
        });
        settle_keybinds(&mut rt, mode);
        let (r6, r8, r10) =
            rt.inspect_state(|s| (s.look.round(6.0), s.look.round(8.0), s.look.round(10.0)));
        if roundness == 0.0 {
            assert_eq!((r6, r8, r10), (0.0, 0.0, 0.0), "{mode}: radii must be 0.0");
        } else {
            assert!(
                r6 > 0.0 && r8 > 0.0 && r10 > 0.0,
                "{mode}: radii must be > 0"
            );
        }
        click_and_check_jump(
            &mut rt,
            &workflows_jump(),
            &format!("{mode} workflows jump"),
        );
        for key in [
            "keybinds-jump-workflows",
            "keybinds-search-capture",
            "keybinds-open-luau",
            "keybinds-card-workflows",
        ] {
            let radius = find_radius(&rt, key);
            if roundness == 0.0 {
                assert_eq!(radius, 0.0, "{mode}: `{key}` must render square (radius 0)");
            } else {
                assert!(
                    radius > 0.0,
                    "{mode}: `{key}` must render rounded (radius > 0)"
                );
            }
        }
    }
}
