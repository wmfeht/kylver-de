// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use kylver_services::{
    DEFAULT_WORKSPACE_COUNT, MAX_WORKSPACE_COUNT, MIN_WORKSPACE_COUNT, WorkspaceSwitchingMode,
    clamp_workspace_count,
};
use kylver_tokens::{MAX_WINDOW_GAP, SpaceOverride};
use rune::{El, Tx, col, row, text};

use crate::controls::{
    Range, card_surface, group_card, keyed_number_stepper, mix_srgb, option_row, readable_body_ink,
    row_desc_font, row_title_font, section_heading, slider_field_el, switch_row,
};
use crate::pages::extensions::format_layout_label;
use crate::pages::linked::trailing_icon_link_button;
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult, on_off, stepper_focus_key};
use crate::state::{SettingsPage, SettingsState};

mod preview;
mod styles_color_picker;
mod styles_editor;
mod styles_editor_footer;
mod styles_fire_preview;
mod styles_liquid_metal_preview;
mod styles_plasma_preview;
mod styles_preview;

pub use styles_color_picker::custom_color_modal;

pub const SEARCH_KEYWORDS: &str = "windows workspaces tiling window layout layouts master dwindle scroll floating spacing gaps inner gap outer gap gapless margin padding workspace count slots number linked independent monitor switching sync extensions window styles border effect glow shadow plasma lightning electric fire flames embers liquid metal chrome gold metallic at rest focused dragging moving";

const WINDOW_LAYOUT_META: SearchMeta = SearchMeta::new(
    "windows-window-layout",
    "Window layout",
    "Preview the active tiling layout and open its controls in Extensions.",
    "window layout layouts tiling active current master dwindle scroll floating extensions",
);
const INNER_GAP_META: SearchMeta = SearchMeta::new(
    "window-inner-gap",
    "Inner gap",
    "Between tiled windows",
    "window spacing gaps inner gap gapless tiling padding pixels layout",
);
const OUTER_GAP_META: SearchMeta = SearchMeta::new(
    "window-outer-gap",
    "Outer gap",
    "Between tiled windows and screen edges",
    "window spacing gaps outer gap gapless tiling margin edges pixels layout",
);
const WORKSPACE_COUNT_META: SearchMeta = SearchMeta::new(
    "windows-workspace-count",
    "Workspace count",
    "Keep 1\u{2013}10 persistent workspaces.",
    "workspaces workspace count slots number strip overview",
);
const WORKSPACE_SWITCH_META: SearchMeta = SearchMeta::new(
    "windows-workspace-switching",
    "Link workspaces across monitors",
    "Switch all monitors to the same workspace number.",
    "workspaces workspace switching linked independent monitor per-monitor sync",
);
const WINDOW_STYLES_META: SearchMeta = SearchMeta::new(
    "windows-styles",
    "Window styles",
    "Edit border, glow and shadow for each window state.",
    "window styles borders effect glow shadow plasma lightning electric fire flames embers liquid metal chrome gold metallic at rest focused moving outline color",
);

const STATIC_METAS: &[SearchMeta] = &[
    INNER_GAP_META,
    OUTER_GAP_META,
    WORKSPACE_COUNT_META,
    WORKSPACE_SWITCH_META,
    WINDOW_STYLES_META,
];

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
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    query.is_empty()
        || layout_matches(state, query)
        || window_styles_matches_query(query)
        || STATIC_METAS.iter().any(|meta| meta.matches(query))
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    let t = &state.theme_snapshot.tokens;
    if layout_matches(state, query) {
        hits.push(layout_hit(state));
    }
    if INNER_GAP_META.matches(query) {
        hits.push(gap_hit(
            INNER_GAP_META,
            t.space.inner_gap,
            "windows-window-inner-gap",
        ));
    }
    if OUTER_GAP_META.matches(query) {
        hits.push(gap_hit(
            OUTER_GAP_META,
            t.space.outer_gap,
            "windows-window-outer-gap",
        ));
    }
    if WORKSPACE_COUNT_META.matches(query) {
        hits.push(workspace_count_hit(state));
    }
    if WORKSPACE_SWITCH_META.matches(query) {
        hits.push(workspace_switch_hit(state));
    }
    if window_styles_matches_query(query) {
        hits.push(window_styles_hit(t));
    }
    hits
}

fn layout_hit(state: &SettingsState) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: WINDOW_LAYOUT_META.id.to_owned(),
        page: SettingsPage::Windows,
        destination: "Windows & Workspaces \u{00B7} Layout".into(),
        title: WINDOW_LAYOUT_META.label.to_owned(),
        current_value: active_layout_label(state),
        scroll_key: format!("settings-row-{}", WINDOW_LAYOUT_META.id),
        focus_key: "windows-open-extensions".to_owned(),
    })
}

fn workspace_count_hit(state: &SettingsState) -> SearchResult {
    let count = clamp_workspace_count(state.shell_config.workspace_count);
    SearchResult::from_spec(HitSpec {
        id: WORKSPACE_COUNT_META.id.to_owned(),
        page: SettingsPage::Windows,
        destination: "Windows & Workspaces \u{00B7} Workspaces".into(),
        title: WORKSPACE_COUNT_META.label.to_owned(),
        current_value: count.to_string(),
        scroll_key: format!("settings-row-{}", WORKSPACE_COUNT_META.id),
        focus_key: stepper_focus_key(
            "windows-workspace-count",
            f64::from(count),
            f64::from(MAX_WORKSPACE_COUNT),
        ),
    })
}

fn workspace_switch_hit(state: &SettingsState) -> SearchResult {
    let linked = state.shell_config.workspace_switching == WorkspaceSwitchingMode::Linked;
    SearchResult::from_spec(HitSpec {
        id: WORKSPACE_SWITCH_META.id.to_owned(),
        page: SettingsPage::Windows,
        destination: "Windows & Workspaces \u{00B7} Workspaces".into(),
        title: WORKSPACE_SWITCH_META.label.to_owned(),
        current_value: on_off(linked).to_owned(),
        scroll_key: format!("settings-row-{}", WORKSPACE_SWITCH_META.id),
        focus_key: format!("settings-switch-{}", WORKSPACE_SWITCH_META.id),
    })
}

fn window_styles_hit(tokens: &kylver_tokens::SemanticTokens) -> SearchResult {
    let modified_count = kylver_tokens::WindowStyleState::ALL
        .into_iter()
        .filter(|&st| tokens.window_styles.has_state_overrides(st))
        .count();
    let current_value = if modified_count == 0 {
        "Theme defaults".to_owned()
    } else {
        format!("{modified_count} modified")
    };
    SearchResult::from_spec(HitSpec {
        id: WINDOW_STYLES_META.id.to_owned(),
        page: SettingsPage::Windows,
        destination: "Windows & Workspaces \u{00B7} Window styles".into(),
        title: WINDOW_STYLES_META.label.to_owned(),
        current_value,
        scroll_key: "windows-styles-section".to_owned(),
        focus_key: "windows-open-styles-editor".to_owned(),
    })
}

fn gap_hit(meta: SearchMeta, value_px: f32, focus_key: &'static str) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::Windows,
        destination: "Windows & Workspaces \u{00B7} Spacing".into(),
        title: meta.label.to_owned(),
        current_value: format!("{value_px:.0} px"),
        scroll_key: format!("settings-row-{}", meta.id),
        focus_key: focus_key.to_owned(),
    })
}

fn active_layout_label(state: &SettingsState) -> String {
    state
        .resolve_active_layout_id()
        .and_then(|id| state.layouts.iter().find(|l| l.id == id))
        .map_or_else(
            || format_layout_label(&state.diagnostics.active_layout),
            |l| l.name.clone(),
        )
}

fn layout_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    let active_id = state.diagnostics.active_layout.as_str();
    let active_label = active_layout_label(state);
    if WINDOW_LAYOUT_META.matches_with(query, &[active_id, &active_label]) {
        return true;
    }
    state.diagnostics.available_layouts.iter().any(|id| {
        let label = format_layout_label(id);
        WINDOW_LAYOUT_META.matches_with(query, &[id.as_str(), &label])
    })
}

pub fn apply_window_inner_gap(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = px.clamp(0.0, f64::from(MAX_WINDOW_GAP)).round() as f32;
    state.patch_space(SpaceOverride {
        inner_gap: Some(clamped),
        ..SpaceOverride::default()
    });
}

pub fn apply_window_outer_gap(state: &mut SettingsState, px: f64, _tx: &mut Tx) {
    let clamped = px.clamp(0.0, f64::from(MAX_WINDOW_GAP)).round() as f32;
    state.patch_space(SpaceOverride {
        outer_gap: Some(clamped),
        ..SpaceOverride::default()
    });
}

const CARD_H_PAD: f32 = 18.0;
const LABEL_MIN_WIDTH: f32 = 120.0;
const DEFAULT_CONTENT_WIDTH: f32 = 1024.0;
const CAPTION_BASE_MIX: f32 = 0.30;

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
    if state.window_styles_ui.editor_open && state.search_query.text.trim().is_empty() {
        return styles_editor::build_styles_editor(state, content_width, menu_layer);
    }

    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    let mut sections = SectionList {
        out: Vec::new(),
        look,
    };

    sections.push(
        "WINDOW LAYOUT",
        "windows-layout-section",
        layout_section(state, &query, content_width),
    );
    sections.push(
        "WINDOW SPACING",
        "windows-spacing-section",
        spacing_section(state, &query),
    );
    sections.push(
        "WORKSPACES",
        "windows-workspaces-section",
        workspaces_section(state, &query),
    );
    if query.is_empty() || window_styles_matches_query(&query) {
        sections.out.push(styles_preview::overview_styles_section(
            state,
            content_width,
        ));
    }

    sections.out
}

struct SectionList<'a> {
    out: Vec<El>,
    look: &'a KylverLook,
}

impl SectionList<'_> {
    fn push(&mut self, title: &str, key: &'static str, card: Option<El>) {
        let Some(card) = card else {
            return;
        };
        let first = self.out.is_empty();
        self.out.push(
            col()
                .key(key)
                .w_full()
                .min_w(0.0)
                .child(section_heading(self.look, title, first))
                .child(card),
        );
    }
}

fn layout_label_block(look: &KylverLook, active_label: String, stacked: bool) -> El {
    let c = &look.kit.c;
    let card_bg = card_surface(look);
    let preferred_caption = mix_srgb(c.text_muted, c.text_base, CAPTION_BASE_MIX);
    let caption_ink = readable_body_ink(look, c.bg_base, card_bg, preferred_caption);
    let title_ink = readable_body_ink(look, c.bg_base, card_bg, c.text_strong);

    let base = col()
        .gap(2.0)
        .child(
            text("Current layout")
                .key("windows-layout-caption")
                .font(row_desc_font(look))
                .color(caption_ink),
        )
        .child(
            text(active_label)
                .key("settings-row-title-windows-window-layout")
                .font(row_title_font(look))
                .color(title_ink)
                .wrap(),
        );
    if stacked {
        base.w_full().min_w(0.0)
    } else {
        base.grow(1.0).shrink().min_w(LABEL_MIN_WIDTH)
    }
}

fn layout_section(state: &SettingsState, query: &SearchQuery, content_width: f32) -> Option<El> {
    if !layout_matches(state, query) {
        return None;
    }
    let look = &state.look;
    let active_id = state.diagnostics.active_layout.as_str();
    let active_label = active_layout_label(state);
    let space = &state.theme_snapshot.tokens.space;

    let preview_el = preview::layout_example(
        look,
        preview::LayoutPreviewSpec {
            active_layout: active_id,
            layout_label: &active_label,
            inner_gap: space.inner_gap,
            outer_gap: space.outer_gap,
        },
    );

    let leading_min_w = preview::PREVIEW_WIDTH + look.space.xl + LABEL_MIN_WIDTH;
    let stack_leading = content_width - CARD_H_PAD * 2.0 < leading_min_w;
    let label_block = layout_label_block(look, active_label, stack_leading);

    let leading = if stack_leading {
        col()
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .items_start()
            .child(preview_el)
            .child(label_block)
    } else {
        row()
            .grow(1.0)
            .shrink()
            .min_w(leading_min_w)
            .gap(look.space.xl)
            .items_center()
            .child(preview_el)
            .child(label_block)
    };

    let open_btn = trailing_icon_link_button(
        look,
        "windows-open-extensions".to_owned(),
        "Open in Extensions",
        |s, tx| s.open_active_layout_in_extensions(tx),
    );

    let content = row()
        .key("settings-row-windows-window-layout")
        .w_full()
        .min_w(0.0)
        .px(CARD_H_PAD)
        .py(16.0)
        .flex_wrap()
        .gaps(12.0, look.space.xl)
        .items_center()
        .child(leading)
        .child(open_btn);

    group_card(look, vec![Some(content)])
}

fn spacing_section(state: &SettingsState, query: &SearchQuery) -> Option<El> {
    let look = &state.look;
    let mut rows = Vec::new();

    if INNER_GAP_META.matches(query) {
        let slider = slider_field_el(
            state,
            look,
            "windows-window-inner-gap",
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
            "windows-window-outer-gap",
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

fn workspaces_section(state: &SettingsState, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();
    if WORKSPACE_COUNT_META.matches(query) {
        rows.push(Some(workspace_count_row(state)));
    }
    if WORKSPACE_SWITCH_META.matches(query) {
        rows.push(Some(workspace_switching_row(state)));
    }
    group_card(&state.look, rows)
}

fn workspace_count_row(state: &SettingsState) -> El {
    let look = &state.look;
    let count = clamp_workspace_count(state.shell_config.workspace_count);
    let ctrl = keyed_number_stepper(
        look,
        "windows-workspace-count".to_owned(),
        "Workspace count".to_owned(),
        f64::from(count),
        Range::new(
            f64::from(MIN_WORKSPACE_COUNT),
            f64::from(MAX_WORKSPACE_COUNT),
            1.0,
        ),
        "",
        false,
        |s, v, _| {
            s.set_workspace_count(v.round().max(1.0) as u32);
        },
    );
    option_row(
        look,
        WORKSPACE_COUNT_META
            .row_spec()
            .overridden(count != DEFAULT_WORKSPACE_COUNT),
        ctrl,
    )
}

fn workspace_switching_row(state: &SettingsState) -> El {
    let look = &state.look;
    let linked = state.shell_config.workspace_switching == WorkspaceSwitchingMode::Linked;
    switch_row(
        look,
        WORKSPACE_SWITCH_META.row_spec().overridden(linked),
        linked,
        |s, on, _| {
            let mode = if on {
                WorkspaceSwitchingMode::Linked
            } else {
                WorkspaceSwitchingMode::Independent
            };
            s.set_workspace_switching(mode);
        },
    )
}
