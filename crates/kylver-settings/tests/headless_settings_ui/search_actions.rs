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
            && !has_key(rt, flow.parent_switch)
            && has_text_containing(rt, flow.reason_needle),
        "expected result without page body underneath, and prerequisite reason for `{}`",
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
            reason_needle: "Requires Automatic top inset from bar",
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
fn bar_target_monitor_parent_displays_active_mode_label() {
    let (_host, mut rt) = open_page(SettingsPage::Bar);
    let cases = [
        (
            kylver_services::BarDisplayMode::All,
            "Requires Display on monitors (All monitors)",
        ),
        (
            kylver_services::BarDisplayMode::Primary,
            "Requires Display on monitors (Primary)",
        ),
    ];
    for (mode, expected) in cases {
        let _ = rt.update_state(|s, _| {
            s.set_bar_display_mode(mode);
            s.search_query.replace_text("target monitor");
            true
        });
        let _ = step_expect_frame(&mut rt, expected);
        assert!(
            has_text_containing(&rt, expected),
            "expected `{expected}` in bar search results"
        );
    }

    let _ = rt.update_state(|s, _| {
        s.set_bar_display_mode(kylver_services::BarDisplayMode::Output);
        s.displays.outputs.clear();
        s.search_query.replace_text("target monitor");
        true
    });
    let _ = step_expect_frame(&mut rt, "specific mode with no displays");
    let hits =
        rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("target monitor")));
    let hit = hits
        .iter()
        .find(|r| r.id == "bar-target-monitor")
        .expect("missing bar-target-monitor hit");
    assert!(hit.focus_key.is_empty());
    assert!(
        !has_key(&rt, "settings-choice-settings-bar-display-output-toggle"),
        "expected badge pill instead of choice menu when no displays exist"
    );
}

#[test]
fn transparency_children_expose_parent_when_transparency_is_off() {
    let (_host, mut rt) = open_page(SettingsPage::Appearance);
    let _ = rt.update_state(|s, _| {
        s.set_transparency_enabled(false);
        true
    });
    let queries = [
        ("frosted glass", "frosted-glass"),
        ("background transparency", "bg-transparency"),
        ("raised transparency", "raised-transparency"),
        ("unfocused multiplier", "unfocused-multiplier"),
    ];
    for (query, id) in queries {
        let _ = rt.update_state(|s, _| {
            s.search_query.replace_text(query);
            true
        });
        let _ = step_expect_frame(&mut rt, query);
        let hits = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse(query)));
        let hit = hits
            .iter()
            .find(|r| r.id == id)
            .unwrap_or_else(|| panic!("missing `{id}` hit for `{query}`"));
        let parent = hit.parent.as_ref().expect("missing parent dependency");
        assert_eq!(parent.label, "Transparency effects");
        assert!(!parent.satisfied);
        assert_eq!(parent.state_label.as_ref(), "Off");
        assert_eq!(hit.focus_key, "settings-switch-transparency-enabled");
    }
    click_key(&mut rt, "settings-search-result-unfocused-multiplier");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("settings-switch-transparency-enabled")
    );
}

#[test]
fn tiling_query_surfaces_windows_layout_picker_with_current_value() {
    let (_host, mut rt) = open_page(SettingsPage::Windows);
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("tiling");
        true
    });
    let _ = step_expect_frame(&mut rt, "tiling query on Windows");
    assert!(
        has_key(&rt, "settings-search-result-windows-window-layout")
            && has_text_containing(&rt, "Windows & Workspaces \u{203A} Layout")
            && !has_key(&rt, "settings-row-windows-window-layout")
            && !has_key(&rt, "windows-layout-preview")
    );
    click_key(&mut rt, "settings-search-result-windows-window-layout");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Windows);
    assert!(
        has_key(&rt, "settings-row-windows-window-layout")
            && has_key(&rt, "windows-layout-preview")
    );
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("settings-choice-windows-active-layout-toggle")
    );
}

struct PeakOpenCase {
    connector: &'static str,
    expected_focus: &'static str,
}

fn assert_peak_result_opens_and_reveals(rt: &mut Panel, case: PeakOpenCase) {
    let connector = case.connector;
    let _ = rt.update_state(|s, tx| {
        s.select_display(connector);
        s.search_query.replace_text("peak");
        tx.scroll_to_y("settings-page-scroll", 0.0);
        true
    });
    let _ = step_expect_frame(rt, &format!("peak query on {connector} before open"));
    click_key(
        rt,
        &format!("settings-search-result-hdr-open-config-{connector}"),
    );
    assert!(rt.inspect_state(|s| s.search_query.text.is_empty()));
    assert!(
        has_key(rt, &format!("settings-row-hdr-open-config-{connector}"))
            && has_key(rt, &format!("hdr-open-config-{connector}-btn"))
    );
    assert_eq!(focused_key(rt).as_deref(), Some(case.expected_focus));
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
            && !has_key(&rt, "settings-row-hdr-open-config-DP-1")
            && !has_key(&rt, "displays-hdr-toggle-DP-1")
    );
    assert!(has_text_containing(&rt, "hdr.toml"));
    assert!(rt.inspect_state(|s| !pages::displays::matches_search(s, "autohdr")));

    for companion in ["peak hdr", "hdr peak luminance"] {
        let hits = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse(companion)));
        assert!(
            hits.iter().any(|r| r.id == "hdr-open-config-DP-1"),
            "missing DP-1 peak hit for `{companion}`"
        );
    }

    let _ = rt.update_state(|s, _| {
        s.select_display("eDP-1");
        true
    });
    let _ = step_expect_frame(&mut rt, "peak query on non-HDR eDP-1");
    assert!(
        has_key(&rt, "settings-search-result-hdr-open-config-eDP-1")
            && !has_key(&rt, "settings-row-hdr-open-config-eDP-1")
            && !has_key(&rt, "settings-row-hdr-force-capable-eDP-1")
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

    assert_peak_result_opens_and_reveals(
        &mut rt,
        PeakOpenCase {
            connector: "DP-1",
            expected_focus: "displays-hdr-toggle-DP-1",
        },
    );
    assert_peak_result_opens_and_reveals(
        &mut rt,
        PeakOpenCase {
            connector: "eDP-1",
            expected_focus: "hdr-force-capable-eDP-1",
        },
    );
}

#[test]
fn peak_query_reflects_staged_and_pending_hdr_states() {
    let (_host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|s, _| {
        s.select_display("DP-1");
        s.update_display_draft("DP-1", |out| out.hdr_enabled = true);
        true
    });
    let staged = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("peak")));
    let staged_hit = staged
        .iter()
        .find(|r| r.id == "hdr-open-config-DP-1")
        .expect("missing staged DP-1 peak hit");
    assert_eq!(staged_hit.current_value, "Staged on \u{00B7} hdr.toml");
    let staged_parent = staged_hit.parent.as_ref().expect("missing staged parent");
    assert_eq!(staged_parent.state_label.as_ref(), "Staged on");
    assert!(staged_parent.reason.contains("Apply display changes"));

    let _ = rt.update_state(|s, _| {
        for out in s
            .displays
            .outputs
            .iter_mut()
            .chain(s.display_draft_outputs.iter_mut())
            .filter(|o| o.name == "DP-1")
        {
            out.hdr_enabled = true;
            out.hdr_revert_remaining_secs = Some(10);
        }
        true
    });
    let pending = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("peak")));
    let pending_hit = pending
        .iter()
        .find(|r| r.id == "hdr-open-config-DP-1")
        .expect("missing pending DP-1 peak hit");
    assert_eq!(pending_hit.current_value, "Pending \u{00B7} hdr.toml");
    let pending_parent = pending_hit.parent.as_ref().expect("missing pending parent");
    assert_eq!(pending_parent.state_label.as_ref(), "Pending");
    assert!(pending_parent.reason.contains("15-second safety timer"));
}

#[test]
fn non_hdr_display_hdr_toggle_hit_focuses_override_switch() {
    let (_host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|s, _| {
        s.select_display("eDP-1");
        s.search_query.replace_text("hdr");
        true
    });
    let _ = step_expect_frame(&mut rt, "hdr query on non-HDR eDP-1");
    let hits = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("hdr")));
    let hdr_hit = hits
        .iter()
        .find(|r| r.id == "displays-hdr-eDP-1")
        .expect("missing displays-hdr-eDP-1 hit");
    let parent = hdr_hit.parent.as_ref().expect("missing EDID parent dep");
    assert_eq!(parent.label, "Allow unverified HDR (EDID override)");
    assert_eq!(hdr_hit.focus_key, "hdr-force-capable-eDP-1");

    click_key(&mut rt, "settings-search-result-displays-hdr-eDP-1");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Displays);
    assert_eq!(focused_key(&rt).as_deref(), Some("hdr-force-capable-eDP-1"));

    let _ = rt.update_state(|s, _| {
        s.update_display_draft("eDP-1", |out| out.enabled = false);
        true
    });
    let disabled_hits = rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("hdr")));
    let disabled_hit = disabled_hits
        .iter()
        .find(|r| r.id == "displays-hdr-eDP-1")
        .expect("missing disabled displays-hdr-eDP-1 hit");
    assert!(disabled_hit.focus_key.is_empty());
    assert!(disabled_hit.parent.is_none());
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
        Some("settings-choice-windows-active-layout-toggle")
    );

    click_key(&mut rt, "settings-search-back");
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "tiling");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("settings-search-result-windows-window-layout")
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
fn search_focused_escape_and_back_shortcuts_preserve_focus() {
    let (_host, mut rt) = open_page(SettingsPage::Appearance);
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);

    let _ = step_expect_frame(&mut rt, "initial frame");
    click_key(&mut rt, "settings-search");
    assert_eq!(focused_key(&rt).as_deref(), Some("settings-search"));
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("tiling");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "focused search with tiling query");
    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    let _ = step_expect_frame(&mut rt, "Escape clears focused non-empty search");
    assert!(rt.inspect_state(|s| s.search_query.text.is_empty() && !s.should_close));
    assert_eq!(focused_key(&rt).as_deref(), Some("settings-search"));

    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("tiling");
        s.search_query.focused = true;
        true
    });
    let _ = step_expect_frame(&mut rt, "re-entered tiling query");
    let _ = rt.key_event(KeyEvent::from(Key::Enter), true, false);
    let _ = step_expect_frame(&mut rt, "Enter opens first result");
    assert!(rt.inspect_state(|s| s.search_return().is_some()));

    let alt_left = KeyEvent {
        key: Key::Left,
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    };
    let _ = rt.key_event(alt_left, true, false);
    let _ = step_expect_frame(&mut rt, "Alt+Left returns to search");
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "tiling");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("settings-search-result-windows-window-layout")
    );

    click_key(&mut rt, "settings-search-result-windows-window-layout");
    let _ = rt.key_event(KeyEvent::from(Key::BrowserBack), true, false);
    let _ = step_expect_frame(&mut rt, "BrowserBack returns to search");
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "tiling");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("settings-search-result-windows-window-layout")
    );

    click_key(&mut rt, "settings-search-result-windows-window-layout");
    click_key(&mut rt, "settings-search");
    assert_eq!(focused_key(&rt).as_deref(), Some("settings-search"));
    assert!(rt.inspect_state(|s| s.search_query.text.is_empty() && s.search_return().is_some()));
    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    let _ = step_expect_frame(&mut rt, "Escape on empty focused search returns");
    assert!(!rt.inspect_state(|s| s.should_close));
    assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "tiling");
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some("settings-search-result-windows-window-layout")
    );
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
