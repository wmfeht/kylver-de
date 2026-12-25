// SPDX-License-Identifier: MIT

use super::*;
use kylver_settings::search::SearchQuery;
use kylver_settings::search_results::collect_search_results;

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

struct ParentFlow {
    page: SettingsPage,
    query: &'static str,
    result_key: &'static str,
    parent_switch: &'static str,
    reason_needle: &'static str,
}

fn verify_parent_flow(rt: &mut Panel, flow: ParentFlow) {
    let _ = rt.update_state(|s, _| {
        s.navigate_to(flow.page);
        s.search_query.replace_text(flow.query);
        true
    });
    let _ = step_expect_frame(rt, flow.query);
    assert!(
        has_key(rt, flow.result_key)
            && has_key(rt, flow.parent_switch)
            && has_text_containing(rt, flow.reason_needle),
        "expected result, parent switch, and reason for `{}`",
        flow.query
    );

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Appearance);
        true
    });
    let _ = step_expect_frame(rt, "unrelated page search");
    click_key(rt, flow.result_key);
    assert_eq!(rt.inspect_state(|s| s.page), flow.page);
    assert_eq!(focused_key(rt).as_deref(), Some(flow.parent_switch));
}

#[test]
fn dependent_queries_expose_parent_and_focus_parent_without_enabling() {
    let (host, mut rt) = open_page(SettingsPage::Input);
    let _ = rt.update_state(|s, _| {
        s.update_input_config(|cfg| cfg.touchpad.tap = false);
        s.update_shell_config(|cfg| {
            cfg.launcher.top_inset_auto = true;
            cfg.bar.floating = false;
        });
        true
    });

    let cases = [
        ParentFlow {
            page: SettingsPage::Input,
            query: "drag",
            result_key: "settings-search-result-input-touchpad-tap-and-drag",
            parent_switch: "settings-switch-input-touchpad-tap",
            reason_needle: "Requires Tap-to-Click",
        },
        ParentFlow {
            page: SettingsPage::Launcher,
            query: "custom",
            result_key: "settings-search-result-launcher-top-inset-custom",
            parent_switch: "settings-switch-launcher-top-inset-auto",
            reason_needle: "Automatic top inset from bar",
        },
        ParentFlow {
            page: SettingsPage::Bar,
            query: "margin",
            result_key: "settings-search-result-bar-floating-mx",
            parent_switch: "settings-switch-bar-floating",
            reason_needle: "Requires Floating bar",
        },
    ];
    for flow in cases {
        verify_parent_flow(&mut rt, flow);
    }

    assert!(
        !host.load_input_config().config.touchpad.tap
            && host.shell_config().launcher.top_inset_auto
            && !host.shell_config().bar.floating
    );
}

#[test]
fn tiling_query_surfaces_extensions_layout_picker_with_current_value() {
    let (_host, mut rt) = open_page(SettingsPage::Extensions);
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("tiling");
        true
    });
    let _ = step_expect_frame(&mut rt, "tiling query on Extensions");
    assert!(
        has_key(&rt, "settings-search-result-extensions-window-layouts")
            && has_text_containing(&rt, "Extensions \u{00B7} Layouts")
            && has_key(&rt, "settings-row-extensions-window-layouts")
    );
    click_key(&mut rt, "settings-search-result-extensions-window-layouts");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Extensions);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("settings-choice-extensions-active-layout-toggle")
    );
}

#[test]
fn peak_query_with_hdr_off_stays_discoverable_with_prerequisite_and_toml_guidance() {
    let (_host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|s, _| {
        s.select_display("DP-1");
        s.search_query.replace_text("peak");
        true
    });
    let _ = step_expect_frame(&mut rt, "peak query on HDR-capable DP-1 with HDR off");
    assert!(
        has_key(&rt, "settings-search-result-hdr-open-config-DP-1")
            && has_key(&rt, "settings-row-hdr-open-config-DP-1")
            && has_key(&rt, "displays-hdr-toggle-DP-1")
    );
    assert!(has_text_containing(&rt, "hdr.toml"));
    assert!(rt.inspect_state(|s| !pages::displays::matches_search(s, "autohdr")));

    let _ = rt.update_state(|s, _| {
        s.select_display("eDP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "peak query on non-HDR eDP-1");
    assert!(
        has_key(&rt, "settings-row-hdr-open-config-eDP-1")
            && has_key(&rt, "settings-row-hdr-force-capable-eDP-1")
            && has_text_containing(&rt, "EDID override")
    );
    let non_hdr_results =
        rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("peak")));
    let peak = non_hdr_results
        .iter()
        .find(|r| r.id == "hdr-open-config-eDP-1")
        .expect("missing eDP-1 peak result");
    let parent = peak.parent.as_ref().expect("missing parent dependency");
    assert_eq!(parent.label, "Allow unverified HDR (EDID override)");
    assert_eq!(parent.scroll_key, "settings-row-hdr-force-capable-eDP-1");
    assert_eq!(parent.focus_key, "hdr-force-capable-eDP-1");
}

#[test]
fn enter_escape_and_back_preserve_predictable_focus() {
    let (_host, mut rt) = open_page(SettingsPage::Appearance);
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("tiling");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "search focused with tiling query");
    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    let _ = step_expect_frame(&mut rt, "after Enter in search");
    assert!(has_key(&rt, "settings-search-back"));
    assert!(rt.inspect_state(|s| s.search_query.text.is_empty()));
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("appearance-window-inner-gap")
    );

    click_key(&mut rt, "settings-search-back");
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "tiling");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("settings-search-result-window-inner-gap")
    );

    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    let _ = step_expect_frame(&mut rt, "after Escape clears search");
    assert!(!rt.inspect_state(|s| s.should_close));
    assert_eq!(focused_key(&rt).as_deref(), Some("settings-search"));

    let _ = rt.update_state(|s, _| {
        s.open_choice = Some("test-choice".to_owned());
        true
    });
    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    let _ = step_expect_frame(&mut rt, "after Escape dismisses open choice menu");
    assert!(rt.inspect_state(|s| s.open_choice.is_none() && !s.should_close));

    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    let _ = step_expect_frame(&mut rt, "after second Escape closes window");
    assert!(rt.inspect_state(|s| s.should_close));
}

#[test]
fn unavailable_hardware_exposes_recovery_guidance_in_search_results() {
    let (_host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|s, _| {
        s.displays.backlight.available = false;
        s.displays.ddc_brightness.clear();
        s.bluetooth.available = false;
        s.audio.available = false;
        true
    });

    let cases = [
        (SettingsPage::Displays, "eDP-1", "backlight"),
        (SettingsPage::Displays, "DP-1", "ddc"),
        (SettingsPage::Bluetooth, "eDP-1", "bluetooth unavailable"),
        (SettingsPage::Audio, "eDP-1", "pipewire unavailable"),
    ];
    for (page, connector, query) in cases {
        let _ = rt.update_state(|s, _| {
            s.navigate_to(SettingsPage::Appearance);
            s.select_display(connector);
            s.search_query.replace_text(query);
            true
        });
        let _ = step_expect_frame(&mut rt, query);
        let hit = rt
            .inspect_state(|s| collect_search_results(s, &SearchQuery::parse(query)))
            .into_iter()
            .find(|r| r.page == page && r.unavailable.is_some())
            .unwrap_or_else(|| panic!("missing unavailable hit for `{query}`"));
        click_key(&mut rt, &format!("settings-search-result-{}", hit.id));
        assert_eq!(rt.inspect_state(|s| s.page), page);
        assert!(
            has_key(&rt, &hit.scroll_key),
            "missing scroll_key `{}` for `{query}`",
            hit.scroll_key
        );
        if !hit.focus_key.is_empty() {
            assert!(
                has_key(&rt, &hit.focus_key),
                "missing focus_key `{}` for `{query}`",
                hit.focus_key
            );
            assert_eq!(focused_key(&rt).as_deref(), Some(hit.focus_key.as_str()));
        }
    }
}
