// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::BarBackgroundMode;
use kylver_settings::controls::{disclosure_content_key, disclosure_trigger_key};
use kylver_settings::state::SettingRowLink;
use kylver_tokens::{SurfaceEffectsOverride, TypeOverride};
use rune::{Cx, El, ScrollSpec, col};

fn live_text_count(rt: &Panel, needle: &str) -> usize {
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting && el.text.as_deref().is_some_and(|t| t.contains(needle)))
        .count()
}

fn live_texts_in_row(rt: &Panel, row_key: &str) -> Vec<String> {
    let rect = rt
        .runtime()
        .presented(row_key)
        .unwrap_or_else(|| panic!("missing row `{row_key}`"))
        .0;
    rt.runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter(|el| {
            let [x, y, w, h] = el.rect;
            let (cx, cy) = (x + w * 0.5, y + h * 0.5);
            cx >= rect[0] && cx <= rect[0] + rect[2] && cy >= rect[1] && cy <= rect[1] + rect[3]
        })
        .filter_map(|el| el.text)
        .collect()
}

fn live_focused_key(rt: &Panel) -> Option<String> {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.focused)
        .and_then(|el| el.key)
}

fn assert_single_transparency_copy(rt: &Panel, spec: &DisclosureVariant<'_>) {
    for needle in [
        "Per-application transparency rules",
        "Windows without a rule stay opaque with no blur.",
        "[hdr]",
        "No rules",
    ] {
        assert_eq!(
            live_text_count(rt, needle),
            1,
            "{}: `{needle}` must appear exactly once",
            spec.label
        );
    }
}

struct DisclosureVariant<'a> {
    label: &'a str,
    size: (f32, f32),
    roundness: f32,
    mono: &'a str,
}

fn appearance_page_view(state: &SettingsState, _cx: &mut Cx<SettingsState>) -> El {
    let mut menu_layer = Vec::new();
    let content = pages::appearance::build(state, &mut menu_layer);
    col()
        .key("settings-page-scroll")
        .w_full()
        .h_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .children(content)
        .children(menu_layer)
}

fn open_appearance_page_at_size(size: (f32, f32)) -> Panel {
    let (_host, state) = page_state(SettingsPage::Appearance);
    CpuPanelRuntime::new(
        "org.kylver.Settings.test",
        state,
        appearance_page_view,
        size,
        1.0,
    )
    .expect("create GPU-free CpuPanelRuntime")
}

fn open_disclosure_variant(spec: &DisclosureVariant<'_>) -> Panel {
    let mut rt = open_appearance_page_at_size(spec.size);
    let _ = rt.update_state(|s, _| {
        s.patch_theme(ThemeOverride {
            roundness: Some(spec.roundness),
            typography: Some(TypeOverride {
                sans: Some(spec.mono.to_owned()),
                mono: Some(spec.mono.to_owned()),
                base_size: None,
            }),
            ..ThemeOverride::default()
        });
        s.search_query.replace_text("hdr");
        true
    });
    step_expect_frame(&mut rt, &format!("{}: hdr search expanded", spec.label));
    assert_eq!(
        rt.inspect_state(|s| s.look.round(8.0)) > 0.0,
        spec.roundness > 0.0
    );
    assert!(
        rt.runtime()
            .find(&disclosure_content_key("appearance-per-app-transparency"))
            .is_some()
    );
    assert_single_transparency_copy(&rt, spec);
    rt
}

fn assert_inline_rule_editor_toggle(rt: &mut Panel, spec: &DisclosureVariant<'_>) {
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "appearance-trans-rule-add-toggle");
        true
    });
    step_expect_frame(rt, &format!("{}: scroll add button into view", spec.label));
    click_control(
        rt,
        "appearance-trans-rule-add-toggle",
        &format!("{}: open inline rule editor", spec.label),
    );
    assert!(rt.runtime().find("appearance-trans-rule-form").is_some());
    click_control(
        rt,
        "appearance-trans-rule-add-toggle",
        &format!("{}: cancel inline rule editor", spec.label),
    );
    assert!(rt.runtime().find("appearance-trans-rule-form").is_none());
}

fn assert_collapse_and_clear_disclosure(rt: &mut Panel, spec: &DisclosureVariant<'_>) {
    click_control(
        rt,
        &disclosure_trigger_key("appearance-per-app-transparency"),
        &format!("{}: collapse disclosure while searching", spec.label),
    );
    assert!(
        rt.runtime()
            .find(&disclosure_content_key("appearance-per-app-transparency"))
            .is_none()
    );
    assert_eq!(live_text_count(rt, "No rules"), 1);

    let _ = rt.update_state(|s, _| {
        s.search_query.clear();
        true
    });
    step_expect_frame(rt, &format!("{}: cleared search collapsed", spec.label));
    click_control(
        rt,
        &disclosure_trigger_key("appearance-per-app-transparency"),
        &format!("{}: expand disclosure after clearing search", spec.label),
    );
    assert_single_transparency_copy(rt, spec);
}

fn verify_disclosure_variant(spec: DisclosureVariant<'_>) {
    let mut rt = open_disclosure_variant(&spec);
    assert_inline_rule_editor_toggle(&mut rt, &spec);
    assert_collapse_and_clear_disclosure(&mut rt, &spec);
}

#[test]
fn transparency_disclosure_renders_single_heading_description_and_preserves_editor() {
    verify_disclosure_variant(DisclosureVariant {
        label: "rounded-inter",
        size: (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        roundness: 1.0,
        mono: "Inter",
    });
    verify_disclosure_variant(DisclosureVariant {
        label: "square-firacode",
        size: (MIN_WIDTH, MIN_HEIGHT),
        roundness: 0.0,
        mono: "FiraCode Nerd Font",
    });
}

fn enable_default_inherited_bar_effects(rt: &mut Panel) {
    let _ = rt.update_state(|s, _| {
        s.update_shell_config(|cfg| cfg.bar.floating = true);
        s.patch_effects(SurfaceEffectsOverride {
            shell_inherit_decorations: Some(true),
            glow_enabled: Some(false),
            shadow_enabled: Some(true),
            shadow_blur: Some(27.0),
            shadow_spread: Some(4.0),
            shadow_offset_y: Some(-6.0),
            bar_shadow: Some(true),
            glow_blur: Some(15.0),
            glow_spread: Some(3.0),
            bar_glow: Some(true),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    step_expect_frame(rt, "inherited from Default floating");
}

fn dock_search_hit(rt: &mut Panel) -> kylver_settings::search_results::SearchResult {
    use kylver_settings::search::SearchQuery;
    use kylver_settings::search_results::collect_search_results;
    rt.inspect_state(|s| {
        collect_search_results(s, &SearchQuery::parse("dock at rest"))
            .into_iter()
            .find(|hit| hit.id == "dock-window-style")
            .expect("dock window style search result")
    })
}

#[test]
fn dock_window_style_preserves_other_effects_at_narrow_width() {
    let mut rt = open_appearance_page_at_size((360.0, MIN_HEIGHT));
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("dock window style");
        true
    });
    enable_default_inherited_bar_effects(&mut rt);
    let mut expected = rt.inspect_state(|s| s.theme_snapshot.tokens.effects);
    assert!(expected.dock_use_at_rest);
    assert_eq!(dock_search_hit(&mut rt).current_value, "At rest");
    assert_row_contains_all(
        &rt,
        "settings-row-dock-window-style",
        &["Dock window style", "Focused", "At rest"],
    );
    for (index, label) in [(0, "Focused"), (1, "At rest")] {
        let key = format!("dock-window-style-{index}");
        let [x, _, w, _] = rt.runtime().presented(&key).expect("segment").0;
        assert!(x >= 0.0 && x + w <= 360.0);
        click_control(&mut rt, &key, label);
        expected.dock_use_at_rest = index == 1;
        rt.inspect_state(|s| assert_eq!(s.theme_snapshot.tokens.effects, expected));
        let hit = dock_search_hit(&mut rt);
        assert_eq!(hit.current_value, label);
        assert_eq!(hit.focus_key, key);
    }
}

#[test]
fn dock_window_style_shows_saved_choice_and_prerequisite() {
    let mut rt = open_appearance_page_at_size((360.0, MIN_HEIGHT));
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("dock window style");
        s.patch_effects(SurfaceEffectsOverride {
            shell_inherit_decorations: Some(false),
            dock_use_at_rest: Some(false),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    step_expect_frame(&mut rt, "dock prerequisite");
    let hit = dock_search_hit(&mut rt);
    assert_eq!(hit.focus_key, "settings-switch-shell-inherit-decorations");
    let parent = hit.parent.expect("shell inheritance prerequisite");
    assert!(!parent.satisfied);
    assert_row_contains_all(
        &rt,
        "settings-row-dock-window-style",
        &["Focused", &parent.reason],
    );
    click_control(&mut rt, &hit.focus_key, "enable shell decorations");
    assert_eq!(dock_search_hit(&mut rt).focus_key, "dock-window-style-0");
}

fn assert_saved_effect_values(rt: &mut Panel) {
    rt.inspect_state(|s| {
        let fx = &s.theme_snapshot.tokens.effects;
        assert_eq!(
            (fx.shadow_blur, fx.shadow_spread, fx.shadow_offset_y),
            (27.0, 4.0, -6.0)
        );
        assert_eq!((fx.glow_blur, fx.glow_spread), (15.0, 3.0));
        assert!(fx.bar_shadow && fx.bar_glow);
    });
}

fn assert_row_contains_all(rt: &Panel, row_key: &str, expected: &[&str]) {
    let texts = live_texts_in_row(rt, row_key);
    for needle in expected {
        assert!(
            texts.iter().any(|t| t == needle),
            "expected `{needle}` in `{row_key}`, got {texts:?}"
        );
    }
}

struct BarReturnCheck {
    key_ev: KeyEvent,
    label: &'static str,
}

fn assert_bar_keyboard_return(rt: &mut Panel, check: BarReturnCheck) {
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "appearance-open-bar-decoration");
        true
    });
    step_expect_frame(rt, &format!("{}: scroll into view", check.label));
    click_control(rt, "appearance-open-bar-decoration", check.label);
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Bar);
    let _ = rt.key_event(check.key_ev, true, false);
    step_expect_frame(rt, &format!("{}: return", check.label));
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Appearance);
    assert_eq!(
        live_focused_key(rt).as_deref(),
        Some("appearance-open-bar-decoration")
    );
}

fn alt_left_event() -> KeyEvent {
    KeyEvent {
        key: Key::Left,
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    }
}

fn live_text_y(rt: &Panel, needle: &str) -> f32 {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.text.as_deref() == Some(needle))
        .unwrap_or_else(|| panic!("missing text `{needle}`"))
        .rect[1]
}

#[test]
fn appearance_section_order_groups_theme_library_and_places_decoration_pack_last() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 2600.0));
    step_expect_frame(&mut rt, "appearance full section order");

    let theme_y = live_text_y(&rt, "THEME");
    let library_y = live_text_y(&rt, "THEME LIBRARY");
    let text_y = live_text_y(&rt, "TEXT");
    let effects_y = live_text_y(&rt, "WINDOW EFFECTS");
    let pack_y = live_text_y(&rt, "WINDOW DECORATION PACK");

    assert!(theme_y < library_y, "THEME LIBRARY must follow THEME");
    assert!(library_y < text_y, "THEME LIBRARY must precede TEXT");
    assert!(
        text_y < effects_y,
        "WINDOW EFFECTS must follow earlier sections"
    );
    assert!(
        effects_y < pack_y,
        "WINDOW DECORATION PACK must follow WINDOW EFFECTS"
    );
    assert_eq!(live_text_count(&rt, "PER-APP TRANSPARENCY RULES"), 0);
}

fn assert_transparent_bar_summary(rt: &mut Panel) {
    let _ = rt.update_state(|s, _| {
        s.set_bar_background(BarBackgroundMode::Transparent);
        true
    });
    step_expect_frame(rt, "transparent bar hides shadow and glow");
    let trans_texts = live_texts_in_row(rt, "settings-row-appearance-bar-decoration-effects");
    assert!(
        trans_texts
            .iter()
            .any(|t| t == "Bar background is transparent"),
        "expected distinct subtitle in transparent state, got {trans_texts:?}"
    );
    assert_eq!(
        trans_texts
            .iter()
            .filter(|t| t.as_str() == "Hidden (Transparent)")
            .count(),
        1,
        "Hidden (Transparent) must not be duplicated: {trans_texts:?}"
    );
    assert_saved_effect_values(rt);
}

#[test]
fn bar_shadow_glow_summary_shows_source_states_preserves_values_and_returns_via_keyboard() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 2800.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);
    enable_default_inherited_bar_effects(&mut rt);
    assert_row_contains_all(
        &rt,
        "settings-row-appearance-bar-decoration-effects",
        &[
            "Inherited from Window styles \u{00B7} Floating",
            "Shadow",
            "Glow",
            "On",
            "Off",
            "Open in Bar",
        ],
    );

    let _ = rt.update_state(|s, _| {
        s.set_decoration("kylver.left");
        s.patch_effects(SurfaceEffectsOverride {
            shell_inherit_decorations: Some(false),
            bar_decoration_effects: Some(true),
            shadow_enabled: Some(false),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    step_expect_frame(&mut rt, "inherited from Window styles with shadow off");
    assert_row_contains_all(
        &rt,
        "settings-row-appearance-bar-decoration-effects",
        &["Inherited from Window styles"],
    );
    assert_saved_effect_values(&mut rt);

    for check in [
        BarReturnCheck {
            key_ev: KeyEvent::from(Key::Escape),
            label: "Escape return",
        },
        BarReturnCheck {
            key_ev: alt_left_event(),
            label: "Alt+Left return",
        },
        BarReturnCheck {
            key_ev: KeyEvent::from(Key::BrowserBack),
            label: "BrowserBack return",
        },
    ] {
        assert_bar_keyboard_return(&mut rt, check);
    }
    assert!(!rt.inspect_state(|s| s.should_close));
    assert_transparent_bar_summary(&mut rt);
}

fn bar_return_cases() -> [(KeyEvent, &'static str); 3] {
    [
        (KeyEvent::from(Key::Escape), "Escape with active search"),
        (alt_left_event(), "Alt+Left with active search"),
        (
            KeyEvent::from(Key::BrowserBack),
            "BrowserBack with active search",
        ),
    ]
}

fn assert_global_search_view(rt: &mut Panel, expected_query: &str, label: &str) {
    assert_eq!(
        rt.inspect_state(|s| s.search_query.text.clone()),
        expected_query,
        "{label}: unexpected search query"
    );
    assert!(
        rt.runtime().find("settings-search-results").is_some(),
        "{label}: global search results view must be mounted"
    );
    assert!(
        rt.runtime()
            .find("appearance-open-bar-decoration")
            .is_none(),
        "{label}: page body must not render underneath global search results"
    );
}

fn assert_page_with_search_return(
    rt: &mut Panel,
    expected_page: SettingsPage,
    expected_focus: &str,
    label: &str,
) {
    let (page, query, has_return) = rt.inspect_state(|s| {
        (
            s.page,
            s.search_query.text.clone(),
            s.search_return().is_some(),
        )
    });
    assert_eq!(
        (page, query.as_str(), has_return),
        (expected_page, "", true),
        "{label}: unexpected page/query/search_return state"
    );
    assert_eq!(
        live_focused_key(rt).as_deref(),
        Some(expected_focus),
        "{label}: unexpected focused control"
    );
}

fn assert_link_return_restores_query_and_search_view(rt: &mut Panel, ev: &KeyEvent, label: &str) {
    let bar_link = SettingRowLink {
        page: SettingsPage::Bar,
        scroll_key: "settings-row-bar-decoration-effects",
        focus_key: "settings-switch-bar-decoration-effects",
    };
    let origin = SettingRowLink {
        page: SettingsPage::Appearance,
        scroll_key: "settings-row-appearance-bar-decoration-effects",
        focus_key: "appearance-open-bar-decoration",
    };
    let _ = rt.update_state(|s, tx| {
        s.search_query.replace_text("bar shadow");
        s.open_setting_row_from(bar_link, origin, tx);
        true
    });
    step_expect_frame(rt, &format!("{label}: open bar directly"));
    assert_eq!(
        rt.inspect_state(|s| (s.page, s.search_query.text.clone())),
        (SettingsPage::Bar, String::new())
    );

    let _ = rt.key_event(ev.clone(), true, false);
    step_expect_frame(rt, &format!("{label}: direct return"));
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Appearance);
    assert_global_search_view(rt, "bar shadow", &format!("{label}: direct return"));
}

fn assert_search_to_bar_double_return(rt: &mut Panel, ev: &KeyEvent, label: &str) {
    let result_key = "settings-search-result-appearance-bar-decoration-effects";
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("bar shadow");
        true
    });
    step_expect_frame(rt, &format!("{label}: search bar shadow"));
    assert_global_search_view(rt, "bar shadow", label);

    click_control(rt, result_key, &format!("{label}: open search result"));
    assert_page_with_search_return(
        rt,
        SettingsPage::Appearance,
        "appearance-open-bar-decoration",
        &format!("{label}: opened search result"),
    );

    click_control(rt, "appearance-open-bar-decoration", label);
    assert_eq!(
        rt.inspect_state(|s| (
            s.page,
            s.search_query.text.clone(),
            s.search_return().is_some()
        )),
        (SettingsPage::Bar, String::new(), true)
    );

    let _ = rt.key_event(ev.clone(), true, false);
    step_expect_frame(rt, &format!("{label}: return to appearance"));
    assert_page_with_search_return(
        rt,
        SettingsPage::Appearance,
        "appearance-open-bar-decoration",
        &format!("{label}: return to appearance"),
    );

    let _ = rt.key_event(ev.clone(), true, false);
    step_expect_frame(rt, &format!("{label}: return to search results"));
    assert_global_search_view(rt, "bar shadow", &format!("{label}: return to search"));
    assert_eq!(live_focused_key(rt).as_deref(), Some(result_key));
}

#[test]
fn open_in_bar_during_active_search_clears_on_bar_and_restores_on_keyboard_return() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 1800.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);

    for (ev, label) in bar_return_cases() {
        assert_link_return_restores_query_and_search_view(&mut rt, &ev, label);
        assert_search_to_bar_double_return(&mut rt, &ev, label);
    }
    assert!(!rt.inspect_state(|s| s.should_close));
}
