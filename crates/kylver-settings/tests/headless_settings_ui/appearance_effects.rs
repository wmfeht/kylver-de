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

fn assert_single_transparency_copy(rt: &Panel, label: &str) {
    for needle in [
        "Per-application transparency rules",
        "Windows without a rule stay opaque with no blur.",
        "[hdr]",
        "No rules",
    ] {
        assert_eq!(
            live_text_count(rt, needle),
            1,
            "{label}: `{needle}` must appear exactly once"
        );
    }
}

struct DisclosureVariant<'a> {
    label: &'a str,
    size: (f32, f32),
    roundness: f32,
    mono: &'a str,
}

fn verify_disclosure_variant(spec: DisclosureVariant<'_>) {
    let DisclosureVariant {
        label,
        size,
        roundness,
        mono,
    } = spec;
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, size);
    let _ = rt.update_state(|s, _| {
        s.patch_theme(ThemeOverride {
            roundness: Some(roundness),
            typography: Some(TypeOverride {
                sans: Some(mono.to_owned()),
                mono: Some(mono.to_owned()),
                base_size: None,
            }),
            ..ThemeOverride::default()
        });
        s.search_query.replace_text("hdr");
        true
    });
    step_expect_frame(&mut rt, &format!("{label}: hdr search expanded"));
    assert_eq!(
        rt.inspect_state(|s| s.look.round(8.0)) > 0.0,
        roundness > 0.0
    );
    assert!(
        rt.runtime()
            .find(&disclosure_content_key("appearance-per-app-transparency"))
            .is_some()
    );
    assert_single_transparency_copy(&rt, label);

    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "appearance-trans-rule-add-toggle");
        true
    });
    step_expect_frame(&mut rt, &format!("{label}: scroll add button into view"));
    click_control(
        &mut rt,
        "appearance-trans-rule-add-toggle",
        &format!("{label}: open inline rule editor"),
    );
    assert!(rt.runtime().find("appearance-trans-rule-form").is_some());
    click_control(
        &mut rt,
        "appearance-trans-rule-add-toggle",
        &format!("{label}: cancel inline rule editor"),
    );
    assert!(rt.runtime().find("appearance-trans-rule-form").is_none());

    click_control(
        &mut rt,
        &disclosure_trigger_key("appearance-per-app-transparency"),
        &format!("{label}: collapse disclosure while searching"),
    );
    assert!(
        rt.runtime()
            .find(&disclosure_content_key("appearance-per-app-transparency"))
            .is_none()
    );
    assert_eq!(live_text_count(&rt, "No rules"), 1);

    let _ = rt.update_state(|s, _| {
        s.search_query.clear();
        true
    });
    step_expect_frame(&mut rt, &format!("{label}: cleared search collapsed"));
    click_control(
        &mut rt,
        &disclosure_trigger_key("appearance-per-app-transparency"),
        &format!("{label}: expand disclosure after clearing search"),
    );
    assert_single_transparency_copy(&rt, &format!("{label} cleared"));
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

fn assert_bar_keyboard_return(rt: &mut Panel, key_ev: KeyEvent, label: &str) {
    click_control(rt, "appearance-open-bar-decoration", label);
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Bar);
    let _ = rt.key_event(key_ev, true, false);
    step_expect_frame(rt, &format!("{label}: return"));
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Appearance);
    assert_eq!(
        live_focused_key(rt).as_deref(),
        Some("appearance-open-bar-decoration")
    );
}

#[test]
fn bar_shadow_glow_summary_shows_source_states_preserves_values_and_returns_via_keyboard() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (SETTINGS_WIDTH, 1800.0));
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

    assert_bar_keyboard_return(&mut rt, KeyEvent::from(Key::Escape), "Escape return");
    assert!(!rt.inspect_state(|s| s.should_close));
    let alt_left = KeyEvent {
        key: Key::Left,
        mods: Mods {
            alt: true,
            ..Mods::default()
        },
    };
    assert_bar_keyboard_return(&mut rt, alt_left, "Alt+Left return");

    let _ = rt.update_state(|s, _| {
        s.set_bar_background(BarBackgroundMode::Transparent);
        true
    });
    step_expect_frame(&mut rt, "transparent bar hides shadow and glow");
    assert_row_contains_all(
        &rt,
        "settings-row-appearance-bar-decoration-effects",
        &["Hidden (Transparent)"],
    );
}
