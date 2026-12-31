// SPDX-License-Identifier: MIT

use kylver_services::launcher::{
    AppColorPreset, AppColorValue, AppOverride, AppOverrideStore, PinEntry, PinStore,
};

use super::*;
use crate::start_menu::state::{AppOverrideResultPayload, CustomizeInputField};

fn strata_launcher() -> LauncherSnapshot {
    let apps = vec![
        sample_app("strata", "Strata", "strata --open", &["files", "browser"]),
        sample_app("foot", "Foot Terminal", "foot", &["terminal"]),
        sample_app("btop", "Btop Monitor", "btop", &["monitor"]),
    ];
    let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
    let pins = PinStore::from_entries(vec![PinEntry::Item {
        id: "apps.foot".to_owned(),
        label: Some("Legacy Shell".to_owned()),
    }]);
    let mut snapshot = LauncherSnapshot {
        apps,
        open_windows: vec![OpenWindowEntry {
            window_id: 99,
            app_id: "strata".to_owned(),
            title: "Strata Window".to_owned(),
            workspace_id: 1,
            focused: true,
            floating: false,
            fullscreen: false,
            icon_name: None,
            icon_path: None,
        }],
        recent_files: vec![RecentFile {
            path: PathBuf::from("/tmp/readme.md"),
            name: "readme.md".to_owned(),
            parent_display: "/tmp".to_owned(),
            is_dir: false,
            modified_unix: 100,
            relative_time: "just now".to_owned(),
        }],
        pins,
        menu_tree,
        ..LauncherSnapshot::default()
    };
    snapshot.apply_app_overrides();
    snapshot
}

pub(super) fn new_menu() -> MenuPanel {
    MenuPanel::visible(StartMenuState::new(
        KylverLook::default(),
        strata_launcher(),
        LauncherConfig::default(),
    ))
}

fn has_key(menu: &MenuPanel, key: &str) -> bool {
    menu.panel.cpu_runtime().runtime().find(key).is_some()
}

#[test]
fn customize_offered_only_for_apps_across_views() {
    let mut menu = new_menu();

    // Pinned app on shelf offers Customize… alongside Unpin.
    menu.update(|s| {
        s.open_context_menu(ContextMenuState {
            item_id: "apps.foot".to_owned(),
            label: "Legacy Shell".to_owned(),
            is_container: false,
            origin: ContextMenuOrigin::PinnedTile { index: 0 },
            point: PointerPress { x: 200.0, y: 120.0 },
        });
    });
    menu.frame(0.0);
    assert!(has_key(&menu, "ctx-customize"));
    assert!(has_key(&menu, "ctx-unpin"));

    // Window row does NOT offer Customize…
    menu.update(|s| {
        s.close_context_menu();
        s.set_query("Strata Window");
        s.open_context_menu(ContextMenuState {
            item_id: "window.99".to_owned(),
            label: "Strata Window".to_owned(),
            is_container: false,
            origin: ContextMenuOrigin::MenuItem,
            point: PointerPress { x: 200.0, y: 120.0 },
        });
    });
    menu.frame(0.0);
    assert!(!has_key(&menu, "ctx-customize"));

    // Folder, session action, recent file, and window cannot open Customize.
    menu.update(|s| {
        s.close_context_menu();
        s.set_query("");
        for non_app in ["apps", "session.lock", "recent./tmp/readme.md", "window.99"] {
            assert!(
                !s.open_customize_for_app(non_app, None),
                "{non_app} is not an app"
            );
        }
    });
}

fn projects_override_store() -> AppOverrideStore {
    let mut overrides = AppOverrideStore::new();
    overrides.set(
        "strata",
        AppOverride {
            display_name: Some("Projects".to_owned()),
            icon: Some("git-branch".to_owned()),
            color: Some("gold".to_owned()),
        },
    );
    overrides
}

fn assert_projects_search_and_pin(s: &mut StartMenuState) {
    assert!(!s.is_customize_open());
    assert_eq!(s.query.text, "Strata");
    let strata_row = s
        .search_rows
        .iter()
        .find(|r| r.row.item_id == "apps.strata")
        .expect("strata still found");
    assert_eq!(strata_row.row.label, "Projects");
    assert!(strata_row.row.match_ranges.is_empty());
    assert!(strata_row.row.detail.contains("Matches \"Strata\""));

    s.set_query("prj");
    let prj_row = s
        .search_rows
        .iter()
        .find(|r| r.row.item_id == "apps.strata")
        .expect("prj finds Projects");
    assert_eq!(prj_row.row.label, "Projects");
    assert!(!prj_row.row.match_ranges.is_empty());

    assert!(s.pin_item("apps.strata"));
    s.set_query("");
    let tile = s
        .pinned_tiles
        .iter()
        .find(|t| t.item_id == "apps.strata")
        .expect("pinned strata tile");
    assert_eq!(
        (
            tile.label.as_str(),
            tile.icon_override.as_deref(),
            tile.color_override.as_deref(),
            tile.shortcut,
        ),
        ("Projects", Some("git-branch"), Some("gold"), Some("2"))
    );
}

#[test]
fn customize_unpinned_app_set_name_icon_color_pin_and_search() {
    let mut menu = new_menu();
    menu.update(|s| {
        s.set_query("Strata");
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("dialog open");
        assert_eq!(d.original_name, "Strata");
        assert_eq!(d.generic_description, "Strata App");
        d.display_name = rune::TextEdit::new("  Projects  ");
        d.select_glyph(kylver_kit::icons::IconName::GitBranch);
        d.select_preset_color(Some(AppColorPreset::Gold));
        assert!(s.commit_customize(None));
    });
    menu.frame(0.0);
    assert!(has_key(&menu, CUSTOMIZE_DIALOG_KEY));
    assert_eq!(
        menu.actions(),
        vec![ShellAction::SetAppOverride {
            desktop_id: "strata".to_owned(),
            override_value: AppOverride {
                display_name: Some("Projects".to_owned()),
                icon: Some("git-branch".to_owned()),
                color: Some("gold".to_owned()),
            },
            generation: 1,
        }]
    );
    let overrides = projects_override_store();
    menu.update(|s| {
        assert!(s.apply_app_override_result(
            &AppOverrideResultPayload {
                ok: true,
                desktop_id: "strata".to_owned(),
                generation: Some(1),
                error: None,
                overrides: Some(overrides),
            },
            None,
        ));
        assert_projects_search_and_pin(s);
    });
    menu.frame(0.0);
}

#[test]
fn clear_is_draft_until_done_cancel_discards_and_failed_save_keeps_draft() {
    let mut menu = new_menu();
    let mut initial = AppOverrideStore::new();
    initial.set(
        "strata",
        AppOverride {
            display_name: Some("Projects".to_owned()),
            icon: Some("emoji:🚀".to_owned()),
            color: Some("#34d399".to_owned()),
        },
    );
    menu.update(|s| {
        s.launcher.app_overrides = initial.clone();
        s.launcher.apply_app_overrides();
        s.rebuild_all();
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("dialog open");
        assert_eq!(d.effective_display_name(), "Projects");
        d.clear_draft();
        assert_eq!(d.effective_display_name(), "Strata");
        assert!(!d.has_any_override());
        // Cancel discards draft; saved appearance remains Projects.
        s.close_customize_discard(None);
        assert_eq!(
            s.launcher
                .menu_tree
                .get("apps.strata")
                .map(|m| m.label.as_str()),
            Some("Projects")
        );

        // Open again, Clear, commit, simulate failed save -> draft stays open & saved stays active.
        assert!(s.open_customize_for_app("apps.strata", None));
        s.customize.as_mut().expect("dialog open").clear_draft();
        assert!(s.commit_customize(None));
        assert_eq!(
            s.take_actions(),
            vec![ShellAction::ClearAppOverride {
                desktop_id: "strata".to_owned(),
                generation: 2,
            }]
        );
        let failed = s.apply_app_override_result(
            &AppOverrideResultPayload {
                ok: false,
                desktop_id: "strata".to_owned(),
                generation: Some(2),
                error: Some("read-only filesystem".to_owned()),
                overrides: None,
            },
            None,
        );
        assert!(failed && s.is_customize_open());
        assert!(matches!(
            s.customize.as_ref().map(|d| &d.save_state),
            Some(CustomizeSaveState::Failed(msg)) if msg.contains("read-only filesystem") && msg.contains("retry")
        ));
        assert_eq!(
            s.launcher
                .menu_tree
                .get("apps.strata")
                .map(|m| m.label.as_str()),
            Some("Projects")
        );
    });
    menu.frame(0.0);
    assert!(has_key(&menu, "startmenu-customize-save-error"));
}

#[test]
fn validates_control_chars_invalid_hex_missing_glyph_and_non_ascii_long_names() {
    let mut menu = new_menu();
    let long_unicode = format!("Café 日本語 {}", "x".repeat(80));
    menu.update(|s| {
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("open");

        // Control chars / embedded newline rejected.
        d.display_name = rune::TextEdit::new("Bad\nName");
        assert!(!s.commit_customize(None));
        assert!(
            s.customize
                .as_ref()
                .expect("dialog open")
                .name_error
                .is_some()
        );

        // Invalid hex rejected while custom color panel open.
        let d = s.customize.as_mut().expect("open");
        d.display_name = rune::TextEdit::new(&long_unicode);
        d.open_custom_color();
        d.hex_input = rune::TextEdit::new("#zzz");
        d.on_hex_changed();
        assert!(d.hex_error.is_some());
        assert!(!s.commit_customize(None));

        // Valid custom hex + unresolvable icon falls back safely without losing name or color.
        let d = s.customize.as_mut().expect("open");
        d.hex_input = rune::TextEdit::new("#12ab34");
        assert!(d.apply_custom_color());
        assert_eq!(d.color, Some(AppColorValue::Custom("#12ab34".to_owned())));
        d.icon = Some("missing-glyph-xyz".to_owned());
        assert!(d.is_icon_unresolvable());
        assert_eq!(d.effective_display_name(), long_unicode);
        // Reset icon only leaves name & color intact.
        d.reset_icon();
        assert!(d.icon.is_none());
        assert_eq!(d.effective_display_name(), long_unicode);
        assert!(d.color.is_some());
    });
    menu.frame(0.0);
    assert!(has_key(&menu, "startmenu-customize-preview-label"));
}

#[test]
fn pin_label_fallback_and_keystroke_isolation_and_focus_return() {
    let mut menu = new_menu();

    // Legacy pin label on foot is shown and searchable; resetting custom name reveals it again.
    menu.update(|s| {
        assert_eq!(s.pinned_tiles[0].label, "Legacy Shell");
        s.set_query("Legacy");
        assert!(s.search_rows.iter().any(|r| r.row.item_id == "apps.foot"));
        assert!(s.open_customize_for_app("apps.foot", None));
        let d = s.customize.as_mut().expect("open");
        assert_eq!(d.pin_label.as_deref(), Some("Legacy Shell"));
        assert_eq!(d.effective_display_name(), "Legacy Shell");
        d.display_name = rune::TextEdit::new("Custom Foot");
        d.reset_name();
        assert_eq!(d.effective_display_name(), "Legacy Shell");
        s.close_customize_discard(None);
    });

    // While dialog is open, Ctrl+1 pin shortcut and Escape do NOT leak into launcher.
    menu.update(|s| {
        s.set_query("Strata");
        assert!(s.open_customize_for_app("apps.strata", None));
    });
    menu.frame(0.0);
    let _ = menu.actions();

    menu.shortcut(
        "1",
        Mods {
            ctrl: true,
            ..Mods::default()
        },
    );
    assert!(menu.state().is_customize_open());
    assert_eq!(menu.state().query.text, "Strata");
    assert!(menu.actions().is_empty());

    // Editing a result so it no longer matches moves focus to the next valid result.
    let mut overrides = AppOverrideStore::new();
    overrides.set(
        "strata",
        AppOverride {
            display_name: Some("Workspace".to_owned()),
            icon: None,
            color: None,
        },
    );
    menu.update(|s| {
        s.set_query("Str");
        assert!(s.open_customize_for_app("apps.strata", None));
        let dialog_gen = s.customize.as_ref().expect("open").generation;
        s.apply_app_override_result(
            &AppOverrideResultPayload {
                ok: true,
                desktop_id: "strata".to_owned(),
                generation: Some(dialog_gen),
                error: None,
                overrides: Some(overrides),
            },
            None,
        );
        assert!(!s.is_customize_open());
        if !s.search_rows.is_empty() {
            assert!(s.search_selected < s.search_rows.len());
        }
    });
}

#[test]
fn editing_shortcuts_reach_text_inputs_while_ctrl_digit_stays_blocked() {
    let mut menu = new_menu();
    menu.update(|s| {
        s.set_query("Strata");
        assert!(s.open_customize_for_app("apps.strata", None));
        s.customize.as_mut().expect("dialog open").display_name = rune::TextEdit::new("Projects");
    });
    menu.frame(0.0);
    let _ = menu.actions();

    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    for key in [
        Key::Text("a".to_owned()),
        Key::Text("c".to_owned()),
        Key::Text("v".to_owned()),
        Key::Text("x".to_owned()),
        Key::Text("z".to_owned()),
        Key::Left,
        Key::Right,
        Key::Backspace,
    ] {
        let mut handled = true;
        let ev = KeyEvent { key, mods: ctrl };
        menu.panel.cpu_runtime_mut().update_state(|s, tx| {
            handled = s.handle_customize_input_key(CustomizeInputField::Name, &ev, tx);
            false
        });
        assert!(!handled, "editing chord {ev:?} must reach TextEdit");
    }

    // End-to-end: Ctrl+A selects the text in the focused display name input.
    menu.click(CUSTOMIZE_NAME_FIELD_KEY, FRAME);
    menu.shortcut("a", ctrl);
    let (anchor, focus, len) = {
        let d = menu.state().customize.as_ref().expect("dialog open");
        (
            d.display_name.anchor,
            d.display_name.focus,
            d.display_name.text.len(),
        )
    };
    assert_eq!((anchor.min(focus), anchor.max(focus)), (0, len));

    // Ctrl+1 still never leaks to launcher pin shortcuts while input is focused.
    menu.shortcut("1", ctrl);
    assert!(menu.state().is_customize_open());
    assert_eq!(menu.state().query.text, "Strata");
    assert!(menu.actions().is_empty());
}

#[test]
fn enter_inside_emoji_picker_selects_or_consumes_without_committing() {
    let mut menu = new_menu();
    menu.update(|s| {
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("dialog open");
        d.toggle_emoji_picker();
        d.emoji_query = rune::TextEdit::new("rocket");
    });
    menu.frame(0.0);
    let _ = menu.actions();

    menu.press(Key::Enter);
    assert!(menu.state().is_customize_open());
    assert!(menu.actions().is_empty());
    let d = menu.state().customize.as_ref().expect("dialog open");
    assert!(!d.emoji_picker_open);
    assert_eq!(d.icon.as_deref(), Some("emoji:🚀"));

    // No matches: Enter still consumes inside the emoji picker without committing the dialog.
    menu.click(CUSTOMIZE_EMOJI_BUTTON_KEY, FRAME);
    menu.update(|s| {
        let d = s.customize.as_mut().expect("dialog open");
        d.emoji_query = rune::TextEdit::new("zzzz-no-emoji-match");
    });
    menu.frame(0.0);
    menu.press(Key::Enter);
    assert!(menu.state().is_customize_open());
    assert!(menu.actions().is_empty());
    assert!(
        menu.state()
            .customize
            .as_ref()
            .expect("dialog open")
            .emoji_picker_open
    );
}

#[test]
fn glyph_grid_arrow_nav_and_activation_use_focused_tile_index() {
    let mut menu = new_menu();
    menu.update(|s| {
        assert!(s.open_customize_for_app("apps.strata", None));
        assert_eq!(s.customize.as_ref().expect("open").glyph_selected, 0);
    });
    menu.frame(0.0);

    // Arrow right from non-zero tile 5 navigates to tile 6 even when glyph_selected was 0.
    let mut handled = false;
    menu.panel.cpu_runtime_mut().update_state(|s, tx| {
        handled = s.handle_customize_glyph_grid_key(
            5,
            &KeyEvent {
                key: Key::Right,
                mods: Mods::default(),
            },
            tx,
        );
        false
    });
    assert!(handled);
    assert_eq!(
        menu.state()
            .customize
            .as_ref()
            .expect("open")
            .glyph_selected,
        6
    );

    // Space activates tile 9 directly (not stale glyph_selected 6).
    let expected_9 = CUSTOMIZE_ICON_CHOICES[9].0.id();
    menu.panel.cpu_runtime_mut().update_state(|s, tx| {
        handled = s.handle_customize_glyph_grid_key(
            9,
            &KeyEvent {
                key: Key::Text(" ".to_owned()),
                mods: Mods::default(),
            },
            tx,
        );
        false
    });
    assert!(handled);
    let d = menu.state().customize.as_ref().expect("open");
    assert_eq!(d.glyph_selected, 9);
    assert_eq!(d.icon.as_deref(), Some(expected_9));

    // Enter activates tile 12 directly.
    let expected_12 = CUSTOMIZE_ICON_CHOICES[12].0.id();
    menu.panel.cpu_runtime_mut().update_state(|s, tx| {
        handled = s.handle_customize_glyph_grid_key(
            12,
            &KeyEvent {
                key: Key::Enter,
                mods: Mods::default(),
            },
            tx,
        );
        false
    });
    assert!(handled);
    let d = menu.state().customize.as_ref().expect("open");
    assert_eq!(d.glyph_selected, 12);
    assert_eq!(d.icon.as_deref(), Some(expected_12));
}

#[test]
fn customize_dialog_body_scrolls_and_swatch_check_has_contrast() {
    let mut menu = new_menu();
    menu.panel.set_viewport((1280.0, 720.0), 1.0);
    menu.update(|s| {
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("open");
        d.toggle_emoji_picker();
    });
    menu.frame(0.0);
    let (dialog_rect, _) = menu
        .panel
        .cpu_runtime()
        .runtime()
        .presented(CUSTOMIZE_DIALOG_KEY)
        .expect("dialog presented");
    let (scroll_rect, _) = menu
        .panel
        .cpu_runtime()
        .runtime()
        .presented("startmenu-customize-body-scroll")
        .expect("scroll body presented");
    assert!(scroll_rect[3] > 200.0 && dialog_rect[3] <= 680.5);

    let look = KylverLook::default();
    let white_swatch = rune::Color::WHITE;
    let yellow_swatch = view::override_accent_color(&look, Some("#ffff00")).expect("yellow");
    let gold_swatch = view::override_accent_color(&look, Some("gold")).expect("gold");
    let dark_swatch = view::override_accent_color(&look, Some("#1a1a2e")).expect("dark");

    for bright in [white_swatch, yellow_swatch, gold_swatch] {
        let ink = view::swatch_check_ink(&look, bright);
        assert_eq!(
            ink,
            rune::Color::BLACK,
            "bright swatch must pick dark check ink"
        );
    }
    assert_eq!(
        view::swatch_check_ink(&look, dark_swatch),
        look.kit.c.white,
        "dark swatch must pick white check ink"
    );
}

fn folder_pinned_snapshot_with_history() -> (LauncherSnapshot, f64, f64) {
    use kylver_services::launcher::PinnedChild;

    let mut snapshot = strata_launcher();
    snapshot.pins = PinStore::from_entries(vec![
        PinEntry::Item {
            id: "apps.foot".to_owned(),
            label: None,
        },
        PinEntry::Folder {
            id: "folder.work".to_owned(),
            name: "Work".to_owned(),
            expanded: true,
            items: vec![PinnedChild {
                id: "apps.strata".to_owned(),
                label: None,
            }],
        },
        PinEntry::Item {
            id: "apps.btop".to_owned(),
            label: None,
        },
    ]);
    assert!(snapshot.launcher_history.record_at("foot", 1_700_000_000));
    assert!(snapshot.launcher_history.record_at("strata", 1_700_000_010));
    let foot_boost = snapshot.launcher_history.boost_for("foot", 1_700_000_100);
    let strata_boost = snapshot.launcher_history.boost_for("strata", 1_700_000_100);
    snapshot.apply_app_overrides();
    (snapshot, foot_boost, strata_boost)
}

fn renamed_pin_overrides() -> AppOverrideStore {
    let mut overrides = AppOverrideStore::new();
    overrides.set(
        "foot",
        AppOverride {
            display_name: Some("Shell Hub".to_owned()),
            icon: None,
            color: None,
        },
    );
    overrides.set(
        "strata",
        AppOverride {
            display_name: Some("Projects".to_owned()),
            icon: Some("git-branch".to_owned()),
            color: Some("gold".to_owned()),
        },
    );
    overrides
}

#[test]
fn renaming_pinned_app_and_folder_child_preserves_slot_folder_shortcut_and_frecency() {
    let (snapshot, foot_boost_before, strata_boost_before) = folder_pinned_snapshot_with_history();
    let mut menu = MenuPanel::visible(StartMenuState::new(
        KylverLook::default(),
        snapshot,
        LauncherConfig::default(),
    ));
    let overrides = renamed_pin_overrides();
    menu.update(|s| {
        assert!(s.open_customize_for_app("apps.foot", None));
        let dialog_gen = s.customize.as_ref().expect("open").generation;
        assert!(s.apply_app_override_result(
            &AppOverrideResultPayload {
                ok: true,
                desktop_id: "foot".to_owned(),
                generation: Some(dialog_gen),
                error: None,
                overrides: Some(overrides),
            },
            None,
        ));
        assert_renamed_pins_preserved(s, foot_boost_before, strata_boost_before);
    });
}

fn assert_renamed_pins_preserved(s: &StartMenuState, foot_before: f64, strata_before: f64) {
    let btop_shortcut = s
        .pinned_tiles
        .iter()
        .find(|t| t.item_id == "apps.btop")
        .and_then(|t| t.shortcut);
    assert_eq!(
        (
            s.pinned_tiles[0].item_id.as_str(),
            s.pinned_tiles[0].label.as_str(),
            s.pinned_tiles[0].shortcut,
            btop_shortcut,
            s.launcher.pins.find_item("apps.strata"),
            s.launcher
                .menu_tree
                .get("apps.strata")
                .map(|m| m.label.as_str()),
        ),
        (
            "apps.foot",
            "Shell Hub",
            Some("1"),
            Some("3"),
            Some(kylver_services::launcher::PinTarget::FolderChild {
                folder_idx: 1,
                child_idx: 0,
            }),
            Some("Projects"),
        )
    );
    let foot_after = s.launcher.launcher_history.boost_for("foot", 1_700_000_100);
    let strata_after = s
        .launcher
        .launcher_history
        .boost_for("strata", 1_700_000_100);
    assert!((foot_after - foot_before).abs() < f64::EPSILON);
    assert!((strata_after - strata_before).abs() < f64::EPSILON);
}

#[test]
fn ime_composition_prevents_escape_and_enter_from_closing_dialog() {
    let mut menu = new_menu();
    menu.update(|s| {
        assert!(s.open_customize_for_app("apps.strata", None));
    });
    menu.frame(0.0);
    menu.click(CUSTOMIZE_NAME_FIELD_KEY, FRAME);
    let _ = menu.actions();

    menu.panel.on_ime_preedit(Some("プロ".to_owned()), 0, 2);
    menu.frame(FRAME);
    assert!(
        menu.state()
            .customize
            .as_ref()
            .expect("open")
            .is_composing()
    );

    for key in [Key::Escape, Key::Enter] {
        let ev = KeyEvent {
            key: key.clone(),
            mods: Mods::default(),
        };
        let mut dialog_handled = true;
        let mut input_handled = true;
        menu.panel.cpu_runtime_mut().update_state(|s, tx| {
            dialog_handled = s.handle_customize_key(&ev, tx);
            input_handled = s.handle_customize_input_key(CustomizeInputField::Name, &ev, tx);
            false
        });
        assert!(!dialog_handled, "{key:?} must yield during IME composition");
        assert!(!input_handled, "{key:?} must yield during IME composition");
    }
    assert!(menu.state().is_customize_open());
    assert!(menu.actions().is_empty());

    menu.panel.on_ime_preedit(None, 0, 0);
    menu.frame(FRAME);
    assert!(
        !menu
            .state()
            .customize
            .as_ref()
            .expect("open")
            .is_composing()
    );
}

fn render_emoji_tile(look: &KylverLook, _cx: &mut rune::Cx<KylverLook>) -> rune::El {
    rune::el()
        .size(120.0, 120.0)
        .child(view::render_resolved_app_icon(
            look,
            view::ItemIconQuery {
                kind: kylver_services::launcher::MenuKind::App,
                icon_id: "app-window",
                item_id: "apps.strata",
                app_id: "strata",
                label: "Projects",
                is_container: false,
                badge: kylver_services::launcher::AppBadge::None,
                icon_override: Some("emoji:🚀"),
                color_override: Some("#12ab34"),
            },
            view::IconTileSpec::new(56.0, 28.0, false),
        ))
}

fn rgb_close(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 0.03 && (a[1] - b[1]).abs() < 0.03 && (a[2] - b[2]).abs() < 0.03
}

fn matches_color_either_space(fill: [f32; 4], target: rune::Color) -> bool {
    rgb_close(fill, target.premul(1.0)) || rgb_close(fill, target.premul_srgb(1.0))
}

#[test]
fn emoji_with_custom_color_preserves_emoji_artwork_and_tints_badge() {
    use kylver_protocol::shm_ring::PanelGlassSpec;

    let look = KylverLook::default();
    let accent = view::override_accent_color(&look, Some("#12ab34")).expect("custom color");
    let expected_bg = look.kit.alpha(accent, 0.18);
    let mut rt = CpuPanelRuntime::new(
        "test-emoji-tile",
        look,
        render_emoji_tile,
        (120.0, 120.0),
        1.0,
    )
    .expect("create emoji tile runtime");
    let commit = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("step frame")
        .expect("frame commit");
    let instances = rt.instances();
    let badge_rect = instances.iter().find(|inst| {
        inst.params[1] == 0.0
            && (inst.rect[2] - 56.0).abs() < 0.5
            && (inst.rect[3] - 56.0).abs() < 0.5
    });
    assert!(
        badge_rect.is_some_and(|inst| matches_color_either_space(inst.fill, expected_bg)),
        "emoji badge must use custom accent background; found={badge_rect:?}"
    );
    let has_uncolored_emoji_glyph = instances.iter().any(|inst| {
        inst.params[1] != 0.0
            && inst.rect[2] < 56.0
            && inst.rect[3] < 56.0
            && !matches_color_either_space(inst.fill, accent)
    });
    assert!(
        has_uncolored_emoji_glyph,
        "emoji artwork must not be tinted with the custom accent color"
    );
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
}

#[test]
fn opening_custom_color_without_editing_preserves_theme_default_and_preset() {
    let mut menu = new_menu();

    // Theme default stays None (inherited) when Custom color… is merely opened.
    menu.update(|s| {
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("open");
        d.display_name = rune::TextEdit::new("Projects");
        d.open_custom_color();
        assert!(d.custom_color_open);
        assert!(!d.custom_color_dirty);
        assert!(s.commit_customize(None));
    });
    menu.frame(0.0);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::SetAppOverride {
            desktop_id: "strata".to_owned(),
            override_value: AppOverride {
                display_name: Some("Projects".to_owned()),
                icon: None,
                color: None,
            },
            generation: 1,
        }]
    );

    // Named preset stays "gold" instead of converting to "#e5a50a".
    let mut initial = AppOverrideStore::new();
    initial.set(
        "strata",
        AppOverride {
            display_name: None,
            icon: None,
            color: Some("gold".to_owned()),
        },
    );
    menu.update(|s| {
        s.close_customize_discard(None);
        s.launcher.app_overrides = initial;
        s.launcher.apply_app_overrides();
        s.rebuild_all();
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("open");
        d.open_custom_color();
        assert!(d.custom_color_open);
        assert!(!d.custom_color_dirty);
        assert!(s.commit_customize(None));
    });
    menu.frame(0.0);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::SetAppOverride {
            desktop_id: "strata".to_owned(),
            override_value: AppOverride {
                display_name: None,
                icon: None,
                color: Some("gold".to_owned()),
            },
            generation: 2,
        }]
    );
}

#[test]
fn app_override_result_command_restores_focus_to_query_field() {
    let mut menu = new_menu();
    menu.update(|s| {
        s.set_query("Strata");
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("open");
        d.display_name = rune::TextEdit::new("Projects");
    });
    menu.frame(0.0);
    menu.click(CUSTOMIZE_DONE_BUTTON_KEY, FRAME);
    let emitted = menu.actions();
    assert_eq!(emitted.len(), 1);
    assert!(menu.state().is_customize_open());
    menu.frame(0.0);
    assert_ne!(
        menu.panel.cpu_runtime().runtime().presented_focus_key(),
        Some(QUERY_FIELD_KEY)
    );

    let reply = serde_json::json!({
        "ok": true,
        "op": "set",
        "desktop_id": "strata",
        "generation": 1,
        "changed": true,
        "overrides": projects_override_store().entries(),
    })
    .to_string();
    let response = menu.command("app-override-result", &reply);
    assert_eq!(response["applied"], true);
    menu.frame(0.0);
    assert!(!menu.state().is_customize_open());
    assert_eq!(
        menu.panel.cpu_runtime().runtime().presented_focus_key(),
        Some(QUERY_FIELD_KEY)
    );
    assert_eq!(
        menu.state()
            .search_rows
            .get(menu.state().search_selected)
            .map(|r| r.row.item_id.as_str()),
        Some("apps.strata")
    );
}

fn override_reply_json(desktop_id: &str, generation: u64, error: Option<&str>) -> String {
    match error {
        None => serde_json::json!({
            "ok": true,
            "op": "set",
            "desktop_id": desktop_id,
            "generation": generation,
            "changed": true,
        })
        .to_string(),
        Some(msg) => serde_json::json!({
            "ok": false,
            "op": "set",
            "desktop_id": desktop_id,
            "generation": generation,
            "error": msg,
        })
        .to_string(),
    }
}

fn assert_done_disabled_while_saving(menu: &mut MenuPanel) {
    let done_disabled = menu
        .panel
        .cpu_runtime()
        .runtime()
        .accessibility_tree()
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(CUSTOMIZE_DONE_BUTTON_KEY))
        .is_some_and(|(_, n)| n.is_disabled());
    assert!(done_disabled, "Done button must be disabled while Saving");
    menu.click(CUSTOMIZE_DONE_BUTTON_KEY, FRAME);
    assert!(menu.actions().is_empty());
}

#[test]
fn duplicate_commit_while_saving_and_stale_replies_are_ignored() {
    let mut menu = new_menu();
    menu.update(|s| {
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("open");
        d.display_name = rune::TextEdit::new("First Draft");
        assert!(s.commit_customize(None));
        assert!(!s.commit_customize(None));
    });
    menu.frame(0.0);
    assert_eq!(
        menu.actions(),
        vec![ShellAction::SetAppOverride {
            desktop_id: "strata".to_owned(),
            override_value: AppOverride {
                display_name: Some("First Draft".to_owned()),
                icon: None,
                color: None,
            },
            generation: 1,
        }]
    );
    assert_done_disabled_while_saving(&mut menu);

    menu.update(|s| {
        s.close_customize_discard(None);
        assert!(s.open_customize_for_app("apps.strata", None));
        let d = s.customize.as_mut().expect("open");
        assert_eq!(d.generation, 2);
        d.display_name = rune::TextEdit::new("Second Draft");
    });

    let stale_ok = override_reply_json("strata", 1, None);
    let stale_err = override_reply_json("strata", 1, Some("stale disk error"));
    let fresh_ok = override_reply_json("strata", 2, None);
    assert_eq!(
        menu.command("app-override-result", &stale_ok)["applied"],
        false
    );
    assert!(menu.state().is_customize_open());
    assert_eq!(
        menu.command("app-override-result", &stale_err)["applied"],
        false
    );
    let d = menu.state().customize.as_ref().expect("open");
    assert_eq!(d.display_name.text, "Second Draft");
    assert_eq!(d.save_state, CustomizeSaveState::Idle);
    assert!(menu.state().status_hint.is_none());

    assert_eq!(
        menu.command("app-override-result", &fresh_ok)["applied"],
        true
    );
    assert!(!menu.state().is_customize_open());
}
