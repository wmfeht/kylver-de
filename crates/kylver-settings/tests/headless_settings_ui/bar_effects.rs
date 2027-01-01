// SPDX-License-Identifier: MIT

use super::*;
use kylver_settings::search::SearchQuery;
use kylver_settings::search_results::collect_search_results;
use kylver_settings::state::SettingRowLink;
use kylver_tokens::{SurfaceEffectsOverride, TypeOverride};

struct CheckCtx<'a> {
    rt: &'a Panel,
    label: &'a str,
}

struct RowExpect<'a> {
    key: &'a str,
    texts: &'a [&'a str],
}

fn bar_el_texts(rt: &Panel, row_key: &str) -> Vec<String> {
    let rect = live_rect(rt, row_key);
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

fn live_rect(rt: &Panel, key: &str) -> [f32; 4] {
    rt.runtime()
        .presented(key)
        .unwrap_or_else(|| panic!("missing presented `{key}`"))
        .0
}

fn seed_inherited_bar_effects(rt: &mut Panel) {
    let _ = rt.update_state(|s, _| {
        s.patch_effects(SurfaceEffectsOverride {
            bar_decoration_effects: Some(true),
            glow_enabled: Some(false),
            shadow_enabled: Some(true),
            bar_glow: Some(true),
            bar_shadow: Some(false),
            ..SurfaceEffectsOverride::default()
        });
        true
    });
}

fn assert_inherited_shadow_glow_copy(ctx: &CheckCtx<'_>) {
    let CheckCtx { rt, label } = *ctx;
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|el| !el.exiting && el.text.as_deref() == Some("SHADOW & GLOW")),
        "{label}: expected SHADOW & GLOW section heading"
    );
    assert!(
        rt.runtime().find("bar-open-appearance").is_some(),
        "{label}: expected Appearance header link"
    );
    let deco_texts = bar_el_texts(rt, "settings-row-bar-decoration-effects");
    assert!(
        deco_texts
            .iter()
            .any(|t| t == "Turn off inheritance to use and edit the saved bar settings."),
        "{label}: unexpected inherit row copy: {deco_texts:?}"
    );
    assert_row_texts(
        ctx,
        RowExpect {
            key: "settings-row-bar-glow",
            texts: &[
                "Apply glow to bar",
                "Saved override: On",
                "Inherited from Window styles:",
                "Off",
            ],
        },
    );
    assert_row_texts(
        ctx,
        RowExpect {
            key: "settings-row-bar-shadow",
            texts: &[
                "Apply shadow to bar",
                "Saved override: Off",
                "Inherited from Window styles:",
                "On",
            ],
        },
    );
}

fn assert_row_texts(ctx: &CheckCtx<'_>, expect: RowExpect<'_>) {
    let texts = bar_el_texts(ctx.rt, expect.key);
    for needle in expect.texts {
        assert!(
            texts.iter().any(|t| t == needle),
            "{}: missing `{needle}` in `{}`: {texts:?}",
            ctx.label,
            expect.key
        );
    }
}

fn assert_switch_right_edges_aligned(ctx: &CheckCtx<'_>) {
    let CheckCtx { rt, label } = *ctx;
    let deco = live_rect(rt, "settings-switch-bar-decoration-effects");
    let glow = live_rect(rt, "settings-switch-bar-glow");
    let shadow = live_rect(rt, "settings-switch-bar-shadow");
    let (deco_r, glow_r, shadow_r) = (deco[0] + deco[2], glow[0] + glow[2], shadow[0] + shadow[2]);
    assert!(
        (deco_r - glow_r).abs() <= 1.0 && (deco_r - shadow_r).abs() <= 1.0,
        "{label}: switch right edges must align (deco={deco_r}, glow={glow_r}, shadow={shadow_r})"
    );
}

fn assert_inherited_columns_and_gap(ctx: &CheckCtx<'_>) {
    let CheckCtx { rt, label } = *ctx;
    let glow_icon = live_rect(rt, "settings-inherit-icon-bar-glow");
    let shadow_icon = live_rect(rt, "settings-inherit-icon-bar-shadow");
    assert!(
        (glow_icon[0] - shadow_icon[0]).abs() <= 0.5,
        "{label}: lock icons must align on x (glow={}, shadow={})",
        glow_icon[0],
        shadow_icon[0]
    );

    let glow_prefix = live_rect(rt, "settings-inherit-prefix-bar-glow");
    let shadow_prefix = live_rect(rt, "settings-inherit-prefix-bar-shadow");
    assert!(
        (glow_prefix[0] - shadow_prefix[0]).abs() <= 0.5,
        "{label}: inherited prefix labels must align on x (glow={}, shadow={})",
        glow_prefix[0],
        shadow_prefix[0]
    );

    let glow_slot = live_rect(rt, "settings-inherit-value-slot-bar-glow");
    let shadow_slot = live_rect(rt, "settings-inherit-value-slot-bar-shadow");
    assert!(
        (glow_slot[0] - shadow_slot[0]).abs() <= 0.5
            && (glow_slot[2] - shadow_slot[2]).abs() <= 0.5,
        "{label}: value slots must share x and width (glow={glow_slot:?}, shadow={shadow_slot:?})"
    );

    for (suffix, switch_key) in [
        ("bar-glow", "settings-switch-bar-glow"),
        ("bar-shadow", "settings-switch-bar-shadow"),
    ] {
        let slot = live_rect(rt, &format!("settings-inherit-value-slot-{suffix}"));
        let value = live_rect(rt, &format!("settings-inherit-value-{suffix}"));
        let switch = live_rect(rt, switch_key);
        assert!(
            value[0] + value[2] <= slot[0] + slot[2] + 0.5,
            "{label}: `{suffix}` value overflows slot (value={value:?}, slot={slot:?})"
        );
        let slot_gap = switch[0] - (slot[0] + slot[2]);
        assert!(
            (slot_gap - 16.0).abs() <= 0.5,
            "{label}: `{suffix}` gap before locked switch must be 16.0 px, got {slot_gap}"
        );
        assert!(
            switch[0] - (value[0] + value[2]) >= 16.0 - 0.5,
            "{label}: `{suffix}` text too close to switch (value={value:?}, switch={switch:?})"
        );
    }
}

fn assert_shadow_glow_within_viewport(ctx: &CheckCtx<'_>, width: f32) {
    let CheckCtx { rt, label } = *ctx;
    for key in [
        "bar-open-appearance",
        "settings-row-bar-decoration-effects",
        "settings-row-bar-glow",
        "settings-row-bar-shadow",
        "settings-switch-bar-decoration-effects",
        "settings-switch-bar-glow",
        "settings-switch-bar-shadow",
        "settings-inherit-icon-bar-glow",
        "settings-inherit-icon-bar-shadow",
        "settings-inherit-prefix-bar-glow",
        "settings-inherit-prefix-bar-shadow",
        "settings-inherit-value-slot-bar-glow",
        "settings-inherit-value-slot-bar-shadow",
        "settings-inherit-value-bar-glow",
        "settings-inherit-value-bar-shadow",
    ] {
        let [x, _, w, h] = live_rect(rt, key);
        assert!(
            x >= 0.0 && w > 0.0 && h > 0.0 && x + w <= width + 1.0,
            "{label}: `{key}` out of bounds x={x} w={w} h={h} viewport_w={width}"
        );
    }
}

fn open_bar_with_look(size: (f32, f32), roundness: f32, font: &str, rail_collapsed: bool) -> Panel {
    let (_host, mut state) = page_state(SettingsPage::Bar);
    if rail_collapsed {
        state.toggle_rail();
    }
    state.patch_theme(ThemeOverride {
        roundness: Some(roundness),
        typography: Some(TypeOverride {
            sans: Some(font.to_owned()),
            mono: Some(font.to_owned()),
            base_size: None,
        }),
        ..ThemeOverride::default()
    });
    let families = state.look.families.clone();
    let mut rt = CpuPanelRuntime::new("org.kylver.Settings.test", state, view, size, 1.0)
        .expect("create GPU-free CpuPanelRuntime");
    let _ = kylver_kit::register_shell_fonts_on_runtime(rt.runtime_mut(), Some(&families));
    rt
}

#[derive(Clone, Copy)]
struct LayoutVariant {
    label: &'static str,
    size: (f32, f32),
    roundness: f32,
    font: &'static str,
    rail_collapsed: bool,
    check_switch_edge: bool,
}

const LAYOUT_VARIANTS: &[LayoutVariant] = &[
    LayoutVariant {
        label: "wide-rounded-inter",
        size: (1440.0, 900.0),
        roundness: 1.0,
        font: "Inter",
        rail_collapsed: false,
        check_switch_edge: true,
    },
    LayoutVariant {
        label: "wide-square-firacode",
        size: (1440.0, 900.0),
        roundness: 0.0,
        font: "FiraCode Nerd Font",
        rail_collapsed: false,
        check_switch_edge: true,
    },
    LayoutVariant {
        label: "compact-rounded-inter",
        size: (760.0, 900.0),
        roundness: 1.0,
        font: "Inter",
        rail_collapsed: true,
        check_switch_edge: true,
    },
    LayoutVariant {
        label: "compact-square-firacode",
        size: (760.0, 900.0),
        roundness: 0.0,
        font: "FiraCode Nerd Font",
        rail_collapsed: true,
        check_switch_edge: true,
    },
    LayoutVariant {
        label: "compact-open-rail-firacode",
        size: (760.0, 900.0),
        roundness: 0.0,
        font: "FiraCode Nerd Font",
        rail_collapsed: false,
        check_switch_edge: false,
    },
    LayoutVariant {
        label: "narrow-square-firacode",
        size: (620.0, 900.0),
        roundness: 0.0,
        font: "FiraCode Nerd Font",
        rail_collapsed: true,
        check_switch_edge: true,
    },
    LayoutVariant {
        label: "narrow-rounded-inter",
        size: (620.0, 900.0),
        roundness: 1.0,
        font: "Inter",
        rail_collapsed: true,
        check_switch_edge: true,
    },
];

fn assert_layout_variant(variant: LayoutVariant) {
    let LayoutVariant {
        label,
        size,
        roundness,
        font,
        rail_collapsed,
        check_switch_edge,
    } = variant;
    let mut rt = open_bar_with_look(size, roundness, font, rail_collapsed);
    seed_inherited_bar_effects(&mut rt);
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "settings-row-bar-shadow");
        true
    });
    step_expect_frame(&mut rt, label);
    let ctx = CheckCtx { rt: &rt, label };
    assert_inherited_shadow_glow_copy(&ctx);
    assert_shadow_glow_within_viewport(&ctx, size.0);
    assert_inherited_columns_and_gap(&ctx);
    if check_switch_edge {
        assert_switch_right_edges_aligned(&ctx);
    }
    if font == "FiraCode Nerd Font" {
        let glow_val = live_rect(&rt, "settings-inherit-value-bar-glow");
        let shadow_val = live_rect(&rt, "settings-inherit-value-bar-shadow");
        assert!(
            glow_val[2] > shadow_val[2] + 5.0,
            "{label}: expected FiraCode mono Off > On width (glow={glow_val:?}, shadow={shadow_val:?})"
        );
    }
    assert_eq!(
        rt.inspect_state(|s| s.look.round(24.0) == 0.0),
        roundness == 0.0,
        "{label}: unexpected switch roundness resolution"
    );
    assert_eq!(
        rt.inspect_state(|s| s.look.round(6.0) == 0.0),
        roundness == 0.0,
        "{label}: unexpected link roundness resolution"
    );
    assert!(
        rt.runtime().live_only_warnings().is_empty(),
        "{label}: unexpected live_only warnings: {:?}",
        rt.runtime().live_only_warnings()
    );
}

#[test]
fn bar_shadow_glow_section_matches_mockup_across_widths_and_corner_modes() {
    for &variant in LAYOUT_VARIANTS {
        assert_layout_variant(variant);
    }
}

#[test]
fn bar_shadow_and_glow_search_results_render_at_wide_and_compact_widths() {
    for (label, size) in [("wide", (1440.0, 900.0)), ("compact", (760.0, 900.0))] {
        let (_host, mut rt) = open_page_at_size(SettingsPage::Bar, size);
        seed_inherited_bar_effects(&mut rt);
        let _ = rt.update_state(|s, _| {
            s.search_query.replace_text("bar shadow");
            true
        });
        step_expect_frame(&mut rt, &format!("bar shadow search {label}"));
        assert!(
            rt.runtime().find("settings-search-results").is_some(),
            "{label}: expected global search results"
        );
        let hits =
            rt.inspect_state(|s| collect_search_results(s, &SearchQuery::parse("bar shadow")));
        let bar_hit = hits
            .iter()
            .find(|h| h.page == SettingsPage::Bar && h.id == "bar-shadow")
            .expect("bar-shadow hit on Bar");
        assert_eq!(bar_hit.destination, "Bar \u{00B7} Shadow & Glow");
        assert_eq!(bar_hit.focus_key, "settings-switch-bar-decoration-effects");
        assert_eq!(bar_hit.current_value, "Overridden by Window styles");
    }
}

#[test]
fn bar_appearance_header_link_round_trips_bidirectionally() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Bar, (1440.0, 900.0));
    rt.runtime_mut().on_key = Some(SettingsState::handle_key);
    seed_inherited_bar_effects(&mut rt);
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "bar-open-appearance");
        true
    });
    step_expect_frame(&mut rt, "bar before Appearance link");

    click_control(&mut rt, "bar-open-appearance", "Bar -> Appearance link");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Appearance);
    assert_focused(&rt, "appearance-open-bar-decoration");

    let _ = rt.key_event(KeyEvent::from(Key::Escape), true, false);
    step_expect_frame(&mut rt, "Escape back to Bar");
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Bar);
    assert_focused(&rt, "bar-open-appearance");

    let _ = rt.update_state(|s, tx| {
        s.search_query.replace_text("bar shadow");
        s.open_setting_row_from(
            SettingRowLink {
                page: SettingsPage::Bar,
                scroll_key: "settings-row-bar-decoration-effects",
                focus_key: "settings-switch-bar-decoration-effects",
            },
            SettingRowLink {
                page: SettingsPage::Appearance,
                scroll_key: "settings-row-appearance-bar-decoration-effects",
                focus_key: "appearance-open-bar-decoration",
            },
            tx,
        );
        true
    });
    step_expect_frame(&mut rt, "opened Bar from Appearance search");
    let _ = rt.update_state(|_, tx| {
        tx.scroll_into_view_in("settings-page-scroll", "bar-open-appearance");
        true
    });
    step_expect_frame(&mut rt, "scroll Appearance link into view");
    click_control(
        &mut rt,
        "bar-open-appearance",
        "Bar Appearance link returns to origin with query",
    );
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Appearance);
    assert_eq!(
        rt.inspect_state(|s| s.search_query.text.clone()),
        "bar shadow"
    );
}

fn assert_focused(rt: &Panel, key: &str) {
    assert!(
        rt.runtime()
            .elements()
            .iter()
            .any(|el| !el.exiting && el.focused && el.key.as_deref() == Some(key)),
        "expected `{key}` focused"
    );
}
