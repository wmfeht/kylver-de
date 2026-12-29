// SPDX-License-Identifier: MIT

use kylver_services::ThemeOwnership;
use kylver_settings::{KylverSettingsHost, SettingsPage};
use kylver_tokens::{
    BorderEdges, StyleColorRef, WindowStyleField, WindowStyleState, resolve_window_style,
};

use super::{Arc, InMemorySettingsHost, Panel, open_page_at_size, step_expect_frame};

fn has_key(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .into_iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn has_text_containing(rt: &Panel, needle: &str) -> bool {
    rt.runtime()
        .elements()
        .into_iter()
        .any(|el| !el.exiting && el.text.as_deref().is_some_and(|t| t.contains(needle)))
}

fn step(rt: &mut Panel) {
    step_expect_frame(rt, "window_styles");
}

fn assert_cross_link_opens_window_styles(rt: &mut Panel) {
    let cross_link_keys = [
        "windows-styles-section",
        "settings-row-windows-window-styles",
        "windows-open-window-styles",
    ];
    assert!(cross_link_keys.iter().all(|k| has_key(rt, k)));
    assert!(has_text_containing(rt, "Theme defaults"));
    super::click_control(rt, "windows-open-window-styles", "open window styles");
    step(rt);
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::WindowStyles);
    let page_keys = [
        "window-styles-header-theme",
        "window-styles-states-section",
        "window-styles-preview-strip",
        "window-styles-border-card",
        "window-styles-glow-card",
        "window-styles-shadow-card",
    ];
    assert!(page_keys.iter().all(|k| has_key(rt, k)));
    assert!(!has_key(rt, "window-styles-back-overview"));
    assert!(has_text_containing(rt, "All values follow"));
}

#[test]
fn window_styles_page_and_cross_link_preserve_other_layers() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Windows, (1440.0, 900.0));
    step(&mut rt);
    assert_cross_link_opens_window_styles(&mut rt);

    let _ = rt.update_state(|s, _| {
        s.set_window_style_border_color(StyleColorRef::token("border.accent"));
        s.set_window_style_border_edges(BorderEdges::Bottom);
        true
    });
    step(&mut rt);
    let dragging = resolve_window_style(WindowStyleState::Dragging, &host.theme_snapshot().tokens);
    assert_eq!(
        dragging.border.color_ref,
        StyleColorRef::token("border.accent")
    );
    assert_eq!(
        (
            dragging.border.edges,
            dragging.border.edges.widths(dragging.border.thickness),
            dragging.glow_enabled,
        ),
        (BorderEdges::Bottom, [0.0, 0.0, 3.0, 0.0], false)
    );
    assert!(
        (dragging.shadows[0].opacity - 0.30).abs() < 1e-4
            && has_text_containing(&rt, "2 values are overridden")
            && has_key(&rt, "window-styles-reset-state")
    );

    let _ = rt.update_state(|s, _| {
        s.reset_window_style_field(WindowStyleField::BorderEdges);
        true
    });
    step(&mut rt);
    assert_eq!(
        resolve_window_style(WindowStyleState::Dragging, &host.theme_snapshot().tokens)
            .border
            .edges,
        BorderEdges::Top
    );
    assert!(has_text_containing(
        &rt,
        "Only the border color is overridden"
    ));
    let everfjord = host
        .theme_catalog()
        .into_iter()
        .find(|e| e.slug == "everfjord")
        .expect("everfjord");
    assert_eq!(everfjord.ownership, ThemeOwnership::Modified);

    let _ = rt.update_state(|s, tx| {
        let ev = rune::KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::default(),
        };
        let _ = s.handle_key(&ev, tx);
        true
    });
    step(&mut rt);
    assert!(!rt.inspect_state(|s| s.should_close));
    assert_eq!(rt.inspect_state(|s| s.page), SettingsPage::Windows);
    assert!(has_text_containing(&rt, "1 modified"));
}

#[test]
fn window_styles_inheritance_custom_color_and_field_reset_preserve_ownership() {
    let (host, mut rt) = open_page_at_size(SettingsPage::WindowStyles, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.select_window_style_state(WindowStyleState::Dragging);
        s.set_window_style_border_color(StyleColorRef::token("border.accent"));
        s.set_window_style_use_at_rest(true);
        true
    });
    step(&mut rt);
    assert!(has_key(&rt, "window-styles-edit-at-rest"));
    assert!(has_text_containing(&rt, "At rest has no glow."));
    assert!(
        resolve_window_style(WindowStyleState::Dragging, &host.theme_snapshot().tokens)
            .inherited_from_at_rest
    );

    let _ = rt.update_state(|s, tx| {
        s.set_window_style_use_at_rest(false);
        s.open_custom_color_picker(kylver_settings::state::ColorLayerTarget::Border, tx);
        s.update_custom_color_hex("#C5A3FF".to_owned());
        true
    });
    step(&mut rt);
    assert!(has_key(&rt, "window-styles-custom-color-dialog"));

    let _ = rt.update_state(|s, tx| {
        s.commit_custom_color_picker(tx);
        true
    });
    step(&mut rt);
    let custom = resolve_window_style(WindowStyleState::Dragging, &host.theme_snapshot().tokens);
    assert_eq!(
        custom.border.color_ref,
        StyleColorRef::hex_rgb(0xc5, 0xa3, 0xff)
    );

    let _ = rt.update_state(|s, _| {
        s.reset_window_style_field(WindowStyleField::BorderColor);
        true
    });
    step(&mut rt);
    let after_reset =
        resolve_window_style(WindowStyleState::Dragging, &host.theme_snapshot().tokens);
    assert_eq!(
        after_reset.border.color_ref,
        StyleColorRef::token("text.warning")
    );
    assert_eq!(
        host.theme_catalog()
            .iter()
            .find(|e| e.slug == "everfjord")
            .expect("theme catalog entry")
            .ownership,
        ThemeOwnership::Modified
    );
}

#[test]
fn appearance_theme_clone_modal_validates_and_activates_independent_copy() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    step(&mut rt);

    assert!(has_key(&rt, "appearance-clone-theme"));
    assert!(!has_key(&rt, "appearance-reset-to-stock"));
    assert!(has_text_containing(
        &rt,
        "Your first edit saves a complete personal copy."
    ));

    let _ = rt.update_state(|s, tx| {
        s.set_window_style_border_thickness(4.0);
        s.open_clone_theme_modal("everfjord", tx);
        s.update_clone_theme_name("everfjord".to_owned());
        true
    });
    step(&mut rt);
    assert!(has_key(&rt, "theme-clone-dialog"));
    assert!(has_text_containing(
        &rt,
        "A theme with this name already exists."
    ));

    let _ = rt.update_state(|s, tx| {
        s.update_clone_theme_name("Everfjord Studio".to_owned());
        s.confirm_clone_theme_modal(tx);
        true
    });
    step(&mut rt);
    assert!(!has_key(&rt, "theme-clone-dialog"));
    assert_eq!(host.theme_snapshot().active_preset, "everfjord-studio");
    assert!(has_text_containing(
        &rt,
        "Your independent copy of Everfjord"
    ));
}

#[test]
fn appearance_reset_to_stock_modal_cancels_safely_and_preserves_clones() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    let _ = rt.update_state(|s, tx| {
        s.set_window_style_border_thickness(4.0);
        s.open_clone_theme_modal("everfjord", tx);
        s.update_clone_theme_name("Everfjord Studio".to_owned());
        s.confirm_clone_theme_modal(tx);
        s.set_theme_preset("everfjord", tx);
        s.open_reset_stock_modal("everfjord", tx);
        true
    });
    step(&mut rt);
    assert!(has_key(&rt, "theme-reset-dialog"));
    assert!(has_text_containing(&rt, "permanently delete"));

    let _ = rt.update_state(|s, tx| {
        s.cancel_reset_stock_modal(tx);
        true
    });
    step(&mut rt);
    assert_eq!(
        host.theme_catalog()
            .iter()
            .find(|e| e.slug == "everfjord")
            .expect("theme catalog entry")
            .ownership,
        ThemeOwnership::Modified
    );

    let _ = rt.update_state(|s, tx| {
        s.open_reset_stock_modal("everfjord", tx);
        s.confirm_reset_stock_modal(tx);
        true
    });
    step(&mut rt);
    assert!(!has_key(&rt, "appearance-reset-to-stock"));
    let catalog = host.theme_catalog();
    assert_eq!(
        catalog
            .iter()
            .find(|e| e.slug == "everfjord")
            .expect("theme catalog entry")
            .ownership,
        ThemeOwnership::Stock
    );
    assert_eq!(
        catalog
            .iter()
            .find(|e| e.slug == "everfjord-studio")
            .expect("theme catalog entry")
            .ownership,
        ThemeOwnership::Custom
    );
}

#[test]
fn noop_window_style_edit_keeps_stock_and_distinct_reset_keys() {
    let (host, mut rt) = open_page_at_size(SettingsPage::WindowStyles, (1200.0, 820.0));
    let _ = rt.update_state(|s, _| {
        s.select_window_style_state(WindowStyleState::Dragging);
        s.set_window_style_border_color(StyleColorRef::token("text.warning"));
        s.set_window_style_border_edges(BorderEdges::Top);
        s.set_window_style_border_thickness(3.0);
        true
    });
    step(&mut rt);

    assert_eq!(
        host.theme_catalog()
            .iter()
            .find(|e| e.slug == "everfjord")
            .expect("everfjord")
            .ownership,
        ThemeOwnership::Stock
    );
    assert!(has_text_containing(&rt, "All values follow"));

    // Overriding Border, Glow, and Shadow colors produces distinct reset button keys.
    let _ = rt.update_state(|s, _| {
        s.set_window_style_border_color(StyleColorRef::token("border.accent"));
        s.set_window_style_glow_enabled(true);
        s.set_window_style_glow_color(0, StyleColorRef::token("border.accent"));
        s.set_window_style_shadow_color(StyleColorRef::token("surface.base"));
        true
    });
    step(&mut rt);
    assert!(has_key(&rt, "window-styles-reset-border-color"));
    assert!(has_key(&rt, "window-styles-reset-glow-color-0"));
    assert!(has_key(&rt, "window-styles-reset-shadow-color-0"));
}

#[test]
fn window_styles_search_and_deep_links_route_directly() {
    let (_host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    step(&mut rt);

    for query in ["window styles", "border", "plasma", "dragging"] {
        let q = kylver_settings::search::SearchQuery::parse(query);
        let _ = rt.update_state(|s, _| {
            s.search_query.replace_text(query);
            true
        });
        let hits =
            rt.inspect_state(|s| kylver_settings::search_results::collect_search_results(s, &q));
        assert!(
            hits.iter().any(|h| h.page == SettingsPage::WindowStyles),
            "query `{query}` must surface WindowStyles hit, got {hits:?}"
        );
        assert!(
            !hits.iter().any(|h| h.page == SettingsPage::Windows),
            "query `{query}` must not duplicate on Windows page, got {hits:?}"
        );
    }

    for (raw, expected_state) in [
        ("window-styles", WindowStyleState::Dragging),
        ("window-styles#focused", WindowStyleState::Focused),
        ("windows#styles:at_rest", WindowStyleState::AtRest),
        ("windows#window-styles:moving", WindowStyleState::Moving),
    ] {
        let target = kylver_settings::parse_page_target(raw).expect("parse target");
        let _ = rt.update_state(|s, _| {
            s.apply_page_target(&target);
            true
        });
        assert_eq!(
            rt.inspect_state(|s| (s.page, s.window_styles_ui.selected_state)),
            (SettingsPage::WindowStyles, expected_state),
            "target `{raw}` must route to WindowStyles/{expected_state:?}"
        );
    }
}

#[test]
fn window_styles_nav_subtitle_fits_without_truncation() {
    let nav_entry = kylver_settings::NAV_ENTRIES
        .iter()
        .find(|e| e.page == SettingsPage::WindowStyles)
        .expect("WindowStyles nav entry");
    assert_eq!(
        nav_entry.page.section(),
        kylver_settings::NavSection::Personalization
    );

    for font_name in ["Inter", "FiraCode Nerd Font"] {
        let (_h, mut state) = super::page_state(SettingsPage::WindowStyles);
        state.theme_snapshot.tokens.typography.sans = font_name.to_owned();
        state.theme_snapshot.tokens.typography.mono = "FiraCode Nerd Font".to_owned();
        state.rebuild_look();
        let families = state.look.families.clone();
        let mut font_rt = super::CpuPanelRuntime::new(
            kylver_settings::APP_ID,
            state,
            super::view,
            (1440.0, 900.0),
            1.0,
        )
        .expect("create panel");
        let _ = kylver_kit::register_shell_fonts_on_runtime(font_rt.runtime_mut(), Some(&families));
        step(&mut font_rt);
        let subtitle_el = font_rt
            .runtime()
            .elements()
            .into_iter()
            .find(|el| !el.exiting && el.text.as_deref() == Some(nav_entry.subtitle))
            .unwrap_or_else(|| {
                panic!("{font_name}: missing nav subtitle `{}`", nav_entry.subtitle)
            });
        assert!(
            !subtitle_el.text_cut,
            "{font_name}: nav subtitle `{}` truncated: rect={:?} text_size={:?}",
            nav_entry.subtitle, subtitle_el.rect, subtitle_el.text_size
        );
    }
}

#[test]
fn theme_ownership_status_banner_clears_on_navigation_and_decoration_marks_modified() {
    let (host, mut rt) = open_page_at_size(SettingsPage::Appearance, (1440.0, 900.0));
    let _ = rt.update_state(|s, tx| {
        s.set_decoration("kylver.neon");
        s.open_clone_theme_modal("everfjord", tx);
        s.update_clone_theme_name("Neon Copy".to_owned());
        s.confirm_clone_theme_modal(tx);
        true
    });
    step(&mut rt);
    assert_eq!(
        host.theme_catalog()
            .iter()
            .find(|e| e.slug == "everfjord")
            .expect("everfjord")
            .ownership,
        ThemeOwnership::Modified
    );
    assert!(rt.inspect_state(|s| s.status_banner.is_some()));

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Windows);
        true
    });
    step(&mut rt);
    assert!(rt.inspect_state(|s| s.status_banner.is_none()));
}

#[test]
fn settings_edits_materialize_toml_glow_outer_and_shadow_layers_overrides() {
    let (host, mut rt) = open_page_at_size(SettingsPage::WindowStyles, (1440.0, 900.0));
    let _ = host.set_theme_preset("tokyo-night");
    let mut seed = kylver_tokens::WindowStylesOverride::default();
    let focused = seed.for_state_mut(WindowStyleState::Focused);
    focused.glow = Some(kylver_tokens::GlowStyleOverride {
        outer: Some(kylver_tokens::GlowLayerOverride {
            color: Some(StyleColorRef::hex_rgb(0xc5, 0xa3, 0xff)),
            ..kylver_tokens::GlowLayerOverride::default()
        }),
        ..kylver_tokens::GlowStyleOverride::default()
    });
    focused.shadow = Some(kylver_tokens::ShadowStyleOverride {
        layers: vec![kylver_tokens::ShadowLayerOverride {
            blur: Some(42.0),
            ..kylver_tokens::ShadowLayerOverride::default()
        }],
        ..kylver_tokens::ShadowStyleOverride::default()
    });
    host.save_window_styles(&seed)
        .expect("seed toml shorthand overrides");

    let _ = rt.update_state(|s, _| {
        s.refresh_from_host();
        s.select_window_style_state(WindowStyleState::Focused);
        s.set_window_style_glow_color(0, StyleColorRef::token("surface.accent"));
        s.set_window_style_shadow_blur(24.0);
        true
    });
    step(&mut rt);

    let resolved = resolve_window_style(WindowStyleState::Focused, &host.theme_snapshot().tokens);
    assert_eq!(
        resolved.glows[0].color_ref,
        StyleColorRef::token("surface.accent")
    );
    assert!((resolved.shadows[0].blur - 24.0).abs() < 1e-4);
}

#[test]
fn settings_edit_on_empty_base_dual_glow_preserves_both_layers() {
    let (host, mut rt) = open_page_at_size(SettingsPage::WindowStyles, (1440.0, 900.0));
    let mut dual = kylver_tokens::WindowStylesOverride::default();
    dual.for_state_mut(WindowStyleState::AtRest).glow = Some(kylver_tokens::GlowStyleOverride {
        enabled: Some(true),
        outer: Some(kylver_tokens::GlowLayerOverride {
            color: Some(StyleColorRef::hex_rgb(0x00, 0xff, 0x00)),
            ..kylver_tokens::GlowLayerOverride::default()
        }),
        inner: Some(kylver_tokens::GlowLayerOverride {
            color: Some(StyleColorRef::hex_rgb(0xff, 0x00, 0x00)),
            ..kylver_tokens::GlowLayerOverride::default()
        }),
        ..kylver_tokens::GlowStyleOverride::default()
    });
    host.save_window_styles(&dual).expect("seed dual glow");
    let _ = rt.update_state(|s, _| {
        s.refresh_from_host();
        s.select_window_style_state(WindowStyleState::AtRest);
        s.set_window_style_glow_blur(0, 24.0);
        true
    });
    step(&mut rt);
    let at_rest = resolve_window_style(WindowStyleState::AtRest, &host.theme_snapshot().tokens);
    assert_eq!(at_rest.glows.len(), 2);
    assert_eq!(
        at_rest.glows[0].placement,
        kylver_tokens::GlowPlacement::Outer
    );
    assert_eq!(
        at_rest.glows[0].color_ref,
        StyleColorRef::hex_rgb(0x00, 0xff, 0x00)
    );
    assert!((at_rest.glows[0].blur - 24.0).abs() < 1e-4);
    assert_eq!(
        at_rest.glows[1].placement,
        kylver_tokens::GlowPlacement::Inner
    );
    assert_eq!(
        at_rest.glows[1].color_ref,
        StyleColorRef::hex_rgb(0xff, 0x00, 0x00)
    );
}

fn open_focused_border_effect(
    effect: kylver_tokens::BorderEffect,
    expected_subtitle: &str,
    expected_copy: &str,
    keeps_placement: bool,
) -> (Arc<InMemorySettingsHost>, Panel) {
    let (host, mut rt) = open_page_at_size(SettingsPage::WindowStyles, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.select_window_style_state(WindowStyleState::Focused);
        s.set_window_style_border_enabled(true);
        s.set_window_style_border_effect(effect);
        true
    });
    step(&mut rt);

    let resolved = resolve_window_style(WindowStyleState::Focused, &host.theme_snapshot().tokens);
    assert_eq!(
        (resolved.border.effect, resolved.overview_subtitle()),
        (effect, expected_subtitle.to_owned())
    );
    assert!(
        has_text_containing(&rt, expected_copy)
            && has_key(&rt, "settings-choice-window-styles-border-placement-toggle")
                == keeps_placement
            && !has_key(&rt, "settings-choice-window-styles-border-edges-toggle")
    );
    (host, rt)
}

fn reset_border_effect_and_verify_solid(host: &InMemorySettingsHost, rt: &mut Panel) {
    let _ = rt.update_state(|s, _| {
        s.reset_window_style_field(WindowStyleField::BorderEffect);
        true
    });
    step(rt);
    assert_eq!(
        resolve_window_style(WindowStyleState::Focused, &host.theme_snapshot().tokens)
            .border
            .effect,
        kylver_tokens::BorderEffect::Solid
    );
    assert!(has_key(
        rt,
        "settings-choice-window-styles-border-edges-toggle"
    ));
}

#[test]
fn plasma_lightning_border_effect_toggles_updates_subtitle_and_resets() {
    let (host, mut rt) = open_focused_border_effect(
        kylver_tokens::BorderEffect::PlasmaLightning,
        "Plasma · Accent",
        "Swirling plasma and crackling lightning",
        false,
    );
    assert!(has_key(&rt, "window-styles-reset-border-effect"));

    let _ = rt.update_state(|s, _| {
        s.set_window_style_border_edges(BorderEdges::Bottom);
        true
    });
    step(&mut rt);
    assert!(has_text_containing(
        &rt,
        "Only the border effect is overridden"
    ));
    reset_border_effect_and_verify_solid(&host, &mut rt);
}

#[test]
fn fire_border_effect_toggles_updates_subtitle_and_resets() {
    let (host, mut rt) = open_focused_border_effect(
        kylver_tokens::BorderEffect::Fire,
        "Fire · Accent",
        "Rising flames and glowing embers",
        false,
    );
    reset_border_effect_and_verify_solid(&host, &mut rt);
}

#[test]
fn liquid_metal_border_effect_keeps_placement_hides_edges_and_resets() {
    let (host, mut rt) = open_focused_border_effect(
        kylver_tokens::BorderEffect::LiquidMetal,
        "Metal · Accent",
        "Flowing polished metal tube",
        true,
    );

    let _ = rt.update_state(|s, _| {
        s.set_window_style_border_placement(kylver_tokens::BorderPlacement::Inside);
        s.set_window_style_border_edges(BorderEdges::Bottom);
        true
    });
    step(&mut rt);
    assert!(has_text_containing(&rt, "2 values are overridden"));
    reset_border_effect_and_verify_solid(&host, &mut rt);
}

#[test]
fn brushed_metal_border_effect_keeps_placement_hides_edges_and_resets() {
    let (host, mut rt) = open_focused_border_effect(
        kylver_tokens::BorderEffect::BrushedMetal,
        "Brushed · Accent",
        "Brushed metal frame and titlebar lit by the current wallpaper",
        true,
    );

    let _ = rt.update_state(|s, _| {
        s.set_window_style_border_placement(kylver_tokens::BorderPlacement::Inside);
        s.set_window_style_border_edges(BorderEdges::Bottom);
        true
    });
    step(&mut rt);
    assert!(has_text_containing(&rt, "2 values are overridden"));
    reset_border_effect_and_verify_solid(&host, &mut rt);
}

fn element_bounds(rt: &Panel, key: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect
}

fn settle_window_styles(rt: &mut Panel) {
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    step(rt);
}

#[test]
fn preview_border_and_inner_glow_overlays_match_edges_and_placement() {
    use kylver_tokens::BorderPlacement::{Center, Inside, Outside};

    let (_host, mut rt) = open_page_at_size(SettingsPage::WindowStyles, (1440.0, 900.0));
    let _ = rt.update_state(|s, _| {
        s.select_window_style_state(WindowStyleState::Focused);
        s.set_window_style_border_enabled(true);
        s.set_window_style_border_thickness(3.0);
        true
    });
    settle_window_styles(&mut rt);

    let cases = [
        (Outside, BorderEdges::Top, [0.0_f32, -3.0, 0.0, 3.0]),
        (Outside, BorderEdges::Bottom, [0.0, 0.0, 0.0, 3.0]),
        (Outside, BorderEdges::Left, [-3.0, 0.0, 3.0, 0.0]),
        (Outside, BorderEdges::Right, [0.0, 0.0, 3.0, 0.0]),
        (Center, BorderEdges::Top, [0.0, -1.5, 0.0, 1.5]),
        (Inside, BorderEdges::Top, [0.0, 0.0, 0.0, 0.0]),
        (Outside, BorderEdges::All, [-3.0, -3.0, 6.0, 6.0]),
    ];
    for (placement, edges, [dx, dy, dw, dh]) in cases {
        let _ = rt.update_state(|s, _| {
            s.set_window_style_border_placement(placement);
            s.set_window_style_border_edges(edges);
            true
        });
        step(&mut rt);
        settle_window_styles(&mut rt);

        let frame = element_bounds(&rt, "editor-preview-focused-frame");
        let border = element_bounds(&rt, "editor-preview-focused-border");
        assert!(
            (border[0] - (frame[0] + dx)).abs() < 0.05
                && (border[1] - (frame[1] + dy)).abs() < 0.05
                && (border[2] - (frame[2] + dw)).abs() < 0.05
                && (border[3] - (frame[3] + dh)).abs() < 0.05,
            "placement={placement:?} edges={edges:?}: frame={frame:?} border={border:?}"
        );
    }

    let _ = rt.update_state(|s, _| {
        s.set_window_style_glow_enabled(true);
        s.set_window_style_glow_placement(0, kylver_tokens::GlowPlacement::Inner);
        true
    });
    step(&mut rt);
    settle_window_styles(&mut rt);
    assert_eq!(
        element_bounds(&rt, "editor-preview-focused-inner-glow"),
        element_bounds(&rt, "editor-preview-focused-frame")
    );
}
