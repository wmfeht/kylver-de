// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::NewAutostartSpec;
use kylver_settings::host::{ConfigFileKind, ConfigFileStatus};

fn visible_texts(rt: &Panel) -> Vec<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| el.text)
        .collect()
}

fn has_key(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

#[test]
fn empty_search_explains_zero_matches_with_success_and_error_banners() {
    let (_host, mut rt) = open_page(SettingsPage::Appearance);
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("xyzzy");
        true
    });
    let _ = step_expect_frame(&mut rt, "zero matches without banners");
    assert!(has_key(&rt, "settings-empty-search"));
    assert!(!has_key(&rt, "settings-status-banner"));
    assert!(!has_key(&rt, "settings-error-banner"));
    assert!(!has_key(&rt, "settings-empty-search-links"));
    assert!(
        visible_texts(&rt)
            .iter()
            .any(|t| t == "No settings match your search.")
    );

    let _ = rt.update_state(|state, _| {
        state.status_banner = Some("Startup entry added.".to_owned());
        true
    });
    let _ = step_expect_frame(&mut rt, "zero matches with synthetic status banner");
    assert!(has_key(&rt, "settings-status-banner"));
    assert!(has_key(&rt, "settings-empty-search"));
    assert!(
        visible_texts(&rt)
            .iter()
            .any(|t| t == "No settings match your search.")
    );
    assert!(
        visible_texts(&rt)
            .iter()
            .any(|t| t == "Startup entry added.")
    );

    let _ = rt.update_state(|state, _| {
        state.save_error = Some("Save failed.".to_owned());
        true
    });
    let _ = step_expect_frame(&mut rt, "zero matches with status and error banners");
    assert!(has_key(&rt, "settings-status-banner"));
    assert!(has_key(&rt, "settings-error-banner"));
    assert!(has_key(&rt, "settings-empty-search"));
    assert!(
        visible_texts(&rt)
            .iter()
            .any(|t| t == "No settings match your search.")
    );

    let _ = rt.update_state(|state, _| {
        state.status_banner = None;
        state.config_health.set(
            ConfigFileKind::Shell,
            ConfigFileStatus::ParseError {
                path: std::path::PathBuf::from("/tmp/shell.toml"),
                message: "invalid TOML".to_owned(),
            },
        );
        true
    });
    let _ = step_expect_frame(&mut rt, "zero matches with error and config banners");
    assert!(has_key(&rt, "settings-error-banner"));
    assert!(has_key(&rt, "settings-config-error-shell"));
    assert!(has_key(&rt, "settings-empty-search"));
    assert!(
        visible_texts(&rt)
            .iter()
            .any(|t| t == "No settings match your search.")
    );
}

#[test]
fn empty_search_renders_clickable_links_for_other_page_matches_with_banners() {
    let (_host, mut rt) = open_page(SettingsPage::Appearance);
    let _ = rt.update_state(|state, _| {
        state.search_query.replace_text("Test Sound");
        state.status_banner = Some("Startup entry added.".to_owned());
        state.save_error = Some("Save failed.".to_owned());
        true
    });
    let _ = step_expect_frame(&mut rt, "other page match with banners");

    assert!(has_key(&rt, "settings-status-banner"));
    assert!(has_key(&rt, "settings-error-banner"));
    assert!(has_key(&rt, "settings-empty-search"));
    assert!(has_key(&rt, "settings-empty-search-links"));
    assert!(
        visible_texts(&rt)
            .iter()
            .any(|t| t == "No matches on this page. Matching sections found in:")
    );

    let link_key = "settings-empty-search-link-audio";
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some(link_key) && el.role == "link")
    );

    let (x, y) = rt.runtime().find(link_key).expect("audio match link");
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, PointerButton::Primary, true);
    rt.pointer_button(x, y, PointerButton::Primary, false);
    let _ = step_expect_frame(&mut rt, "after clicking other page match link");

    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Audio);
    assert_eq!(
        rt.inspect_state(|s| s.search_query.text.clone()),
        "Test Sound"
    );
    assert!(!has_key(&rt, "settings-empty-search"));
    assert!(has_key(&rt, "audio-test-sound-btn"));
}

#[test]
fn action_status_banner_is_scoped_to_originating_page() {
    let (_host, mut rt) = open_page(SettingsPage::Startup);
    let _ = rt.update_state(|state, _| {
        let created = state.create_autostart(&NewAutostartSpec {
            name: "Demo App".to_owned(),
            exec: "/usr/bin/true".to_owned(),
            comment: String::new(),
            icon: String::new(),
            terminal: false,
        });
        assert!(created);
        true
    });
    let _ = step_expect_frame(&mut rt, "startup after create_autostart");
    assert!(has_key(&rt, "settings-status-banner"));
    assert_eq!(
        rt.inspect_state(|s| s.visible_status_banner().map(str::to_owned)),
        Some("Added startup app `Demo App`".to_owned())
    );

    let _ = rt.update_state(|state, _| {
        state.navigate_to(SettingsPage::Appearance);
        state.search_query.replace_text("xyzzy");
        true
    });
    let _ = step_expect_frame(&mut rt, "appearance after navigating from startup");
    assert_eq!(rt.inspect_state(|s| s.status_banner.clone()), None);
    assert_eq!(
        rt.inspect_state(|s| s.visible_status_banner().map(str::to_owned)),
        None
    );
    assert!(!has_key(&rt, "settings-status-banner"));
    assert!(has_key(&rt, "settings-empty-search"));

    let _ = rt.update_state(|state, _| {
        state.navigate_to(SettingsPage::Startup);
        true
    });
    let _ = step_expect_frame(&mut rt, "startup after returning");
    assert!(!has_key(&rt, "settings-status-banner"));
}
