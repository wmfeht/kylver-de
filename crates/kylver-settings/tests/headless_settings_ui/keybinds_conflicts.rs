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
