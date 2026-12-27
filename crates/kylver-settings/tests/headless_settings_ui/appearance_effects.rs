// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::BarBackgroundMode;
use kylver_settings::controls::{disclosure_content_key, disclosure_trigger_key};
use kylver_tokens::{SurfaceEffectsOverride, TypeOverride};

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

fn open_disclosure_variant(spec: &DisclosureVariant<'_>) -> Panel {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, spec.size);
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
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 2600.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);
    enable_default_inherited_bar_effects(&mut rt);
    assert_row_contains_all(
        &rt,
        "settings-row-appearance-bar-decoration-effects",
        &[
            "Inherited from Default \u{00B7} Floating",
            "Shadow",
            "Glow",
            "On",
            "Off",
            "Open in Bar",
        ],
    );

    let _ = rt.update_state(|s, _| {
        s.set_decoration("kylver.neon");
        s.patch_effects(SurfaceEffectsOverride {
            shell_inherit_decorations: Some(false),
            bar_decoration_effects: Some(true),
            shadow_enabled: Some(false),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
    step_expect_frame(&mut rt, "inherited from Neon with shadow off");
    assert_row_contains_all(
        &rt,
        "settings-row-appearance-bar-decoration-effects",
        &["Inherited from Neon"],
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

#[test]
fn open_in_bar_during_active_search_clears_on_bar_and_restores_on_keyboard_return() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 1800.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);
    let _ = rt.update_state(|s, _| {
        s.search_query.replace_text("bar shadow");
        true
    });
    step_expect_frame(&mut rt, "appearance filtered to bar shadow");

    for (ev, label) in [
        (KeyEvent::from(Key::Escape), "Escape with active search"),
        (alt_left_event(), "Alt+Left with active search"),
        (
            KeyEvent::from(Key::BrowserBack),
            "BrowserBack with active search",
        ),
    ] {
        click_control(&mut rt, "appearance-open-bar-decoration", label);
        assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Bar);
        assert_eq!(rt.inspect_state(|s| s.search_query.text.clone()), "");
        let _ = rt.key_event(ev, true, false);
        step_expect_frame(&mut rt, &format!("{label}: return"));
        assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Appearance);
        assert_eq!(
            rt.inspect_state(|s| s.search_query.text.clone()),
            "bar shadow"
        );
        assert_eq!(
            live_focused_key(&rt).as_deref(),
            Some("appearance-open-bar-decoration")
        );
    }
    assert!(!rt.inspect_state(|s| s.should_close));
}
