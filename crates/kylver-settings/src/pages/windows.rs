// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{
    DEFAULT_WORKSPACE_COUNT, EditorTarget, MAX_WORKSPACE_COUNT, MIN_WORKSPACE_COUNT,
    WorkspaceSwitchingMode, clamp_workspace_count,
};
use kylver_tokens::{MAX_WINDOW_GAP, SpaceOverride};
use rune::{El, Tx, col, row};

use crate::controls::{
    ChoiceOption, ChoiceSpec, Range, RowSpec, action_button, choice_menu, group_card, icon_button,
    keyed_number_stepper, option_row, section_heading, slider_field_el, switch_row,
};
use crate::pages::extensions::{format_layout_label, layout_target};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult, on_off, stepper_focus_key};
use crate::state::{SettingsPage, SettingsState};

mod preview;

pub const SEARCH_KEYWORDS: &str = "windows workspaces tiling window layout layouts master dwindle scroll floating spacing gaps inner gap outer gap gapless margin padding workspace count slots number linked independent monitor switching sync advanced script edit folder extensions plugins bar widgets";

const WINDOW_LAYOUT_META: SearchMeta = SearchMeta::new(
    "windows-window-layout",
    "Window layout",
    "Choose how tiled windows are arranged on the active workspace.",
    "window layout layouts tiling active master dwindle scroll floating",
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
const WORKSPACE_COUNT_META: SearchMeta = SearchMeta::new(
    "windows-workspace-count",
    "Workspaces",
    "Number of persistent workspace slots (1\u{2013}10). Windows on higher workspaces remain accessible.",
    "workspaces workspace count slots number strip overview",
);
const WORKSPACE_SWITCH_META: SearchMeta = SearchMeta::new(
    "windows-workspace-switching",
    "Link workspaces across monitors",
    "When enabled, switching workspaces moves all independent monitors to the same index together.",
    "workspaces workspace switching linked independent monitor per-monitor sync",
);
const ADVANCED_SCRIPTS_META: SearchMeta = SearchMeta::new(
    "windows-advanced-scripts",
    "Layout scripts & plugins",
    "Manage installed layout plugins, per-workspace overrides, reload plugins, or edit layout.luau.",
    "advanced scripts luau plugins extensions edit layout.luau layouts folder reload overrides layouts.toml",
);
const ADVANCED_BAR_META: SearchMeta = SearchMeta::new(
    "windows-advanced-bar",
    "Bar workspace widget",
    "Place, reorder, or remove the Workspaces indicator in the status bar.",
    "advanced bar widget widgets placement zones reorder",
);

const STATIC_METAS: &[SearchMeta] = &[
    INNER_GAP_META,
    OUTER_GAP_META,
    WORKSPACE_COUNT_META,
    WORKSPACE_SWITCH_META,
    ADVANCED_SCRIPTS_META,
    ADVANCED_BAR_META,
];

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    query.is_empty()
        || layout_matches(state, query)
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
        hits.push(SearchResult::from_spec(HitSpec {
            id: WINDOW_LAYOUT_META.id.to_owned(),
            page: SettingsPage::Windows,
            destination: "Windows & Workspaces \u{00B7} Layout".into(),
            title: WINDOW_LAYOUT_META.label.to_owned(),
            current_value: format_layout_label(&state.diagnostics.active_layout),
            scroll_key: format!("settings-row-{}", WINDOW_LAYOUT_META.id),
            focus_key: "settings-choice-windows-active-layout-toggle".to_owned(),
        }));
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
        let count = clamp_workspace_count(state.shell_config.workspace_count);
        hits.push(SearchResult::from_spec(HitSpec {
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
        }));
    }
    if WORKSPACE_SWITCH_META.matches(query) {
        let linked = state.shell_config.workspace_switching == WorkspaceSwitchingMode::Linked;
        hits.push(SearchResult::from_spec(HitSpec {
            id: WORKSPACE_SWITCH_META.id.to_owned(),
            page: SettingsPage::Windows,
            destination: "Windows & Workspaces \u{00B7} Workspaces".into(),
            title: WORKSPACE_SWITCH_META.label.to_owned(),
            current_value: on_off(linked).to_owned(),
            scroll_key: format!("settings-row-{}", WORKSPACE_SWITCH_META.id),
            focus_key: format!("settings-switch-{}", WORKSPACE_SWITCH_META.id),
        }));
    }
    hits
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

fn layout_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    let active_id = state.diagnostics.active_layout.as_str();
    let active_label = format_layout_label(active_id);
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

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    let mut sections = SectionList {
        out: Vec::new(),
        look,
    };

    sections.push(
        "WINDOW LAYOUT",
        "windows-layout-section",
        layout_section(state, &query, menu_layer),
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
    sections.push(
        "ADVANCED",
        "windows-advanced-section",
        advanced_section(state, &query),
    );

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

fn layout_section(
    state: &SettingsState,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    if !layout_matches(state, query) {
        return None;
    }
    let look = &state.look;
    let picker = layout_picker(state, menu_layer);
    let active_id = state.diagnostics.active_layout.as_str();
    let active_label = format_layout_label(active_id);
    let space = &state.theme_snapshot.tokens.space;
    let gap_note = if space.inner_gap <= 0.0 && space.outer_gap <= 0.0 {
        format!("{active_label} \u{00B7} Gapless")
    } else {
        format!(
            "{active_label} \u{00B7} {:.0} px inner \u{00B7} {:.0} px outer",
            space.inner_gap, space.outer_gap
        )
    };
    let preview_el = preview::layout_example(
        look,
        preview::LayoutPreviewSpec {
            active_layout: active_id,
            layout_label: &active_label,
            inner_gap: space.inner_gap,
            outer_gap: space.outer_gap,
        },
    );

    group_card(
        look,
        vec![
            Some(option_row(look, WINDOW_LAYOUT_META.row_spec(), picker)),
            Some(option_row(
                look,
                RowSpec::new("windows-layout-example", "Layout example", &gap_note),
                preview_el,
            )),
        ],
    )
}

fn layout_picker(state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let active_layout = state.diagnostics.active_layout.clone();
    let active_display = format_layout_label(&active_layout);

    let options: Vec<ChoiceOption> = state
        .diagnostics
        .available_layouts
        .iter()
        .map(|id| {
            let layout_id = id.clone();
            let selected = *id == active_layout;
            ChoiceOption::new(format_layout_label(id), selected, move |s, _| {
                s.set_layout(&layout_id);
            })
        })
        .collect();

    choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("windows-active-layout"),
            title: Cow::Borrowed("Window layout"),
            current: active_display,
            disabled: options.is_empty(),
            options,
        },
        menu_layer,
    )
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
        "Workspaces".to_owned(),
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

fn advanced_section(state: &SettingsState, query: &SearchQuery) -> Option<El> {
    let look = &state.look;
    let mut rows = Vec::new();

    if ADVANCED_SCRIPTS_META.matches(query) {
        let edit_target = layout_target(state);
        let folder_target = EditorTarget::Directory(state.diagnostics.layouts_dir.clone());
        let controls = row()
            .gaps(6.0, 8.0)
            .flex_wrap()
            .min_w(0.0)
            .max_w_full()
            .items_center()
            .child(action_button(
                look,
                "windows-open-extensions".to_owned(),
                "Open Extensions",
                Some(IconName::ArrowRight),
                false,
                false,
                |s, _| s.navigate_to(SettingsPage::Extensions),
            ))
            .child(action_button(
                look,
                "windows-edit-active-layout".to_owned(),
                "Edit Active Layout",
                Some(IconName::Code),
                false,
                false,
                move |s, _| s.open_in_editor(&edit_target),
            ))
            .child(icon_button(
                look,
                "windows-open-layouts-folder".to_owned(),
                "Open Layouts Folder",
                IconName::FolderOpen,
                false,
                move |s, _| s.open_in_editor(&folder_target),
            ));
        rows.push(Some(option_row(
            look,
            ADVANCED_SCRIPTS_META.row_spec(),
            controls,
        )));
    }

    if ADVANCED_BAR_META.matches(query) {
        let btn = action_button(
            look,
            "windows-open-bar".to_owned(),
            "Open Bar",
            Some(IconName::ArrowRight),
            false,
            false,
            |s, _| s.navigate_to(SettingsPage::Bar),
        );
        rows.push(Some(option_row(look, ADVANCED_BAR_META.row_spec(), btn)));
    }

    group_card(look, rows)
}
