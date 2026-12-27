// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn startup_pointer_preserves_draft_across_nav_search_and_hide() {
    let (_host, mut rt) = open_page(SettingsPage::Startup);
    step_expect_frame(&mut rt, "startup initial");

    click_control(&mut rt, "startup-add-toggle", "open startup form");
    seed_startup_pointer_draft(&mut rt);

    click_rail_nav(&mut rt, SettingsPage::Startup);
    assert_startup_pointer_draft(&mut rt);

    click_rail_nav(&mut rt, SettingsPage::Appearance);
    send_escape(&mut rt, "escape on appearance keeps startup draft");
    assert!(rt.inspect_state(|s| s.startup.add_open && s.should_close));
    let _ = rt.update_state(|state, _| {
        state.should_close = false;
        true
    });

    click_rail_nav(&mut rt, SettingsPage::Startup);
    assert_startup_pointer_draft(&mut rt);

    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("bluetooth");
        true
    });
    step_expect_frame(&mut rt, "search hides startup page");
    send_escape(&mut rt, "escape clears search without closing startup form");
    assert!(rt.inspect_state(|s| s.search_query.text.is_empty()));
    assert_startup_pointer_draft(&mut rt);

    click_control(&mut rt, "startup-add-toggle", "hide form keeping draft");
    assert!(rt.inspect_state(|s| !s.startup.add_open && s.has_startup_draft()));
    click_control(&mut rt, "startup-add-toggle", "resume draft");
    assert_startup_pointer_draft(&mut rt);

    click_control(&mut rt, "startup-add-cancel", "discard draft");
    assert!(rt.inspect_state(|s| !s.startup.add_open && !s.has_startup_draft()));
}

#[test]
fn startup_pointer_confirms_named_delete_and_protects_system() {
    let (host, mut rt) = open_page(SettingsPage::Startup);
    step_expect_frame(&mut rt, "startup initial");

    assert!(
        rt.runtime()
            .find("startup-entry-polkit-agent-delete")
            .is_none()
    );
    assert!(
        rt.runtime()
            .find("startup-entry-nm-applet-delete")
            .is_none()
    );

    click_control(
        &mut rt,
        "startup-entry-syncthing-delete",
        "arm syncthing delete",
    );
    assert_eq!(host.list_autostart().len(), 3);
    assert!(
        rt.runtime()
            .find("startup-entry-syncthing-delete-confirm-bar")
            .is_some()
    );

    click_control(
        &mut rt,
        "startup-entry-syncthing-delete-cancel",
        "cancel syncthing delete",
    );
    assert_eq!(host.list_autostart().len(), 3);
    assert!(
        rt.runtime()
            .find("startup-entry-syncthing-delete-confirm-bar")
            .is_none()
    );

    click_control(
        &mut rt,
        "startup-entry-syncthing-delete",
        "re-arm syncthing delete",
    );
    send_escape(&mut rt, "escape cancels syncthing delete confirmation");
    assert_eq!(host.list_autostart().len(), 3);
    assert!(rt.inspect_state(|s| s.startup.remove_confirm_id.is_none()));

    click_control(
        &mut rt,
        "startup-entry-syncthing-delete",
        "arm syncthing delete to confirm",
    );
    click_control(
        &mut rt,
        "startup-entry-syncthing-delete-confirm",
        "confirm syncthing delete",
    );
    assert_eq!(host.list_autostart().len(), 2);
    assert!(!host.list_autostart().iter().any(|e| e.id == "syncthing"));
    assert_eq!(
        rt.inspect_state(|s| s.visible_status_banner().map(str::to_owned)),
        Some("Removed startup app `Syncthing`".to_owned())
    );
}

fn seed_startup_pointer_draft(rt: &mut Panel) {
    let _ = rt.update_state(|state, _| {
        state.draft_edits.insert(
            "startup-name".to_owned(),
            rune::TextEdit::new("Work calendar"),
        );
        state.draft_edits.insert(
            "startup-exec".to_owned(),
            rune::TextEdit::new("work-calendar --tray"),
        );
        state.draft_edits.insert(
            "startup-comment".to_owned(),
            rune::TextEdit::new("Daily calendar"),
        );
        state.startup.draft_terminal = true;
        true
    });
    step_expect_frame(rt, "startup form filled");
}

fn assert_startup_pointer_draft(rt: &mut Panel) {
    assert!(rt.inspect_state(|s| s.startup.add_open && s.startup.draft_terminal));
    assert_eq!(
        rt.inspect_state(|s| (
            s.draft_edits.get("startup-name").map(|e| e.text.clone()),
            s.draft_edits.get("startup-exec").map(|e| e.text.clone()),
            s.draft_edits.get("startup-comment").map(|e| e.text.clone()),
        )),
        (
            Some("Work calendar".to_owned()),
            Some("work-calendar --tray".to_owned()),
            Some("Daily calendar".to_owned()),
        )
    );
}

fn click_rail_nav(rt: &mut Panel, page: SettingsPage) {
    let key = format!("settings-nav-{}", page.key());
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-rail-scroll", &key);
        true
    });
    for i in 0..4 {
        step_expect_frame(rt, &format!("settle rail for {key} {i}"));
    }
    click_control(rt, &key, &format!("nav {}", page.key()));
    assert_eq!(rt.inspect_state(|s| s.page), page);
}

fn send_escape(rt: &mut Panel, ctx: &str) {
    let _ = rt.update_state(|state, tx| {
        let esc = KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        };
        state.handle_key(&esc, tx)
    });
    step_expect_frame(rt, ctx);
}

fn find_rect(rt: &Panel, key: &str) -> [f32; 4] {
    find_el_info(rt, key).rect
}

fn find_el_info(rt: &Panel, key: &str) -> rune::ElementInfo {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
}

fn sample_installed_app() -> kylver_services::DesktopApp {
    kylver_services::DesktopApp {
        id: "apps.foot".to_owned(),
        desktop_id: "foot".to_owned(),
        name: "Foot Terminal".to_owned(),
        generic_name: "Wayland terminal".to_owned(),
        comment: "Fast terminal emulator".to_owned(),
        exec: "foot".to_owned(),
        raw_exec: "foot".to_owned(),
        icon_name: "foot".to_owned(),
        icon_path: None,
        keywords: Vec::new(),
        categories: Vec::new(),
        terminal: true,
        prefers_non_default_gpu: false,
        startup_wm_class: None,
        badge: kylver_services::AppBadge::None,
        desktop_file: std::path::PathBuf::from("/usr/share/applications/foot.desktop"),
    }
}

fn rect_within(inner: [f32; 4], outer: [f32; 4]) {
    assert!(
        inner[0] >= outer[0] - 1.0 && inner[0] + inner[2] <= outer[0] + outer[2] + 1.0,
        "inner x=[{}, {}] overflows outer x=[{}, {}]",
        inner[0],
        inner[0] + inner[2],
        outer[0],
        outer[0] + outer[2]
    );
}

fn rects_disjoint(a: [f32; 4], b: [f32; 4]) {
    let sep = a[0] + a[2] <= b[0] + 0.5
        || b[0] + b[2] <= a[0] + 0.5
        || a[1] + a[3] <= b[1] + 0.5
        || b[1] + b[3] <= a[1] + 0.5;
    assert!(sep, "{a:?} overlaps {b:?}");
}

fn assert_no_literal_plus_in_form(rt: &Panel) {
    let toggle = find_el_info(rt, "startup-add-toggle");
    assert_eq!(toggle.label.as_deref(), Some("Add Startup App"));
    assert!(!toggle.label.as_deref().unwrap_or_default().contains('+'));
}

fn assert_submit_disabled_and_legible(rt: &Panel) {
    let submit = find_el_info(rt, "startup-add-submit");
    assert_eq!(submit.label.as_deref(), Some("Add Startup App"));
    assert!(submit.disabled, "submit must be disabled");
    assert_eq!(
        submit.layer_opacity, 1.0,
        "disabled ActionButton must not double-dim with layer_opacity"
    );
    assert!(
        submit.border_color.is_some(),
        "disabled ActionButton must keep a visible border"
    );
    assert!(rt.runtime().find("startup-add-required-hint").is_some());
}

fn assert_segment_visual_state(rt: &Panel, mode: kylver_settings::StartupAddMode, active: bool) {
    let key = match mode {
        kylver_settings::StartupAddMode::PickInstalledApp => "startup-add-mode-pick",
        kylver_settings::StartupAddMode::ManualCommand => "startup-add-mode-manual",
    };
    let el = find_el_info(rt, key);
    if active {
        assert!(
            el.effective_fill.is_some_and(|c| c.a > 0.0)
                && el.border_color.is_some_and(|c| c.a > 0.0),
            "{key}: active segment must show accent fill and border: fill={:?} border={:?}",
            el.effective_fill,
            el.border_color
        );
    } else {
        assert!(
            el.effective_fill.is_none_or(|c| c.a == 0.0)
                && el.border_color.is_none_or(|c| c.a == 0.0),
            "{key}: inactive segment must stay neutral: fill={:?} border={:?}",
            el.effective_fill,
            el.border_color
        );
    }
}

#[test]
fn startup_add_actions_avoid_double_plus_and_gate_submit_on_required_fields() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Startup, (1440.0, 900.0));
    step_expect_frame(&mut rt, "startup initial 1440x900");
    assert_no_literal_plus_in_form(&rt);

    click_control(&mut rt, "startup-add-toggle", "open add form");
    assert_submit_disabled_and_legible(&rt);
    let literal_plus_count = rt
        .runtime()
        .elements()
        .iter()
        .filter(|e| e.text.as_deref().is_some_and(|t| t.contains('+')))
        .count();
    assert_eq!(
        literal_plus_count, 0,
        "startup add form must not render literal `+` text"
    );

    let initial_count = host.list_autostart().len();
    click_control(&mut rt, "startup-add-submit", "click disabled submit");
    assert_eq!(host.list_autostart().len(), initial_count);

    let _ = rt.update_state(|state, _| {
        state
            .draft_edits
            .insert("startup-name".to_owned(), rune::TextEdit::new("Only Name"));
        true
    });
    step_expect_frame(&mut rt, "only name entered");
    assert_submit_disabled_and_legible(&rt);

    let _ = rt.update_state(|state, _| {
        state.draft_edits.insert(
            "startup-exec".to_owned(),
            rune::TextEdit::new("only-name --flag"),
        );
        true
    });
    step_expect_frame(&mut rt, "both required fields entered");
    assert!(!find_el_info(&rt, "startup-add-submit").disabled);
    assert!(rt.runtime().find("startup-add-required-hint").is_none());

    click_control(&mut rt, "startup-add-submit", "submit manual command");
    assert!(!rt.inspect_state(|s| s.startup.add_open));
    assert!(
        host.list_autostart()
            .iter()
            .any(|e| e.name == "Only Name" && e.exec == "only-name --flag")
    );
}

#[test]
fn startup_mode_selector_supports_installed_app_pick_and_empty_catalog() {
    use kylver_settings::StartupAddMode;

    let (host, mut rt) = open_page_at_size(SettingsPage::Startup, (1440.0, 900.0));
    host.set_installed_apps(vec![sample_installed_app()]);
    step_expect_frame(&mut rt, "startup initial");

    click_control(&mut rt, "startup-add-toggle", "open add form");
    assert_eq!(
        rt.inspect_state(|s| s.startup.add_mode),
        StartupAddMode::ManualCommand
    );
    assert_segment_visual_state(&rt, StartupAddMode::ManualCommand, true);
    assert_segment_visual_state(&rt, StartupAddMode::PickInstalledApp, false);
    assert!(rt.runtime().find("startup-app-picker-toggle").is_none());

    click_control(&mut rt, "startup-add-mode-pick", "switch to pick mode");
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step_expect_frame(&mut rt, "settle after switching to pick mode");
    assert_eq!(
        rt.inspect_state(|s| s.startup.add_mode),
        StartupAddMode::PickInstalledApp
    );
    assert_segment_visual_state(&rt, StartupAddMode::PickInstalledApp, true);
    assert_segment_visual_state(&rt, StartupAddMode::ManualCommand, false);
    assert!(rt.runtime().find("startup-app-picker-toggle").is_some());
    assert!(rt.runtime().find("settings-text-startup-name").is_none());

    click_control(&mut rt, "startup-app-picker-toggle", "open picker popover");
    click_control(&mut rt, "startup-app-picker-opt-0", "pick Foot Terminal");
    assert!(!rt.inspect_state(|s| s.startup_app_picker.is_open()));
    assert!(rt.runtime().find("settings-text-startup-name").is_some());
    assert!(!find_el_info(&rt, "startup-add-submit").disabled);

    click_control(&mut rt, "startup-add-submit", "submit picked app");
    assert!(
        host.list_autostart()
            .iter()
            .any(|e| e.name == "Foot Terminal" && e.terminal)
    );

    host.set_installed_apps(Vec::new());
    click_control(&mut rt, "startup-add-toggle", "reopen add form");
    click_control(
        &mut rt,
        "startup-add-mode-pick",
        "switch to empty pick mode",
    );
    assert!(rt.runtime().find("startup-picker-empty").is_some());
    assert!(rt.runtime().find("startup-add-required-hint").is_none());
    click_control(&mut rt, "startup-add-cancel", "discard empty pick mode");
    assert!(!rt.inspect_state(|s| s.startup.add_open));
}

#[test]
fn startup_add_form_layouts_cleanly_at_wide_and_compact_widths_in_both_shapes() {
    for (label, size) in [
        ("1440x900", (1440.0, 900.0)),
        ("760x640", (760.0, 640.0)),
        ("620x560", (620.0, 560.0)),
    ] {
        for roundness in [0.0_f32, 1.0_f32] {
            let (host, mut rt) = open_page_at_size(SettingsPage::Startup, size);
            host.set_installed_apps(vec![sample_installed_app()]);
            let _ = rt.update_state(|state, _| {
                state.patch_theme(ThemeOverride {
                    roundness: Some(roundness),
                    ..ThemeOverride::default()
                });
                state.open_startup_add_form();
                true
            });
            let ctx = format!("{label} roundness={roundness}");
            step_expect_frame(&mut rt, &ctx);

            let card = find_rect(&rt, "startup-add-card");
            let selector = find_rect(&rt, "startup-add-mode-selector");
            let pick = find_rect(&rt, "startup-add-mode-pick");
            let manual = find_rect(&rt, "startup-add-mode-manual");
            let discard = find_rect(&rt, "startup-add-cancel");
            let submit = find_rect(&rt, "startup-add-submit");

            let name_field = find_rect(&rt, "settings-text-startup-name");
            let exec_field = find_rect(&rt, "settings-text-startup-exec");
            let comment_field = find_rect(&rt, "settings-text-startup-comment");
            for field in [name_field, exec_field, comment_field] {
                rect_within(field, card);
            }
            assert!(
                (name_field[0] - exec_field[0]).abs() <= 0.5
                    && (exec_field[0] - comment_field[0]).abs() <= 0.5,
                "{ctx}: startup fields must share left edge: {name_field:?} {exec_field:?} {comment_field:?}"
            );
            assert!(
                (name_field[2] - exec_field[2]).abs() <= 0.5
                    && (exec_field[2] - comment_field[2]).abs() <= 0.5,
                "{ctx}: startup fields must share width: {name_field:?} {exec_field:?} {comment_field:?}"
            );
            if label == "1440x900" {
                assert!(
                    exec_field[2] >= 320.0,
                    "{ctx}: command field width {} must fit placeholder in FiraCode Nerd Font",
                    exec_field[2]
                );
            }

            rect_within(selector, card);
            rect_within(pick, selector);
            rect_within(manual, selector);
            rects_disjoint(pick, manual);
            rect_within(discard, card);
            rect_within(submit, card);
            rects_disjoint(discard, submit);

            click_control(
                &mut rt,
                "startup-add-mode-pick",
                &format!("{ctx} pick mode"),
            );
            let picker_card = find_rect(&rt, "startup-add-card");
            let picker_btn = find_rect(&rt, "startup-app-picker-toggle");
            rect_within(picker_btn, picker_card);
        }
    }
}
