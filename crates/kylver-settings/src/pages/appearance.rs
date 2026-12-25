// SPDX-License-Identifier: MIT

//! Page 1: Appearance — Theme Library with swatches & custom theme editing, wallpaper fit &
//! picker, window decoration pack, Interface & Monospace font pickers, base text size, corner
//! shape, hover scrollbars, transparency/frosted glass, and effects & motion.

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_tokens::{
    MAX_WINDOW_GAP, MotionOverride, SpaceOverride, SurfaceEffectsOverride, ThemeOverride,
    TransparencyOverride,
};
use rune::{El, Tx, row};

use crate::controls::{
    OwnedSegmentChoice, PickHandler, action_button, group_card, number_field_el, option_row,
    section_heading, segmented_toggles_owned, slider_field_el, switch_row,
};
use crate::font_picker::{self, FontSlot};
use crate::host::BASE_FONT_SIZE_STOPS;
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult};
use crate::state::{SettingsPage, SettingsState};

mod effects;
mod theme;
mod transparency_rules;

/// Searchable keywords for global settings search across the Appearance page.
pub const SEARCH_KEYWORDS: &str = "appearance theme preset custom library palette colors dark light wallpaper cover contain stretch center picker decoration pack ssd inherit shell surfaces panels popups start menu notifications floating bar decoration shadow glow text interface font monospace mono typeface family typography base size scale window spacing gaps inner gap outer gap gapless tiling margin padding shape corner roundness base radius panel border menu border scrollbar scrollbars expand width transparency translucent opacity frosted glass blur unfocused per-application rules native compositor fullscreen exempt effects element glow bar glow spread drop shadow bar shadow offset backdrop dim darken scrim animations motion workspace slide gap reset theme overrides";

const INTERFACE_FONT_META: SearchMeta = SearchMeta::new(
    "interface-font",
    "Interface font",
    "Proportional UI typeface for bar chrome, launcher menus, notifications, and settings.",
    "text interface sans font typeface family typography",
);
const MONO_FONT_META: SearchMeta = SearchMeta::new(
    "mono-font",
    "Monospace font",
    "Fixed-width typeface for keycaps, numeric badges, and configuration paths.",
    "text monospace mono font code typeface family typography",
);
const BASE_FONT_SIZE_META: SearchMeta = SearchMeta::new(
    "base-font-size",
    "Base text size",
    "Global UI typography base size in pixels (scales all headings, rows, and controls).",
    "text base size scale font typography pixels",
);
const INNER_GAP_META: SearchMeta = SearchMeta::new(
    "window-inner-gap",
    "Inner gap",
    "Spacing between adjacent tiled windows in pixels (0\u{2013}64 px; 0 px for gapless tiling).",
    "window spacing gaps inner gap gapless tiling padding pixels layout",
);
const OUTER_GAP_META: SearchMeta = SearchMeta::new(
    "window-outer-gap",
    "Outer gap",
    "Spacing between tiled windows and screen edges in pixels (0\u{2013}64 px; 0 px for edge-to-edge tiling).",
    "window spacing gaps outer gap gapless tiling margin edges pixels layout",
);
const ROUNDNESS_META: SearchMeta = SearchMeta::new(
    "corner-roundness",
    "Corner roundness",
    "Parametric corner multiplier (0% produces crisp square corners across windows and chrome).",
    "shape corner roundness percent radius square",
);
const BASE_RADIUS_META: SearchMeta = SearchMeta::new(
    "base-radius",
    "Base corner radius",
    "Base corner radius in pixels before parametric roundness scaling (0\u{2013}16 px).",
    "shape base corner radius pixels",
);
const PANEL_BORDER_META: SearchMeta = SearchMeta::new(
    "panel-border",
    "Panel & menu border",
    "Draw a subtle 1px structural border around floating shell panels, popovers, and menus.",
    "shape panel menu border outline hairline",
);
const SCROLLBARS_EXPAND_META: SearchMeta = SearchMeta::new(
    "scrollbars-expand",
    "Expand scrollbars on hover",
    "Smoothly widen thin 4px overlay scrollbars when hovering or dragging the thumb.",
    "scrollbars expand hover overlay",
);
const SCROLLBARS_WIDTH_META: SearchMeta = SearchMeta::new(
    "scrollbars-width",
    "Expanded scrollbar width",
    "Target width in pixels when pointer hovers over a scrollable viewport (6\u{2013}24 px).",
    "scrollbars expanded width hover pixels",
);
const RESET_OVERRIDES_META: SearchMeta = SearchMeta::new(
    "appearance-reset-theme-overrides",
    "Reset theme overrides",
    "Reset theme overrides back to preset defaults.",
    "reset theme overrides defaults preset appearance",
);

const APPEARANCE_METAS: &[SearchMeta] = &[
    INTERFACE_FONT_META,
    MONO_FONT_META,
    BASE_FONT_SIZE_META,
    INNER_GAP_META,
    OUTER_GAP_META,
    ROUNDNESS_META,
    BASE_RADIUS_META,
    PANEL_BORDER_META,
    SCROLLBARS_EXPAND_META,
    SCROLLBARS_WIDTH_META,
    RESET_OVERRIDES_META,
];

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let t = &state.theme_snapshot.tokens;
    if INNER_GAP_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: INNER_GAP_META.id.to_owned(),
            page: SettingsPage::Appearance,
            destination: "Appearance \u{00B7} Window spacing".into(),
            title: INNER_GAP_META.label.to_owned(),
            current_value: format!("{:.0} px", t.space.inner_gap),
            scroll_key: format!("settings-row-{}", INNER_GAP_META.id),
            focus_key: "appearance-window-inner-gap-slider".to_owned(),
        }));
    }
    if OUTER_GAP_META.matches(query) {
        hits.push(SearchResult::from_spec(HitSpec {
            id: OUTER_GAP_META.id.to_owned(),
            page: SettingsPage::Appearance,
            destination: "Appearance \u{00B7} Window spacing".into(),
            title: OUTER_GAP_META.label.to_owned(),
            current_value: format!("{:.0} px", t.space.outer_gap),
            scroll_key: format!("settings-row-{}", OUTER_GAP_META.id),
            focus_key: "appearance-window-outer-gap-slider".to_owned(),
        }));
    }
    hits.extend(effects::search_hits(state, query));
    hits
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    query.is_empty()
        || theme::matches_query(state, query)
        || APPEARANCE_METAS.iter().any(|meta| meta.matches(query))
        || effects::matches_query(query)
        || transparency_rules::matches_query(query)
}

/// Applies inner spacing between adjacent tiled windows (`0..=64 px`) to `theme.toml`.
pub fn apply_window_inner_gap(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = px.clamp(0.0, f64::from(MAX_WINDOW_GAP)).round() as f32;
    state.patch_space(SpaceOverride {
        inner_gap: Some(clamped),
        ..SpaceOverride::default()
    });
}

/// Applies outer spacing between tiled windows and screen edges (`0..=64 px`) to `theme.toml`.
pub fn apply_window_outer_gap(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = px.clamp(0.0, f64::from(MAX_WINDOW_GAP)).round() as f32;
    state.patch_space(SpaceOverride {
        outer_gap: Some(clamped),
        ..SpaceOverride::default()
    });
}

/// Applies corner roundness (`0..=200%`) to `theme.toml`.
pub fn apply_roundness(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let mult = (percent.clamp(0.0, 200.0) / 100.0) as f32;
    state.patch_theme(ThemeOverride {
        roundness: Some(mult),
        ..ThemeOverride::default()
    });
}

/// Applies base corner radius (`0..=16 px`) to `theme.toml`.
pub fn apply_base_radius(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = px.clamp(0.0, 16.0) as f32;
    state.patch_theme(ThemeOverride {
        base_radius: Some(clamped),
        ..ThemeOverride::default()
    });
}

/// Applies expanded scrollbar hover width (`6..=24 px`) to `shell.toml`.
pub fn apply_scrollbar_hover_width(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = (px.round().max(6.0) as u32).clamp(6, 24);
    state.update_shell_config(|cfg| cfg.scrollbars.hover_width = clamped);
}

/// Applies background transparency percentage (`0..=100%` → `surface_opacity = 1.0 - p/100`).
pub fn apply_background_transparency(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let opacity = (1.0 - percent.clamp(0.0, 100.0) / 100.0) as f32;
    state.patch_transparency(TransparencyOverride {
        surface_opacity: Some(opacity),
        ..TransparencyOverride::default()
    });
}

/// Applies raised surface transparency percentage (`0..=100%` → `raised_opacity = 1.0 - p/100`).
pub fn apply_raised_transparency(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let opacity = (1.0 - percent.clamp(0.0, 100.0) / 100.0) as f32;
    state.patch_transparency(TransparencyOverride {
        raised_opacity: Some(opacity),
        ..TransparencyOverride::default()
    });
}

/// Applies frosted-glass backdrop blur radius (`0..=64 px`).
pub fn apply_backdrop_blur(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_transparency(TransparencyOverride {
        backdrop_blur: Some(px.clamp(0.0, 64.0) as f32),
        ..TransparencyOverride::default()
    });
}

/// Applies unfocused window transparency multiplier (`0.00..=2.00×`).
pub fn apply_unfocused_multiplier(state: &mut SettingsState, mult: f64, _tx: &mut Tx) {
    state.patch_transparency(TransparencyOverride {
        unfocused_multiplier: Some(mult.clamp(0.0, 2.0) as f32),
        ..TransparencyOverride::default()
    });
}

/// Applies accent glow blur (`0..=48 px`).
pub fn apply_glow_blur(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        glow_blur: Some(px.clamp(0.0, 48.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies accent glow spread (`-12..=24 px`).
pub fn apply_glow_spread(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        glow_spread: Some(px.clamp(-12.0, 24.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies drop shadow blur (`0..=48 px`).
pub fn apply_shadow_blur(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        shadow_blur: Some(px.clamp(0.0, 48.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies drop shadow spread (`-12..=24 px`).
pub fn apply_shadow_spread(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        shadow_spread: Some(px.clamp(-12.0, 24.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies drop shadow vertical offset (`-24..=24 px`).
pub fn apply_shadow_offset_y(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        shadow_offset_y: Some(px.clamp(-24.0, 24.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

/// Applies launcher menu backdrop dimming (`0..=100%`) to `shell.toml`.
pub fn apply_menu_backdrop_dim(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let dim = (percent.round().clamp(0.0, 100.0)) as u8;
    state.update_shell_config(|cfg| cfg.launcher.backdrop_dim = dim);
}

/// Applies workspace slide gap (`0..=128 px`) to `theme.toml`.
pub fn apply_workspace_slide_gap(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_motion(MotionOverride {
        workspace_slide_gap: Some(px.clamp(0.0, 128.0) as f32),
        ..MotionOverride::default()
    });
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let theme_card = theme::theme_card_section(state, look, &query, menu_layer);
    let theme_lib =
        theme::catalog_matches(state, &query).then(|| theme::theme_library_section(state, look));
    if theme_card.is_some() || theme_lib.is_some() {
        out.push(section_heading(look, "THEME", true));
        out.extend(theme_card);
        out.extend(theme_lib);
    }
    let mut section = |title: &str, card: Option<El>| {
        if let Some(card) = card {
            out.push(section_heading(look, title, out.is_empty()));
            out.push(card);
        }
    };
    section("TEXT", text_section(state, look, &query, menu_layer));
    section(
        "WINDOW SPACING",
        window_spacing_section(state, look, &query),
    );
    section("SHAPE", shape_section(state, look, &query));
    section("SCROLLBARS", scrollbars_section(state, look, &query));
    section(
        "TRANSPARENCY",
        effects::transparency_section(state, look, &query),
    );
    section(
        "EFFECTS & MOTION",
        effects::effects_motion_section(state, look, &query),
    );
    if let Some(rules_card) = transparency_rules::per_app_rules_section(state, look, &query) {
        out.push(section_heading(
            look,
            "PER-APP TRANSPARENCY RULES",
            out.is_empty(),
        ));
        out.push(rules_card);
    }

    if RESET_OVERRIDES_META.matches(&query) {
        out.push(
            row()
                .w_full()
                .pt(look.space.md)
                .justify_end()
                .child(action_button(
                    look,
                    "appearance-reset-theme-overrides".to_owned(),
                    "Reset theme overrides",
                    Some(IconName::Refresh),
                    false,
                    false,
                    |s, tx| s.reset_theme_overrides(tx),
                )),
        );
    }

    out
}

fn text_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();

    if INTERFACE_FONT_META.matches(query) {
        let picker = font_picker::build(state, look, FontSlot::Sans, menu_layer);
        rows.push(Some(option_row(
            look,
            INTERFACE_FONT_META.row_spec(),
            picker,
        )));
    }

    if MONO_FONT_META.matches(query) {
        let picker = font_picker::build(state, look, FontSlot::Mono, menu_layer);
        rows.push(Some(option_row(look, MONO_FONT_META.row_spec(), picker)));
    }

    if BASE_FONT_SIZE_META.matches(query) {
        let current = state.theme_snapshot.tokens.typography.base_size;
        let choices: Vec<OwnedSegmentChoice> = BASE_FONT_SIZE_STOPS
            .iter()
            .map(|&stop| {
                let active = (current - stop).abs() < 0.5;
                (
                    format!("{}", stop as u32),
                    active,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.set_base_font_size(stop);
                    }) as PickHandler,
                )
            })
            .collect();
        let strip = segmented_toggles_owned(look, "appearance-base-font-size", choices);
        rows.push(Some(option_row(
            look,
            BASE_FONT_SIZE_META.row_spec(),
            strip,
        )));
    }

    group_card(look, rows)
}

fn window_spacing_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();

    if INNER_GAP_META.matches(query) {
        let slider = slider_field_el(
            state,
            look,
            "appearance-window-inner-gap",
            "Inner gap",
            |s| &s.window_inner_gap,
            |s| &mut s.window_inner_gap,
            &[],
            false,
            apply_window_inner_gap,
        );
        rows.push(Some(option_row(look, INNER_GAP_META.row_spec(), slider)));
    }

    if OUTER_GAP_META.matches(query) {
        let slider = slider_field_el(
            state,
            look,
            "appearance-window-outer-gap",
            "Outer gap",
            |s| &s.window_outer_gap,
            |s| &mut s.window_outer_gap,
            &[],
            false,
            apply_window_outer_gap,
        );
        rows.push(Some(option_row(look, OUTER_GAP_META.row_spec(), slider)));
    }

    group_card(look, rows)
}

fn shape_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();

    if ROUNDNESS_META.matches(query) {
        let field = number_field_el(
            state,
            look,
            "appearance-roundness",
            "Corner roundness",
            |s| &s.roundness_field,
            |s| &mut s.roundness_field,
            true,
            false,
            apply_roundness,
        );
        rows.push(Some(option_row(look, ROUNDNESS_META.row_spec(), field)));
    }

    if BASE_RADIUS_META.matches(query) {
        let field = number_field_el(
            state,
            look,
            "appearance-base-radius",
            "Base corner radius",
            |s| &s.base_radius_field,
            |s| &mut s.base_radius_field,
            true,
            false,
            apply_base_radius,
        );
        rows.push(Some(option_row(look, BASE_RADIUS_META.row_spec(), field)));
    }

    if PANEL_BORDER_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            PANEL_BORDER_META.row_spec(),
            state.theme_snapshot.tokens.effects.panel_border,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    panel_border: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    group_card(look, rows)
}

fn scrollbars_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();
    let expand = state.shell_config.scrollbars.expand_on_hover;

    if SCROLLBARS_EXPAND_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            SCROLLBARS_EXPAND_META.row_spec(),
            expand,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.scrollbars.expand_on_hover = on);
            },
        )));
    }

    if SCROLLBARS_WIDTH_META.matches(query) {
        let slider = slider_field_el(
            state,
            look,
            "appearance-scrollbar-width",
            "Expanded scrollbar width",
            |s| &s.scrollbar_hover_width,
            |s| &mut s.scrollbar_hover_width,
            &[],
            !expand,
            apply_scrollbar_hover_width,
        );
        rows.push(Some(option_row(
            look,
            SCROLLBARS_WIDTH_META
                .row_spec()
                .indented()
                .disabled(!expand),
            slider,
        )));
    }

    group_card(look, rows)
}
