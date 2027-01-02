// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_tokens::{MotionOverride, SurfaceEffectsOverride, ThemeOverride, TransparencyOverride};
use rune::{El, Tx, row};

use crate::controls::{
    OwnedSegmentChoice, PickHandler, action_button, focus_parent_if_collapsed, group_card,
    number_field_el, option_row, section_heading, segmented_toggles_owned, slider_field_el,
    switch_row,
};
use crate::font_picker::{self, FontSlot};
use crate::host::BASE_FONT_SIZE_STOPS;
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
use crate::state::{SettingsPage, SettingsState};

mod desktop_widgets;
mod effects;
mod theme;
mod theme_modals;
mod transparency_rules;

pub use theme_modals::{clone_theme_modal, reset_stock_modal};

pub(crate) use theme::{active_wallpaper_fit, active_wallpaper_path};

pub const SEARCH_KEYWORDS: &str = "appearance theme preset custom library palette colors dark light wallpaper cover contain stretch center picker pickers carousel diffuse backdrop shadow halo live preview navigate decoration pack ssd inherit shell surfaces panels popups start menu notifications floating bar decoration shadow glow text interface font monospace mono typeface family typography base size scale shape corner roundness base radius panel border menu border scrollbar scrollbars expand width transparency translucent opacity frosted glass blur unfocused per-application rules native compositor fullscreen exempt effects element glow bar glow spread drop shadow bar shadow offset animations motion workspace slide gap reset theme overrides desktop widgets permissions allow deny revoke audit pause export import";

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
const PICKER_DIFFUSE_BACKDROP_META: SearchMeta = SearchMeta::new(
    "appearance-picker-diffuse-backdrop",
    "Diffuse shadow backdrop",
    "Render a soft ambient shadow halo behind the theme and wallpaper carousels to separate cards from busy wallpapers.",
    "picker pickers theme wallpaper carousel diffuse backdrop shadow halo",
);
const PICKER_LIVE_PREVIEW_META: SearchMeta = SearchMeta::new(
    "appearance-picker-live-preview",
    "Live preview while navigating",
    "Automatically preview each focused theme or wallpaper as you step through the carousel; reverts cleanly on cancel.",
    "picker pickers theme wallpaper carousel live preview navigate revert",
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
    ROUNDNESS_META,
    BASE_RADIUS_META,
    PANEL_BORDER_META,
    SCROLLBARS_EXPAND_META,
    SCROLLBARS_WIDTH_META,
    PICKER_DIFFUSE_BACKDROP_META,
    PICKER_LIVE_PREVIEW_META,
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
    let mut hits = theme::search_hits(state, query);
    hits.extend(scrollbars_search_hits(state, query));
    hits.extend(effects::search_hits(state, query));
    hits.extend(desktop_widgets::search_hits(state, query));
    hits
}

fn scrollbars_search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    let mut hits = Vec::new();
    let expand = state.shell_config.scrollbars.expand_on_hover;
    if SCROLLBARS_WIDTH_META.matches(query) {
        hits.push(
            SearchResult::from_spec(HitSpec {
                id: SCROLLBARS_WIDTH_META.id.to_owned(),
                page: SettingsPage::Appearance,
                destination: "Appearance \u{00B7} Scrollbars".into(),
                title: SCROLLBARS_WIDTH_META.label.to_owned(),
                current_value: format!("{} px", state.shell_config.scrollbars.hover_width),
                scroll_key: format!("settings-row-{}", SCROLLBARS_WIDTH_META.id),
                focus_key: "appearance-scrollbar-width".to_owned(),
            })
            .with_parent(ParentDependency {
                label: SCROLLBARS_EXPAND_META.label,
                satisfied: expand,
                state_label: on_off(expand).into(),
                reason: "Turn on Expand scrollbars on hover to adjust expanded width.".into(),
                scroll_key: format!("settings-row-{}", SCROLLBARS_EXPAND_META.id),
                focus_key: format!("settings-switch-{}", SCROLLBARS_EXPAND_META.id),
            }),
        );
    }
    hits
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    query.is_empty()
        || theme::matches_query(state, query)
        || APPEARANCE_METAS.iter().any(|meta| meta.matches(query))
        || effects::matches_query(query)
        || transparency_rules::matches_query(query)
        || desktop_widgets::matches_query(state, query)
}

pub fn apply_roundness(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let mult = (percent.clamp(0.0, 200.0) / 100.0) as f32;
    state.patch_theme(ThemeOverride {
        roundness: Some(mult),
        ..ThemeOverride::default()
    });
}

pub fn apply_base_radius(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = px.clamp(0.0, 16.0) as f32;
    state.patch_theme(ThemeOverride {
        base_radius: Some(clamped),
        ..ThemeOverride::default()
    });
}

pub fn apply_scrollbar_hover_width(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = (px.round().max(6.0) as u32).clamp(6, 24);
    state.update_shell_config(|cfg| cfg.scrollbars.hover_width = clamped);
}

pub fn apply_background_transparency(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let opacity = (1.0 - percent.clamp(0.0, 100.0) / 100.0) as f32;
    state.patch_transparency(TransparencyOverride {
        surface_opacity: Some(opacity),
        ..TransparencyOverride::default()
    });
}

pub fn apply_raised_transparency(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let opacity = (1.0 - percent.clamp(0.0, 100.0) / 100.0) as f32;
    state.patch_transparency(TransparencyOverride {
        raised_opacity: Some(opacity),
        ..TransparencyOverride::default()
    });
}

pub fn apply_backdrop_blur(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_transparency(TransparencyOverride {
        backdrop_blur: Some(px.clamp(0.0, 64.0) as f32),
        ..TransparencyOverride::default()
    });
}

pub fn apply_unfocused_multiplier(state: &mut SettingsState, mult: f64, _tx: &mut Tx) {
    state.patch_transparency(TransparencyOverride {
        unfocused_multiplier: Some(mult.clamp(0.0, 2.0) as f32),
        ..TransparencyOverride::default()
    });
}

pub fn apply_glow_blur(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        glow_blur: Some(px.clamp(0.0, 48.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

pub fn apply_glow_spread(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        glow_spread: Some(px.clamp(-12.0, 24.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

pub fn apply_shadow_blur(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        shadow_blur: Some(px.clamp(0.0, 48.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

pub fn apply_shadow_spread(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        shadow_spread: Some(px.clamp(-12.0, 24.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

pub fn apply_shadow_offset_y(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    state.patch_effects(SurfaceEffectsOverride {
        shadow_offset_y: Some(px.clamp(-24.0, 24.0) as f32),
        ..SurfaceEffectsOverride::default()
    });
}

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
    section("SHAPE", shape_section(state, look, &query));
    section("SCROLLBARS", scrollbars_section(state, look, &query));
    section("PICKERS", pickers_section(state, look, &query));
    section(
        "TRANSPARENCY",
        effects::transparency_section(state, look, &query),
    );
    section(
        "EFFECTS & MOTION",
        effects::effects_motion_section(state, look, &query),
    );
    section(
        "WINDOW EFFECTS",
        transparency_rules::per_app_rules_section(state, look, &query),
    );
    section(
        "WINDOW DECORATION PACK",
        theme::bar_shadow_glow_section(state, look, &query),
    );
    section(
        "DESKTOP WIDGETS",
        desktop_widgets::section(state, look, &query),
    );

    if let Some(footer) = reset_overrides_footer(state, look, &query) {
        out.push(footer);
    }

    out
}

fn reset_overrides_footer(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let active_is_modified = state
        .theme_catalog
        .iter()
        .find(|e| e.slug == state.theme_snapshot.active_preset)
        .is_some_and(|e| e.ownership == kylver_services::ThemeOwnership::Modified);
    if !active_is_modified || !RESET_OVERRIDES_META.matches(query) {
        return None;
    }
    let active_slug = state.theme_snapshot.active_preset.clone();
    Some(
        row()
            .w_full()
            .pt(look.space.md)
            .justify_end()
            .child(action_button(
                look,
                "appearance-reset-theme-overrides".to_owned(),
                "Reset to stock...",
                Some(IconName::Refresh),
                false,
                false,
                move |s, tx| {
                    s.open_reset_stock_modal_from(
                        &active_slug,
                        "appearance-reset-theme-overrides",
                        tx,
                    );
                },
            )),
    )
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

fn pickers_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();
    let appearance = &state.shell_config.appearance;

    if PICKER_DIFFUSE_BACKDROP_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            PICKER_DIFFUSE_BACKDROP_META.row_spec(),
            appearance.diffuse_backdrop,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.appearance.diffuse_backdrop = on);
            },
        )));
    }

    if PICKER_LIVE_PREVIEW_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            PICKER_LIVE_PREVIEW_META.row_spec(),
            appearance.live_preview_on_navigate,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.appearance.live_preview_on_navigate = on);
            },
        )));
    }

    group_card(look, rows)
}

fn scrollbars_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();
    let expand = state.shell_config.scrollbars.expand_on_hover;

    if SCROLLBARS_EXPAND_META.matches(query) || SCROLLBARS_WIDTH_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            SCROLLBARS_EXPAND_META.row_spec(),
            expand,
            |s, on, tx| {
                s.update_shell_config(|cfg| cfg.scrollbars.expand_on_hover = on);
                if !on {
                    let _ = focus_parent_if_collapsed(
                        tx,
                        "settings-switch-scrollbars-expand",
                        &["appearance-scrollbar-width"],
                    );
                }
            },
        )));
    }

    if expand && SCROLLBARS_WIDTH_META.matches(query) {
        let slider = slider_field_el(
            state,
            look,
            "appearance-scrollbar-width",
            "Expanded scrollbar width",
            |s| &s.scrollbar_hover_width,
            |s| &mut s.scrollbar_hover_width,
            &[],
            false,
            apply_scrollbar_hover_width,
        );
        rows.push(Some(option_row(
            look,
            SCROLLBARS_WIDTH_META.row_spec().indented(),
            slider,
        )));
    }

    group_card(look, rows)
}
