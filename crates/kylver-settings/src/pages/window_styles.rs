// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_tokens::{SemanticTokens, WindowStyleState, resolve_window_style};
use rune::{Color, El, row, text};

use crate::controls::{readable_body_ink, small_medium_font};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult, on_off};
use crate::state::{SettingsPage, SettingsState};

mod brushed_metal_preview;
mod color_picker;
mod editor;
mod editor_footer;
mod fire_preview;
mod liquid_metal_preview;
mod plasma_preview;
mod preview;

pub use color_picker::custom_color_modal;
pub(crate) use color_picker::{ColorDefaultOption, ColorTriggerSpec, color_menu_trigger};

pub const SEARCH_KEYWORDS: &str = "window styles border borders effect glow shadow shadows plasma lightning electric fire flames embers liquid metal brushed aluminum steel wallpaper chrome gold metallic at rest focused dragging moving outline color";

const WINDOW_STYLES_META: SearchMeta = SearchMeta::new(
    "window-styles",
    "Window styles",
    "Edit border, glow and shadow for each window state.",
    "window styles borders effect glow shadow shadows plasma lightning electric fire flames embers liquid metal brushed aluminum steel wallpaper chrome gold metallic at rest focused moving outline color",
);
const BORDER_META: SearchMeta = SearchMeta::new(
    "window-styles-border",
    "Window border",
    "Configure border effect, color, thickness, opacity, placement, and edges.",
    "border borders outline effect plasma lightning electric fire flames embers liquid metal brushed aluminum steel wallpaper chrome gold metallic thickness placement edges",
);
const GLOW_META: SearchMeta = SearchMeta::new(
    "window-styles-glow",
    "Window glow",
    "Configure outer or inner glow color, opacity, blur, and spread.",
    "glow inner outer aura bloom blur spread",
);
const SHADOW_META: SearchMeta = SearchMeta::new(
    "window-styles-shadow",
    "Window shadow",
    "Configure drop shadow color, opacity, blur, spread, and offset.",
    "shadow shadows elevation offset blur spread",
);

const DEFAULT_CONTENT_WIDTH: f32 = 1180.0;

fn window_styles_matches_query(query: &SearchQuery) -> bool {
    if WINDOW_STYLES_META.matches(query) {
        return true;
    }
    query
        .tokens()
        .iter()
        .any(|tok| tok.len() >= 5 && "dragging".contains(tok.as_str()))
        && WINDOW_STYLES_META.matches_with(query, &["dragging"])
}

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(_state: &SettingsState, query: &SearchQuery) -> bool {
    query.is_empty()
        || window_styles_matches_query(query)
        || BORDER_META.matches(query)
        || GLOW_META.matches(query)
        || SHADOW_META.matches(query)
}

struct LayerHitSpec {
    meta: SearchMeta,
    section: &'static str,
    value: &'static str,
    card_key: &'static str,
    switch_key: &'static str,
    linked: bool,
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let tokens = &state.theme_snapshot.tokens;
    let selected = state.window_styles_ui.selected_state;
    let resolved = resolve_window_style(selected, tokens);
    let linked = resolved.inherited_from_at_rest;
    let mut hits = Vec::new();
    if BORDER_META.matches(query) {
        hits.push(layer_hit(LayerHitSpec {
            meta: BORDER_META,
            section: "Border",
            value: on_off(resolved.border.enabled),
            card_key: "window-styles-border-card",
            switch_key: "window-styles-border-enabled",
            linked,
        }));
    }
    if GLOW_META.matches(query) {
        hits.push(layer_hit(LayerHitSpec {
            meta: GLOW_META,
            section: "Glow",
            value: on_off(resolved.glow_enabled),
            card_key: "window-styles-glow-card",
            switch_key: "window-styles-glow-enabled",
            linked,
        }));
    }
    if SHADOW_META.matches(query) {
        hits.push(layer_hit(LayerHitSpec {
            meta: SHADOW_META,
            section: "Shadow",
            value: on_off(resolved.shadow_enabled),
            card_key: "window-styles-shadow-card",
            switch_key: "window-styles-shadow-enabled",
            linked,
        }));
    }
    if hits.is_empty() && window_styles_matches_query(query) {
        hits.push(overview_hit(tokens, selected));
    }
    hits
}

fn overview_hit(tokens: &SemanticTokens, selected: WindowStyleState) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: WINDOW_STYLES_META.id.to_owned(),
        page: SettingsPage::WindowStyles,
        destination: "Personalization \u{00B7} Window styles".into(),
        title: WINDOW_STYLES_META.label.to_owned(),
        current_value: modified_summary_label(tokens),
        scroll_key: "window-styles-preview-strip".to_owned(),
        focus_key: format!("window-styles-tab-{}", selected.as_str()),
    })
}

fn layer_hit(spec: LayerHitSpec) -> SearchResult {
    let focus_key = if spec.linked {
        "window-styles-use-at-rest"
    } else {
        spec.switch_key
    };
    SearchResult::from_spec(HitSpec {
        id: spec.meta.id.to_owned(),
        page: SettingsPage::WindowStyles,
        destination: format!("Window styles \u{00B7} {}", spec.section).into(),
        title: spec.meta.label.to_owned(),
        current_value: spec.value.to_owned(),
        scroll_key: spec.card_key.to_owned(),
        focus_key: focus_key.to_owned(),
    })
}

#[must_use]
pub(super) fn modified_state_count(tokens: &SemanticTokens) -> usize {
    WindowStyleState::ALL
        .into_iter()
        .filter(|&st| tokens.window_styles.has_state_overrides(st))
        .count()
}

#[must_use]
pub(super) fn modified_summary_label(tokens: &SemanticTokens) -> String {
    let count = modified_state_count(tokens);
    if count == 0 {
        "Theme defaults".to_owned()
    } else {
        format!("{count} modified")
    }
}

#[must_use]
pub fn header_theme_pill(state: &SettingsState, look: &KylverLook, compact: bool) -> El {
    let theme_name = editor_footer::active_theme_label(state);
    let label = if compact {
        theme_name
    } else {
        format!("Theme \u{00B7} {theme_name}")
    };
    let c = &look.kit.c;
    let bg = look.transparency.opaque(c.bg_base);
    let ink = readable_body_ink(look, bg, Color::TRANSPARENT, c.text_muted);

    row()
        .key("window-styles-header-theme")
        .role("status")
        .label(label.clone())
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .items_center()
        .child(look.icon_el(IconName::Palette, 14.0, ink))
        .child(
            text(label)
                .font(small_medium_font(look))
                .color(ink)
                .shrink()
                .min_w(0.0)
                .truncate()
                .a11y_hidden(),
        )
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    build_for_width(state, DEFAULT_CONTENT_WIDTH, menu_layer)
}

#[must_use]
pub fn build_for_width(
    state: &SettingsState,
    content_width: f32,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let query = SearchQuery::parse(&state.search_query.text);
    if !matches_query(state, &query) {
        return Vec::new();
    }
    editor::build_styles_editor(state, content_width, menu_layer)
}
