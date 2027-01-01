// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::BarBackgroundMode;
use kylver_settings::search::SearchQuery;
use kylver_tokens::SurfaceEffectsOverride;

fn el_texts_inside(rt: &Panel, row_key: &str) -> Vec<String> {
    let rect = rt
        .runtime()
        .presented(row_key)
        .unwrap_or_else(|| panic!("missing row `{row_key}`"))
        .0;
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| {
            let [x, y, w, h] = el.rect;
            let (cx, cy) = (x + w * 0.5, y + h * 0.5);
            cx >= rect[0] && cx <= rect[0] + rect[2] && cy >= rect[1] && cy <= rect[1] + rect[3]
        })
        .filter_map(|el| el.text)
        .collect()
}

#[test]
fn menu_backdrop_dimming_lives_in_launcher_and_persists_shell_config() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 2000.0));
    step_expect_frame(&mut rt, "appearance without menu backdrop dimming");
    assert!(
        rt.runtime()
            .find("settings-row-menu-backdrop-dim")
            .is_none(),
        "menu backdrop dimming must move out of Appearance"
    );
    assert!(rt.runtime().find("appearance-menu-backdrop-dim").is_none());
    assert!(!rt.inspect_state(|s| pages::appearance::matches_search(s, "backdrop dim")));

    let _ = rt.update_state(|s, tx| {
        s.navigate_to(SettingsPage::Launcher);
        pages::launcher::apply_menu_backdrop_dim(s, 62.0, tx);
        true
    });
    step_expect_frame(&mut rt, "launcher with menu backdrop dimming");
    assert!(
        rt.runtime()
            .find("settings-row-menu-backdrop-dim")
            .is_some(),
        "menu backdrop dimming must live in Launcher"
    );
    assert_eq!(host.shell_config().launcher.backdrop_dim, 62);
    assert!(rt.inspect_state(|s| pages::launcher::matches_search(s, "backdrop dim")));

    let hits = rt.inspect_state(|s| {
        pages::launcher::search_hits(s, &SearchQuery::parse("menu backdrop dimming"))
    });
    let hit = hits
        .iter()
        .find(|h| h.id == "menu-backdrop-dim")
        .expect("menu-backdrop-dim hit on Launcher");
    assert_eq!(hit.current_value, "62%");
    assert_eq!(hit.focus_key, "launcher-menu-backdrop-dim");
}

#[test]
fn window_decoration_selector_stays_in_appearance_and_links_with_extensions() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 1600.0));
    step_expect_frame(&mut rt, "appearance decoration selector");
    assert!(
        rt.runtime()
            .find("settings-choice-appearance-decoration-pack-toggle")
            .is_some()
    );
    assert!(
        rt.runtime().find("appearance-open-extensions").is_some(),
        "Appearance must link to Extensions for decoration management"
    );

    click_control(
        &mut rt,
        "appearance-open-extensions",
        "Appearance -> Extensions link",
    );
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Extensions);
    assert!(
        rt.runtime()
            .find("settings-choice-extensions-active-decoration-toggle")
            .is_none(),
        "Extensions must not duplicate the window decoration pack dropdown"
    );
    assert!(
        rt.runtime()
            .find("extensions-edit-active-decoration")
            .is_some()
    );
    assert!(rt.runtime().find("extensions-reload-decorations").is_some());

    click_control(
        &mut rt,
        "extensions-open-appearance-decoration",
        "Extensions -> Appearance decoration selector",
    );
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Appearance);
    assert!(rt.runtime().elements().iter().any(|e| e.focused
        && e.key.as_deref() == Some("settings-choice-appearance-decoration-pack-toggle")));
}

fn assert_transparent_bar_suppressed(rt: &mut Panel) {
    let _ = rt.update_state(|s, _| {
        s.set_bar_background(BarBackgroundMode::Transparent);
        s.navigate_to(SettingsPage::Bar);
        true
    });
    step_expect_frame(rt, "bar transparent suppresses incompatible controls");
    assert!(
        rt.runtime()
            .find("settings-row-bar-effects-transparent-notice")
            .is_some()
    );
    for key in [
        "settings-switch-bar-border",
        "settings-switch-bar-decoration-effects",
        "settings-switch-bar-glow",
        "settings-switch-bar-shadow",
        "settings-row-bar-shell-inherit-notice",
    ] {
        assert!(
            rt.runtime().find(key).is_none(),
            "`{key}` must be suppressed when bar background is Transparent"
        );
    }

    for (query, id) in [
        ("bar border", "bar-border"),
        ("bar decoration", "bar-decoration-effects"),
        ("bar glow", "bar-glow"),
        ("bar shadow", "bar-shadow"),
    ] {
        let trans_hits =
            rt.inspect_state(|s| pages::bar::search_hits(s, &SearchQuery::parse(query)));
        let hit = trans_hits
            .iter()
            .find(|h| h.id == id)
            .unwrap_or_else(|| panic!("{id} hit when transparent"));
        assert_eq!(hit.current_value, "Hidden (Transparent)");
        assert_eq!(hit.scroll_key, "settings-row-bar-background");
        assert_eq!(hit.focus_key, "settings-bar-background-0");
    }

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Appearance);
        true
    });
    step_expect_frame(rt, "appearance linked summaries while transparent");
    let trans_deco_texts = el_texts_inside(rt, "settings-row-appearance-bar-decoration-effects");
    assert!(
        trans_deco_texts.iter().any(|t| t == "Hidden (Transparent)"),
        "unexpected Appearance bar decoration summary while transparent: {trans_deco_texts:?}"
    );
}

#[test]
fn bar_owns_bar_effects_reports_floating_inheritance_and_suppresses_transparent_controls() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Bar, (SETTINGS_WIDTH, 1800.0));
    step_expect_frame(&mut rt, "bar opaque docked");
    for key in [
        "settings-switch-bar-border",
        "settings-switch-bar-decoration-effects",
        "settings-switch-bar-glow",
        "settings-switch-bar-shadow",
    ] {
        assert!(rt.runtime().find(key).is_some(), "expected `{key}` on Bar");
    }
    assert!(
        rt.runtime()
            .find("settings-row-bar-shell-inherit-notice")
            .is_none()
    );

    let _ = rt.update_state(|s, _| {
        s.update_shell_config(|cfg| cfg.bar.floating = true);
        s.patch_effects(SurfaceEffectsOverride {
            shell_inherit_decorations: Some(true),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    step_expect_frame(&mut rt, "bar floating inheriting shell decorations");
    assert!(
        rt.runtime()
            .find("settings-row-bar-shell-inherit-notice")
            .is_some(),
        "floating bar must indicate when it inherits shell decoration effects"
    );

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Appearance);
        true
    });
    step_expect_frame(&mut rt, "appearance linked bar summaries while floating");
    assert!(rt.runtime().find("settings-switch-bar-glow").is_none());
    assert!(rt.runtime().find("settings-switch-bar-shadow").is_none());
    let deco_texts = el_texts_inside(&rt, "settings-row-appearance-bar-decoration-effects");
    assert!(
        deco_texts
            .iter()
            .any(|t| t == "Inherited from Window styles \u{00B7} Floating"),
        "unexpected Appearance bar decoration summary texts: {deco_texts:?}"
    );
    assert!(
        deco_texts.iter().any(|t| t == "Shadow"),
        "expected Shadow label in summary row: {deco_texts:?}"
    );
    assert!(
        deco_texts.iter().any(|t| t == "Glow"),
        "expected Glow label in summary row: {deco_texts:?}"
    );
    let glow_texts = el_texts_inside(&rt, "settings-row-bar-glow");
    assert!(
        glow_texts
            .iter()
            .any(|t| t == "Overridden by Window styles"),
        "unexpected Appearance bar glow summary texts: {glow_texts:?}"
    );

    assert_transparent_bar_suppressed(&mut rt);
}

fn assert_bar_effect_row_locked(
    rt: &Panel,
    row_key: &str,
    switch_key: &str,
    expected: (&str, &str),
) {
    let (saved_text, inherited_text) = expected;
    let texts = el_texts_inside(rt, row_key);
    assert!(
        texts.iter().any(|t| t == saved_text),
        "expected `{saved_text}` in `{row_key}`, got {texts:?}"
    );
    let (prefix, value) = inherited_text
        .split_once(": ")
        .expect("inherited text should have `prefix: value` form");
    let prefix_with_colon = format!("{prefix}:");
    assert!(
        texts.iter().any(|t| t == &prefix_with_colon),
        "expected `{prefix_with_colon}` in `{row_key}`, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t == value),
        "expected `{value}` in `{row_key}`, got {texts:?}"
    );
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some(switch_key) && el.disabled),
        "expected `{switch_key}` disabled while overridden"
    );
}

#[test]
fn bar_effect_override_precedence_matches_linked_summary_when_parent_effect_is_off() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Bar, (SETTINGS_WIDTH, 1800.0));
    let _ = rt.update_state(|s, _| {
        s.patch_effects(SurfaceEffectsOverride {
            bar_decoration_effects: Some(true),
            glow_enabled: Some(false),
            shadow_enabled: Some(false),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    step_expect_frame(&mut rt, "bar overridden while parent glow and shadow off");
    assert_bar_effect_row_locked(
        &rt,
        "settings-row-bar-glow",
        "settings-switch-bar-glow",
        ("Saved override: Off", "Inherited from Window styles: Off"),
    );
    assert_bar_effect_row_locked(
        &rt,
        "settings-row-bar-shadow",
        "settings-switch-bar-shadow",
        ("Saved override: Off", "Inherited from Window styles: Off"),
    );
    for (query, id) in [("bar glow", "bar-glow"), ("bar shadow", "bar-shadow")] {
        let hits = rt.inspect_state(|s| pages::bar::search_hits(s, &SearchQuery::parse(query)));
        let hit = hits
            .iter()
            .find(|h| h.id == id)
            .unwrap_or_else(|| panic!("missing `{id}` search hit"));
        assert_eq!(hit.current_value, "Overridden by Window styles");
    }
}

#[test]
fn notification_chime_editor_lives_in_notifications_with_linked_audio_summary_and_search_names() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Audio, (SETTINGS_WIDTH, 1600.0));
    step_expect_frame(&mut rt, "audio chime summary off");
    assert!(
        rt.runtime()
            .find("settings-switch-audio-notification-sound")
            .is_none(),
        "Audio must not render a duplicate notification chime switch"
    );
    let off_texts = el_texts_inside(&rt, "settings-row-audio-notification-sound");
    assert!(off_texts.iter().any(|t| t == "Off"), "{off_texts:?}");

    let audio_hit = rt
        .inspect_state(|s| {
            pages::audio::search_hits(s, &SearchQuery::parse("Notification Chime Sound"))
        })
        .into_iter()
        .find(|h| h.id == "audio-notification-sound")
        .expect("Audio keeps old search name");
    assert_eq!(audio_hit.title, "Notification Chime Sound");
    assert_eq!(audio_hit.current_value, "Off");
    assert_eq!(audio_hit.focus_key, "audio-open-notification-sound");

    let notif_hit = rt
        .inspect_state(|s| {
            pages::notifications::search_hits(s, &SearchQuery::parse("Notification chime sound"))
        })
        .into_iter()
        .find(|h| h.id == "notifications-sound-enabled")
        .expect("Notifications keeps canonical search name");
    assert_eq!(notif_hit.title, "Notification chime sound");
    assert_eq!(notif_hit.current_value, "Off");

    click_control(
        &mut rt,
        "audio-open-notification-sound",
        "Audio -> Notifications chime editor",
    );
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Notifications);
    click_control(
        &mut rt,
        "settings-switch-notifications-sound-enabled",
        "enable chime in Notifications",
    );
    assert!(rt.inspect_state(|s| s.shell_config.notifications.sound_enabled));

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Audio);
        true
    });
    step_expect_frame(&mut rt, "audio chime summary on");
    let on_texts = el_texts_inside(&rt, "settings-row-audio-notification-sound");
    assert!(on_texts.iter().any(|t| t == "On"), "{on_texts:?}");

    let _ = rt.update_state(|s, _| {
        s.diagnostics.notifications_status.dnd = true;
        true
    });
    step_expect_frame(&mut rt, "audio chime summary dnd");
    let dnd_texts = el_texts_inside(&rt, "settings-row-audio-notification-sound");
    assert!(
        dnd_texts.iter().any(|t| t == "On (DND active)"),
        "{dnd_texts:?}"
    );
}
