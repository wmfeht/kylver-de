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
