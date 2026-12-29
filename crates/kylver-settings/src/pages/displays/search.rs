// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::OutputSummary;

use super::{
    arrangement, format_refresh_label, format_resolution_label, gpu, hdr, hdr_windows,
    is_independent_output, lighting, selected, selected_display, wizard_active_on,
};
use crate::display_identity::{display_identities, format_display_label, output_matches_query};
use crate::search::SearchQuery;
use crate::search_results::{HitSpec, SearchResult};
use crate::state::{SettingsPage, SettingsState};

fn always_visible_matches(
    state: &SettingsState,
    sel: Option<&OutputSummary>,
    query: &SearchQuery,
) -> bool {
    arrangement::matches_query(state, sel, query)
        || lighting::brightness_matches_query(state, sel, query)
        || lighting::night_light_matches_query(state, query)
        || gpu::matches_query(state, query)
        || hdr::capture_matches_query(query)
        || hdr_windows::matches_query(state, query)
}

fn selected_section_matches(
    state: &SettingsState,
    sel: &OutputSummary,
    query: &SearchQuery,
) -> bool {
    wizard_active_on(state, sel)
        || selected::matches_query(state, sel, query)
        || super::color_profile_view::matches_query(query)
        || hdr::calibration_matches_query(state, sel, query)
}

pub(super) fn matches_any_meta(state: &SettingsState, query: &SearchQuery) -> bool {
    let sel = selected_display(state);
    if always_visible_matches(state, sel, query) {
        return true;
    }
    sel.is_some_and(|s| selected_section_matches(state, s, query))
}

fn search_outputs(state: &SettingsState) -> &[OutputSummary] {
    if !state.display_draft_outputs.is_empty() {
        &state.display_draft_outputs
    } else {
        &state.displays.outputs
    }
}

pub(super) fn selected_matches_output(
    state: &SettingsState,
    sel: Option<&OutputSummary>,
    query: &SearchQuery,
) -> bool {
    if query.is_empty() {
        return false;
    }
    let Some(sel) = sel else {
        return false;
    };
    let outputs = search_outputs(state);
    let identities = display_identities(outputs);
    identities
        .iter()
        .find(|id| id.connector == sel.name)
        .is_some_and(|id| output_matches_query(sel, id, query))
}

fn output_search_status(
    outputs: &[OutputSummary],
    out: &OutputSummary,
    is_selected: bool,
) -> String {
    let prefix = if is_selected { "Selected" } else { "Select" };
    if !out.enabled {
        return format!("{prefix} \u{00B7} Disabled");
    }
    if let Some(target) = out
        .mirror_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let target_label = format_display_label(outputs, target);
        return format!("{prefix} \u{00B7} Mirror of {target_label}");
    }
    let res = format_resolution_label(out.width, out.height);
    if out.refresh_mhz > 0 {
        format!(
            "{prefix} \u{00B7} {res} \u{00B7} {}",
            format_refresh_label(out.refresh_mhz)
        )
    } else {
        format!("{prefix} \u{00B7} {res}")
    }
}

pub(super) fn output_search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    let outputs = search_outputs(state);
    let identities = display_identities(outputs);
    let selected_name = selected_display(state).map(|o| o.name.as_str());
    let mut hits = Vec::new();
    for (out, id) in outputs.iter().zip(&identities) {
        if !output_matches_query(out, id, query) {
            continue;
        }
        let is_selected = selected_name == Some(out.name.as_str());
        let focus_key = if !is_independent_output(out) && outputs.len() >= 2 {
            format!("displays-other-selector-{}", out.name)
        } else {
            "displays-identify".to_owned()
        };
        hits.push(
            SearchResult::from_spec(HitSpec {
                id: format!("display-output-{}", out.name),
                page: SettingsPage::Displays,
                destination: "Displays".into(),
                title: id.full_label.clone(),
                current_value: output_search_status(outputs, out, is_selected),
                scroll_key: "settings-page-body-displays".to_owned(),
                focus_key,
            })
            .with_connector(out.name.clone()),
        );
    }
    hits
}

pub(super) fn matches_output(state: &SettingsState, query: &SearchQuery) -> bool {
    outputs_match_query(&state.displays.outputs, query)
        || outputs_match_query(&state.display_draft_outputs, query)
}

fn outputs_match_query(outputs: &[OutputSummary], query: &SearchQuery) -> bool {
    let identities = display_identities(outputs);
    outputs
        .iter()
        .zip(&identities)
        .any(|(out, id)| output_matches_query(out, id, query))
}
