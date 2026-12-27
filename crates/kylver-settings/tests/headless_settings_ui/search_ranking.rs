// SPDX-License-Identifier: MIT

use super::*;
use kylver_settings::search::SearchQuery;
use kylver_settings::search_results::{
    collect_search_results, first_result_target, selected_result_target,
};

fn has_key(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn has_text_containing(rt: &Panel, needle: &str) -> bool {
    rt.runtime()
        .elements()
        .iter()
        .any(|el| !el.exiting && el.text.as_deref().is_some_and(|t| t.contains(needle)))
}

fn focused_key(rt: &Panel) -> Option<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.focused)
        .and_then(|el| el.key)
}

fn click_key(rt: &mut Panel, key: &str) {
    let (x, y) = rt
        .runtime()
        .find(key)
        .unwrap_or_else(|| panic!("missing element `{key}`"));
    rt.pointer_move(x, y);
    rt.pointer_button(x, y, PointerButton::Primary, true);
    rt.pointer_button(x, y, PointerButton::Primary, false);
    let _ = step_expect_frame(rt, &format!("after clicking `{key}`"));
}

fn element_y(rt: &Panel, key: &str) -> f32 {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .rect[1]
}

fn assert_drag_results_view(rt: &Panel) {
    for needle in [
        "Search results",
        "BEST MATCH",
        "RELATED PAGES",
        "Input \u{203A} Touchpad",
        "Requires Tap-to-Click",
    ] {
        assert!(has_text_containing(rt, needle), "missing `{needle}`");
    }
    assert!(
        has_key(rt, "settings-search-footer")
            && !has_key(rt, "settings-page-body-appearance")
            && !has_key(rt, "settings-row-decoration-pack")
    );
}

fn assert_drag_ranking_and_targets(rt: &mut Panel) {
    let query = SearchQuery::parse("drag");
    let results = rt.inspect_state(|s| collect_search_results(s, &query));
    let first = rt.inspect_state(|s| first_result_target(s, &query));
    let selected = rt.inspect_state(|s| selected_result_target(s, &query));
    assert_eq!(
        (
            results.len() >= 5,
            results[0].id.as_str(),
            results[0].is_fallback,
            results[1..].iter().all(|r| r.is_fallback),
            first == selected,
            first.as_ref().map(|t| t.scroll_key.as_str()),
            first.as_ref().map(|t| t.focus_key.as_str()),
        ),
        (
            true,
            "input-touchpad-tap-and-drag",
            false,
            true,
            true,
            Some("settings-row-input-touchpad-tap"),
            Some("settings-switch-input-touchpad-tap"),
        )
    );
    let top_y = element_y(rt, "settings-search-result-input-touchpad-tap-and-drag");
    for fb in &results[1..] {
        assert!(top_y < element_y(rt, &format!("settings-search-result-{}", fb.id)));
    }
}

fn assert_tap_to_click_opened(rt: &mut Panel, host: &InMemorySettingsHost) {
    assert_eq!(
        (
            rt.inspect_state(|s| s.page),
            focused_key(rt),
            host.load_input_config().config.touchpad.tap,
            has_key(rt, "settings-search-back"),
            has_text_containing(rt, "Back to results"),
        ),
        (
            SettingsPage::Input,
            Some("settings-switch-input-touchpad-tap".to_owned()),
            false,
            true,
            true,
        )
    );
}

#[test]
fn issue_613_drag_from_appearance_ranks_direct_control_first_and_enter_focuses_tap_to_click() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);
    let _ = rt.update_state(|s, _| {
        s.update_input_config(|cfg| {
            cfg.touchpad.tap = false;
            cfg.touchpad.tap_and_drag = true;
        });
        s.search_query.replace_text("drag");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "drag query from Appearance");
    assert_drag_ranking_and_targets(&mut rt);
    assert_drag_results_view(&rt);

    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    let _ = step_expect_frame(&mut rt, "Enter opens Tap-to-Click prerequisite");
    assert_tap_to_click_opened(&mut rt, &host);

    click_key(&mut rt, "settings-search-back");
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "drag");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("settings-search-result-input-touchpad-tap-and-drag")
    );
}

#[test]
fn issue_613_hdr_from_appearance_ranks_displays_first_with_explanation() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);

    let _ = rt.update_state(|s, _| {
        s.select_display("eDP-1");
        s.search_query.replace_text("hdr");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "hdr query from Appearance on non-HDR display");
    let results = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("hdr")));
    assert_eq!(
        (
            results[0].page,
            results[0].id.as_str(),
            results[0].is_fallback,
            results[0].unavailable.is_some(),
        ),
        (SettingsPage::Displays, "displays-hdr-eDP-1", false, true)
    );
    assert!(
        has_text_containing(&rt, "No CTA-861 HDR metadata detected")
            && !has_key(&rt, "settings-page-body-appearance")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    let _ = step_expect_frame(&mut rt, "Enter opens Displays HDR");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Displays);

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Appearance);
        s.select_display("DP-1");
        s.update_display_draft("DP-1", |out| out.enabled = false);
        s.search_query.replace_text("hdr");
        true
    });
    let _ = step_expect_frame(&mut rt, "hdr query with disabled HDR display");
    let disabled = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("hdr")));
    assert_eq!(disabled[0].id, "displays-hdr-DP-1");
    assert_eq!(
        disabled[0].unavailable.as_deref(),
        Some("Enable this display to toggle High Dynamic Range (HDR).")
    );

    let _ = rt.update_state(|s, _| {
        s.displays.outputs.clear();
        s.display_draft_outputs.clear();
        s.selected_display_connector = None;
        s.search_query.replace_text("hdr");
        true
    });
    let _ = step_expect_frame(&mut rt, "hdr query with no display selected");
    let none_hits = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("hdr")));
    assert_eq!(none_hits[0].id, "displays-hdr-none");
    assert_eq!(none_hits[0].page, SettingsPage::Displays);
    assert!(
        !none_hits
            .iter()
            .any(|h| h.id == "displays-night-light-enabled")
    );
    assert!(has_text_containing(
        &rt,
        "No display is currently selected or connected"
    ));
}

#[test]
fn issue_613_zero_match_query_keeps_query_and_enter_is_noop() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("xyzzy_nonexistent");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "zero-match search");
    assert!(
        has_key(&rt, "settings-empty-search")
            && has_key(&rt, "settings-search-footer")
            && has_text_containing(&rt, "0 results")
            && !has_key(&rt, "settings-page-body-appearance")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    let _ = step_expect_frame(&mut rt, "Enter on zero-match query");
    assert_eq!(
        (
            rt.inspect_state(|s| s.page),
            rt.inspect_state(|s| s.search_query.text.clone()),
            rt.inspect_state(|s| s.search_return().is_none()),
            rt.inspect_state(|s| s.should_close),
        ),
        (
            SettingsPage::Appearance,
            "xyzzy_nonexistent".to_owned(),
            true,
            false,
        )
    );
}

#[test]
fn issue_613_arrow_selection_and_back_restore_query_selection_and_scroll() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("drag");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "drag query initial selection");
    let results = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("drag")));
    let expected = &results[2];

    let _ = rt.key_event(KeyEvent::from(Key::Down), true, false);
    let _ = rt.key_event(KeyEvent::from(Key::Down), true, false);
    let _ = step_expect_frame(&mut rt, "after pressing Down twice");
    let selected = rt.inspect_state(|s| selected_result_target(s, &SearchQuery::parse("drag")));
    assert_eq!(
        selected.as_ref().map(|t| t.id.as_str()),
        Some(expected.id.as_str())
    );

    let _ = rt.update_state(|s, tx| {
        s.clear_search_return();
        let mut pos = rune::ScrollPos::default();
        pos.offset = [0.0, 120.0];
        pos.max = [0.0, 900.0];
        pos.viewport = [700.0, 400.0];
        pos.drawn = [700.0, 400.0];
        s.page_bar.follow(pos);
        s.open_search_result(expected.target(), tx);
        true
    });
    let _ = step_expect_frame(&mut rt, "opened selected fallback result");
    let ret = rt
        .inspect_state(|s| s.search_return().cloned())
        .expect("expected SearchReturnState");
    assert!(
        ret.query == "drag" && ret.selected_index == 2 && (ret.scroll_offset - 120.0).abs() < 0.5
    );

    click_key(&mut rt, "settings-search-back");
    assert!(
        rt.inspect_state(
            |s| s.search_query.text == "drag" && s.active_search_index(results.len()) == Some(2)
        ) && focused_key(&rt).as_deref()
            == Some(format!("settings-search-result-{}", expected.id).as_str())
    );
}

#[test]
fn issue_613_search_view_follows_rounded_and_square_look_without_warnings() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    for roundness in [100.0, 0.0] {
        let _ = rt.update_state(|s, tx| {
            pages::appearance::apply_roundness(s, roundness, tx);
            s.search_query.replace_text("drag");
            true
        });
        let _ = step_expect_frame(&mut rt, &format!("drag search at roundness={roundness}"));
        let (radius, xs) = rt.inspect_state(|s| (s.look.round(10.0), s.look.kit.radius.xs));
        if roundness == 0.0 {
            assert_eq!((radius, xs), (0.0, 0.0));
        } else {
            assert!(radius > 0.0 && xs > 0.0);
        }
        assert!(rt.runtime().live_only_warnings().is_empty());
    }
}

#[test]
fn issue_613_compact_escape_focuses_surviving_rail_toggle() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (760.0, 520.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);

    let _ = rt.update_state(|s, _| {
        s.set_rail_collapsed(true);
        s.search_query.replace_text("drag");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "compact search with collapsed rail");
    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    let _ = step_expect_frame(&mut rt, "after Escape in compact search");

    assert!(rt.inspect_state(|s| s.search_query.text.is_empty()));
    assert_eq!(focused_key(&rt).as_deref(), Some("settings-rail-toggle"));
    assert!(rt.runtime().live_only_warnings().is_empty());
}

#[test]
fn issue_613_error_and_config_banners_remain_visible_during_active_search() {
    use kylver_settings::host::{ConfigFileKind, ConfigFileStatus};

    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("drag");
        s.save_error = Some("Save failed.".to_owned());
        s.config_health.set(
            ConfigFileKind::Shell,
            ConfigFileStatus::ParseError {
                path: std::path::PathBuf::from("/tmp/shell.toml"),
                message: "invalid TOML".to_owned(),
            },
        );
        true
    });
    let _ = step_expect_frame(&mut rt, "active search with save and config errors");
    assert!(has_key(&rt, "settings-search-results"));
    assert!(has_key(&rt, "settings-error-banner"));
    assert!(has_key(&rt, "settings-config-error-shell"));
}
