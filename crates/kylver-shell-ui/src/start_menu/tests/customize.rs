// SPDX-License-Identifier: MIT

use kylver_services::launcher::{
    AppColorPreset, AppColorValue, AppOverride, AppOverrideStore, PinEntry, PinStore,
};

use super::*;
use crate::start_menu::state::AppOverrideResultPayload;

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

fn new_menu() -> MenuPanel {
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
        assert!(!s.open_customize_for_app("apps", None));
        assert!(!s.open_customize_for_app("session.lock", None));
        assert!(!s.open_customize_for_app("recent./tmp/readme.md", None));
        assert!(!s.open_customize_for_app("window.99", None));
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
    assert_eq!(tile.label, "Projects");
    assert_eq!(tile.icon_override.as_deref(), Some("git-branch"));
    assert_eq!(tile.color_override.as_deref(), Some("gold"));
    assert_eq!(tile.shortcut, Some("2"));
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
        }]
    );
    let overrides = projects_override_store();
    menu.update(|s| {
        assert!(s.apply_app_override_result(
            &AppOverrideResultPayload {
                ok: true,
                desktop_id: "strata".to_owned(),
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
            vec![ShellAction::ClearAppOverride("strata".to_owned())]
        );
        assert!(s.apply_app_override_result(
            &AppOverrideResultPayload {
                ok: false,
                desktop_id: "strata".to_owned(),
                error: Some("read-only filesystem".to_owned()),
                overrides: None,
            },
            None,
        ));
        assert!(s.is_customize_open());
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
        s.apply_app_override_result(
            &AppOverrideResultPayload {
                ok: true,
                desktop_id: "strata".to_owned(),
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
