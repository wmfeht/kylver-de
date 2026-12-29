// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::OutputSummary;
use kylver_tokens::hdr::{
    DEFAULT_SDR_WHITE_NITS, MAX_SDR_WHITE_NITS, MIN_SDR_WHITE_NITS, OutputHdrConfig,
    OutputHdrPatch, SdrPatchField, SdrToHdrConfig, SdrToHdrPatch,
};
use rune::{El, row};

use super::{SectionContext, hdr_calibration_view};
use crate::controls::{
    BadgeTone, DISABLED_OPACITY, LockedSliderSpec, Range, RowSpec, action_button, badge_pill,
    group_card, keyed_slider_with_lock, option_row, switch_control,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

pub(super) use super::hdr_capture::{capture_matches_query, capture_section};

pub(super) const HDR_TOGGLE_META: SearchMeta = SearchMeta::new(
    "displays-hdr",
    "High Dynamic Range (HDR)",
    "Enable binary HDR mode (ST 2084 PQ, BT.2020). Confirmed via a 15-second safety countdown.",
    "displays display monitor hdr high dynamic range pq st2084 bt2020 10-bit 12-bit edid nits override unverified",
);

const SDR_WHITE_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-white",
    "SDR content brightness",
    "Diffuse white for SDR apps and desktop chrome (50\u{2013}1000 nits, default 203).",
    "hdr sdr content brightness white level nits desktop shell linked",
);
const OPEN_CONFIG_META: SearchMeta = SearchMeta::new(
    "hdr-open-config",
    "Advanced HDR settings",
    "Edit MaxCLL/MaxFALL, min luminance, EOTF/gamma, tone mapping, ITM/AutoHDR, gamut, bpc, and metadata mode in hdr.toml.",
    "hdr config toml advanced maxcll maxfall min luminance peak luminance eotf gamma tone mapping bt2390 itm autohdr gamut bpc metadata open editor",
);
const FORCE_CAPABLE_META: SearchMeta = SearchMeta::new(
    "hdr-force-capable",
    "Allow unverified HDR (EDID override)",
    "Forces HDR toggle availability on displays missing CTA-861 HDR metadata blocks. May produce blank or clipped output.",
    "hdr calibration unverified edid override force",
);

#[must_use]
pub(super) fn is_hdr_controls_visible(selected: &OutputSummary) -> bool {
    selected.enabled && selected.hdr_active && selected.hdr_revert_remaining_secs.is_none()
}

fn should_show_force_capable(selected: &OutputSummary, cfg: &OutputHdrConfig) -> bool {
    selected.enabled && (!selected.hdr_capable || cfg.force_hdr_capable)
}

fn wizard_active_on(state: &SettingsState, selected: &OutputSummary) -> bool {
    let wizard = &state.hdr.calibration_wizard;
    wizard.is_active() && wizard.active_output() == Some(selected.name.as_str())
}

const PEAK_DISCOVERY_FIELDS: &[&str] = &["peak", "luminance", "hdr", "nits", "toml"];

pub(super) fn peak_luminance_query(query: &SearchQuery) -> bool {
    if query.is_empty() {
        return false;
    }
    let has_peak_term = query.tokens().iter().any(|tok| {
        crate::search::contains_icase("peak", tok)
            || crate::search::contains_icase("luminance", tok)
    });
    has_peak_term && query.matches_fields(PEAK_DISCOVERY_FIELDS)
}

fn matches_active_calibration(
    state: &SettingsState,
    selected: &OutputSummary,
    cfg: &OutputHdrConfig,
    query: &SearchQuery,
) -> bool {
    let wizard_entry = !wizard_active_on(state, selected);
    if wizard_entry && hdr_calibration_view::wizard_matches_query(query) {
        return true;
    }
    let white_desc = sdr_white_description(cfg);
    SDR_WHITE_META.matches_with(query, &[white_desc.as_str()]) || OPEN_CONFIG_META.matches(query)
}

pub(super) fn calibration_matches_query(
    state: &SettingsState,
    selected: &OutputSummary,
    query: &SearchQuery,
) -> bool {
    let cfg = state.hdr_output_config(&selected.name);
    if should_show_force_capable(selected, &cfg) && FORCE_CAPABLE_META.matches(query) {
        return true;
    }
    if is_hdr_controls_visible(selected) {
        return matches_active_calibration(state, selected, &cfg, query);
    }
    selected.enabled && peak_luminance_query(query)
}

#[must_use]
pub(super) fn effective_output_sdr(state: &SettingsState, cfg: &OutputHdrConfig) -> SdrToHdrConfig {
    let base = state.hdr.defaults.sdr;
    let mut resolved = base;
    cfg.sdr_defaults.apply_to(&mut resolved, &base);
    resolved
}

fn sdr_white_description(cfg: &OutputHdrConfig) -> String {
    if cfg.link_desktop_to_sdr_default {
        SDR_WHITE_META.description.to_owned()
    } else {
        format!(
            "Diffuse white for SDR apps (desktop white unlinked at {:.0} nits in hdr.toml).",
            cfg.desktop_sdr_white_nits
        )
    }
}

pub(super) fn sdr_white_reset_patch(global_default: f32) -> OutputHdrPatch {
    let sdr_defaults = if (global_default - DEFAULT_SDR_WHITE_NITS).abs() <= 0.5 {
        SdrToHdrPatch {
            clear_fields: vec![SdrPatchField::SdrWhiteNits],
            ..SdrToHdrPatch::default()
        }
    } else {
        SdrToHdrPatch {
            sdr_white_nits: Some(DEFAULT_SDR_WHITE_NITS),
            ..SdrToHdrPatch::default()
        }
    };
    OutputHdrPatch {
        sdr_defaults: Some(sdr_defaults),
        ..OutputHdrPatch::default()
    }
}

#[derive(Clone, Copy)]
struct OutputRowTarget<'a> {
    selected: &'a OutputSummary,
    cfg: &'a OutputHdrConfig,
    locked: bool,
}

pub(super) fn calibration_section(
    ctx: &SectionContext<'_>,
    selected: &OutputSummary,
) -> Option<El> {
    let state = ctx.state;
    let look = &state.look;
    let cfg = state.hdr_output_config(&selected.name);
    let target = OutputRowTarget {
        selected,
        cfg: &cfg,
        locked: state.is_calibration_mutation_locked(Some(&selected.name)),
    };
    let show_active = is_hdr_controls_visible(selected);
    let show_force = should_show_force_capable(selected, &cfg);
    let mut rows = Vec::new();
    if target.locked {
        rows.push(Some(calibration_lock_banner_row(look, &selected.name)));
    }
    if show_active {
        append_active_rows(ctx, target, &mut rows);
    } else if should_show_inactive_open_config(ctx, selected) {
        rows.push(Some(open_config_inactive_row(look, selected, &cfg)));
    }
    ctx.push_if(
        &mut rows,
        show_force && (ctx.matches(FORCE_CAPABLE_META) || peak_luminance_query(ctx.query)),
        || force_capable_row(look, target),
    );
    group_card(look, rows)
}

fn should_show_inactive_open_config(ctx: &SectionContext<'_>, selected: &OutputSummary) -> bool {
    if !selected.enabled {
        return false;
    }
    if peak_luminance_query(ctx.query) {
        return true;
    }
    let row_key = format!("settings-row-{}-{}", OPEN_CONFIG_META.id, selected.name);
    ctx.query.is_empty() && ctx.state.is_row_revealed(&row_key)
}

fn append_active_rows(
    ctx: &SectionContext<'_>,
    target: OutputRowTarget<'_>,
    rows: &mut Vec<Option<El>>,
) {
    let state = ctx.state;
    let selected = target.selected;
    let white_desc = sdr_white_description(target.cfg);
    ctx.push_if(
        rows,
        ctx.matches_with(SDR_WHITE_META, &[white_desc.as_str()]),
        || sdr_content_brightness_row(state, target, &white_desc),
    );
    let show_wizard_entry = !wizard_active_on(state, selected);
    ctx.push_if(
        rows,
        show_wizard_entry && ctx.matches(hdr_calibration_view::WIZARD_META),
        || hdr_calibration_view::calibration_entry_row(state, selected),
    );
    ctx.push_if(rows, ctx.matches(OPEN_CONFIG_META), || {
        open_config_row(&state.look, selected)
    });
}

fn calibration_lock_banner_row(look: &KylverLook, output_name: &str) -> El {
    let key = format!("hdr-calibration-lock-{output_name}");
    option_row(
        look,
        RowSpec::new(
            &key,
            "Calibration in progress",
            "HDR output settings are temporarily locked while patches are being measured or verified.",
        ),
        badge_pill(look, "Locked", BadgeTone::Accent),
    )
}

fn sdr_white_slider(
    state: &SettingsState,
    target: OutputRowTarget<'_>,
    key: &str,
    current: f32,
) -> El {
    let look = &state.look;
    let conn = target.selected.name.clone();
    keyed_slider_with_lock(
        state,
        look,
        LockedSliderSpec {
            key: key.to_owned(),
            label: format!("{} SDR content brightness", target.selected.name),
            value: f64::from(current),
            range: Range::new(
                f64::from(MIN_SDR_WHITE_NITS),
                f64::from(MAX_SDR_WHITE_NITS),
                1.0,
            )
            .page(25.0),
            unit: " nit",
            disabled: target.locked,
        },
        move |s, v, _| {
            s.update_hdr_output(
                &conn,
                OutputHdrPatch {
                    sdr_defaults: Some(SdrToHdrPatch {
                        sdr_white_nits: Some(v as f32),
                        ..SdrToHdrPatch::default()
                    }),
                    ..OutputHdrPatch::default()
                },
            );
        },
    )
}

fn sdr_content_brightness_row(
    state: &SettingsState,
    target: OutputRowTarget<'_>,
    desc: &str,
) -> El {
    let look = &state.look;
    let sdr = effective_output_sdr(state, target.cfg);
    let current = sdr
        .sdr_white_nits
        .clamp(MIN_SDR_WHITE_NITS, MAX_SDR_WHITE_NITS);
    let global_default = state.hdr.defaults.sdr.sdr_white_nits;
    let global_is_default = (global_default - DEFAULT_SDR_WHITE_NITS).abs() <= 0.5;
    let is_default = (current - DEFAULT_SDR_WHITE_NITS).abs() <= 0.5
        && (!global_is_default || target.cfg.sdr_defaults.sdr_white_nits.is_none());
    let key = format!("{}-{}", SDR_WHITE_META.id, target.selected.name);
    let conn_reset = target.selected.name.clone();
    let slider = sdr_white_slider(state, target, &key, current);
    let reset = action_button(
        look,
        format!("{key}-reset"),
        "Reset",
        Some(IconName::Refresh),
        false,
        target.locked || is_default,
        move |s, _| {
            s.update_hdr_output(&conn_reset, sdr_white_reset_patch(global_default));
        },
    );
    option_row(
        look,
        RowSpec {
            key: &key,
            description: desc,
            ..SDR_WHITE_META.row_spec()
        }
        .overridden(!is_default)
        .disabled(target.locked),
        row()
            .gap(8.0)
            .items_center()
            .layer_opacity(if target.locked { DISABLED_OPACITY } else { 1.0 })
            .child(slider)
            .child(reset),
    )
}

fn open_config_inactive_row(
    look: &KylverLook,
    selected: &OutputSummary,
    cfg: &OutputHdrConfig,
) -> El {
    let key = format!("{}-{}", OPEN_CONFIG_META.id, selected.name);
    let desc = if !selected.hdr_capable && !cfg.force_hdr_capable {
        "No CTA-861 HDR metadata detected on this display. Enable 'Allow unverified HDR (EDID override)' below if supported, or edit peak luminance in hdr.toml."
    } else {
        "Requires High Dynamic Range (HDR) to be turned on for live HDR output. Peak luminance and MaxCLL/MaxFALL can be edited in hdr.toml."
    };
    let btn = action_button(
        look,
        format!("{key}-btn"),
        "Open hdr.toml",
        Some(IconName::FileCode),
        false,
        false,
        |s, _| s.open_hdr_config_in_editor(),
    );
    option_row(
        look,
        RowSpec {
            key: &key,
            description: desc,
            ..OPEN_CONFIG_META.row_spec()
        }
        .indented(),
        btn,
    )
}

fn output_hdr_status(
    state: &SettingsState,
    selected: &OutputSummary,
    capable: bool,
) -> HdrRowStatus {
    let live = state
        .displays
        .outputs
        .iter()
        .find(|o| o.name == selected.name);
    hdr_row_status(selected, live, capable)
}

fn hdr_status_label(status: HdrRowStatus) -> &'static str {
    match status {
        HdrRowStatus::Unsupported => "Unsupported",
        HdrRowStatus::Disabled => "Display off",
        HdrRowStatus::StagedOn => "Staged on",
        HdrRowStatus::StagedOff { live_active: true } => "Active \u{00B7} Staged off",
        HdrRowStatus::StagedOff { live_active: false } => "Staged off",
        HdrRowStatus::PendingConfirm(_) => "Pending",
        HdrRowStatus::Active => "Active",
        HdrRowStatus::EnabledNotActive => "Enabled",
        HdrRowStatus::Off => "Off",
    }
}

fn edid_override_parent_dep(selected: &OutputSummary) -> crate::search_results::ParentDependency {
    crate::search_results::ParentDependency {
        label: "Allow unverified HDR (EDID override)",
        satisfied: false,
        state_label: "Off".into(),
        reason: "Display lacks verified HDR metadata; enable EDID override or edit hdr.toml."
            .into(),
        scroll_key: format!("settings-row-hdr-force-capable-{}", selected.name),
        focus_key: format!("hdr-force-capable-{}", selected.name),
    }
}

fn hdr_toggle_hit(
    state: &SettingsState,
    selected: &OutputSummary,
    query: &SearchQuery,
) -> Option<crate::search_results::SearchResult> {
    use crate::search_results::{HitSpec, SearchResult};
    use crate::state::SettingsPage;

    let hdr_desc = hdr_toggle_description(state, selected);
    if !HDR_TOGGLE_META.matches_with(query, &[hdr_desc]) {
        return None;
    }
    let capable = selected.hdr_capable || state.hdr_output_config(&selected.name).force_hdr_capable;
    let locked = state.is_calibration_mutation_locked(Some(&selected.name));
    let status = output_hdr_status(state, selected, capable);
    let focus_key = if !selected.enabled || locked {
        String::new()
    } else {
        format!("displays-hdr-toggle-{}", selected.name)
    };
    let display_label =
        crate::display_identity::format_display_label(&state.display_draft_outputs, &selected.name);
    let mut item = SearchResult::from_spec(HitSpec {
        id: format!("displays-hdr-{}", selected.name),
        page: SettingsPage::Displays,
        destination: format!("Displays \u{00B7} {display_label}").into(),
        title: HDR_TOGGLE_META.label.to_owned(),
        current_value: hdr_status_label(status).to_owned(),
        scroll_key: "settings-row-displays-hdr".to_owned(),
        focus_key,
    })
    .with_connector(selected.name.clone());
    if !capable {
        item = item.with_unavailable(
            "No CTA-861 HDR metadata detected. Enable 'Allow unverified HDR (EDID override)' if your display supports HDR.",
        );
        if selected.enabled && !locked {
            item = item.with_parent(edid_override_parent_dep(selected));
        }
    } else if !selected.enabled {
        item = item.with_unavailable("Enable this display to toggle High Dynamic Range (HDR).");
    }
    Some(item)
}

fn peak_config_value(status: HdrRowStatus) -> &'static str {
    match status {
        HdrRowStatus::Active => "hdr.toml",
        HdrRowStatus::Unsupported => "Unsupported \u{00B7} hdr.toml",
        HdrRowStatus::StagedOn => "Staged on \u{00B7} hdr.toml",
        HdrRowStatus::PendingConfirm(_) => "Pending \u{00B7} hdr.toml",
        HdrRowStatus::EnabledNotActive => "Enabled \u{00B7} hdr.toml",
        HdrRowStatus::StagedOff { live_active: true } => {
            "Active \u{00B7} Staged off \u{00B7} hdr.toml"
        }
        HdrRowStatus::StagedOff { live_active: false } | HdrRowStatus::Off => {
            "HDR off \u{00B7} hdr.toml"
        }
        HdrRowStatus::Disabled => "Display off \u{00B7} hdr.toml",
    }
}

fn peak_config_matches(selected: &OutputSummary, show_active: bool, query: &SearchQuery) -> bool {
    if show_active {
        OPEN_CONFIG_META.matches(query)
    } else {
        selected.enabled && peak_luminance_query(query)
    }
}

fn peak_config_hit(
    state: &SettingsState,
    selected: &OutputSummary,
    query: &SearchQuery,
) -> Option<crate::search_results::SearchResult> {
    use crate::search_results::{HitSpec, SearchResult};
    use crate::state::SettingsPage;

    let show_active = is_hdr_controls_visible(selected);
    if !peak_config_matches(selected, show_active, query) {
        return None;
    }
    let capable = selected.hdr_capable || state.hdr_output_config(&selected.name).force_hdr_capable;
    let status = output_hdr_status(state, selected, capable);
    let locked = state.is_calibration_mutation_locked(Some(&selected.name));
    let display_label =
        crate::display_identity::format_display_label(&state.display_draft_outputs, &selected.name);
    let mut item = SearchResult::from_spec(HitSpec {
        id: format!("hdr-open-config-{}", selected.name),
        page: SettingsPage::Displays,
        destination: format!("Displays \u{00B7} {display_label}").into(),
        title: "Peak luminance & HDR config".to_owned(),
        current_value: peak_config_value(status).to_owned(),
        scroll_key: format!("settings-row-hdr-open-config-{}", selected.name),
        focus_key: format!("hdr-open-config-{}-btn", selected.name),
    })
    .with_connector(selected.name.clone());
    if !show_active && !locked {
        item = item.with_parent(peak_parent_dep(selected, status));
    }
    Some(item)
}

fn peak_parent_dep(
    selected: &OutputSummary,
    status: HdrRowStatus,
) -> crate::search_results::ParentDependency {
    if matches!(status, HdrRowStatus::Unsupported) {
        return edid_override_parent_dep(selected);
    }
    let reason = match status {
        HdrRowStatus::StagedOn => {
            "Apply display changes and confirm HDR to activate peak luminance output."
        }
        HdrRowStatus::PendingConfirm(_) => {
            "Confirm HDR within the 15-second safety timer to activate peak luminance output."
        }
        HdrRowStatus::EnabledNotActive => {
            "HDR is enabled; waiting for active HDR output before peak luminance applies."
        }
        _ => "Turn on High Dynamic Range (HDR) to activate peak luminance output.",
    };
    crate::search_results::ParentDependency {
        label: "High Dynamic Range (HDR)",
        satisfied: false,
        state_label: hdr_status_label(status).into(),
        reason: reason.into(),
        scroll_key: "settings-row-displays-hdr".to_owned(),
        focus_key: format!("displays-hdr-toggle-{}", selected.name),
    }
}

fn sdr_white_hit(
    state: &SettingsState,
    selected: &OutputSummary,
    cfg: &OutputHdrConfig,
    query: &SearchQuery,
) -> Option<crate::search_results::SearchResult> {
    use crate::search_results::{HitSpec, SearchResult};
    use crate::state::SettingsPage;

    let white_desc = sdr_white_description(cfg);
    if !SDR_WHITE_META.matches_with(query, &[white_desc.as_str()]) {
        return None;
    }
    let locked = state.is_calibration_mutation_locked(Some(&selected.name));
    let focus_key = if locked {
        String::new()
    } else {
        format!("hdr-sdr-white-{}-slider", selected.name)
    };
    let sdr = effective_output_sdr(state, cfg);
    let display_label =
        crate::display_identity::format_display_label(&state.display_draft_outputs, &selected.name);
    Some(
        SearchResult::from_spec(HitSpec {
            id: format!("hdr-sdr-white-{}", selected.name),
            page: SettingsPage::Displays,
            destination: format!("Displays \u{00B7} {display_label}").into(),
            title: SDR_WHITE_META.label.to_owned(),
            current_value: format!("{:.0} nit", sdr.sdr_white_nits),
            scroll_key: format!("settings-row-hdr-sdr-white-{}", selected.name),
            focus_key,
        })
        .with_connector(selected.name.clone()),
    )
}

pub(super) fn no_display_search_hits(
    query: &SearchQuery,
) -> Vec<crate::search_results::SearchResult> {
    use crate::search_results::{HitSpec, SearchResult};
    use crate::state::SettingsPage;

    let guidance = "No display is currently selected or connected. Connect a display to configure High Dynamic Range (HDR).";
    if !HDR_TOGGLE_META.matches_with(query, &[guidance]) {
        return Vec::new();
    }
    vec![
        SearchResult::from_spec(HitSpec {
            id: "displays-hdr-none".to_owned(),
            page: SettingsPage::Displays,
            destination: "Displays".into(),
            title: HDR_TOGGLE_META.label.to_owned(),
            current_value: "No display".to_owned(),
            scroll_key: "settings-page-body-displays".to_owned(),
            focus_key: String::new(),
        })
        .with_unavailable(guidance),
    ]
}

pub(super) fn search_hits(
    state: &SettingsState,
    selected: &OutputSummary,
    query: &SearchQuery,
) -> Vec<crate::search_results::SearchResult> {
    let cfg = state.hdr_output_config(&selected.name);
    let show_active = is_hdr_controls_visible(selected);
    let mut hits = Vec::new();
    hits.extend(hdr_toggle_hit(state, selected, query));
    hits.extend(peak_config_hit(state, selected, query));
    if show_active {
        hits.extend(sdr_white_hit(state, selected, &cfg, query));
    }
    hits
}

fn open_config_row(look: &KylverLook, selected: &OutputSummary) -> El {
    let key = format!("{}-{}", OPEN_CONFIG_META.id, selected.name);
    let btn = action_button(
        look,
        format!("{key}-btn"),
        "Open hdr.toml",
        Some(IconName::FileCode),
        false,
        false,
        |s, _| s.open_hdr_config_in_editor(),
    );
    option_row(
        look,
        RowSpec {
            key: &key,
            ..OPEN_CONFIG_META.row_spec()
        },
        btn,
    )
}

fn force_capable_row(look: &KylverLook, target: OutputRowTarget<'_>) -> El {
    let selected = target.selected;
    let cfg = target.cfg;
    let locked = target.locked;
    let conn = selected.name.clone();
    let key = format!("{}-{}", FORCE_CAPABLE_META.id, selected.name);
    option_row(
        look,
        RowSpec {
            key: &key,
            ..FORCE_CAPABLE_META.row_spec()
        }
        .disabled(locked),
        switch_control(
            look,
            key.clone(),
            FORCE_CAPABLE_META.label,
            cfg.force_hdr_capable,
            locked,
            move |s, on, _| {
                s.update_hdr_output(
                    &conn,
                    OutputHdrPatch {
                        force_hdr_capable: Some(on),
                        ..OutputHdrPatch::default()
                    },
                );
            },
        ),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HdrRowStatus {
    Unsupported,
    Disabled,
    StagedOn,
    StagedOff { live_active: bool },
    PendingConfirm(u8),
    Active,
    EnabledNotActive,
    Off,
}

fn hdr_row_status(
    selected: &OutputSummary,
    live: Option<&OutputSummary>,
    capable: bool,
) -> HdrRowStatus {
    if !capable {
        return HdrRowStatus::Unsupported;
    }
    if !selected.enabled {
        return HdrRowStatus::Disabled;
    }
    if live.is_some_and(|l| l.hdr_enabled != selected.hdr_enabled) {
        return if selected.hdr_enabled {
            HdrRowStatus::StagedOn
        } else {
            HdrRowStatus::StagedOff {
                live_active: selected.hdr_active,
            }
        };
    }
    if let Some(secs) = selected.hdr_revert_remaining_secs {
        return HdrRowStatus::PendingConfirm(secs);
    }
    if selected.hdr_active {
        HdrRowStatus::Active
    } else if selected.hdr_enabled {
        HdrRowStatus::EnabledNotActive
    } else {
        HdrRowStatus::Off
    }
}

pub(super) fn hdr_toggle_description(
    state: &SettingsState,
    selected: &OutputSummary,
) -> &'static str {
    let forced = state.hdr_output_config(&selected.name).force_hdr_capable;
    let status = output_hdr_status(state, selected, selected.hdr_capable || forced);
    match status {
        HdrRowStatus::Unsupported if selected.enabled => {
            "No CTA-861 HDR metadata detected. Enable 'Allow unverified HDR' below to override."
        }
        HdrRowStatus::Unsupported => "No CTA-861 HDR metadata detected on this display.",
        HdrRowStatus::Disabled => "Enable this display to toggle High Dynamic Range (HDR).",
        HdrRowStatus::StagedOn => {
            "Staged to turn ON. Press Apply Display Changes to switch (15-second safety confirmation)."
        }
        HdrRowStatus::StagedOff { live_active: true } => {
            "HDR is currently active; press Apply Display Changes to turn it off."
        }
        HdrRowStatus::StagedOff { live_active: false } => {
            "Staged to turn OFF. Press Apply Display Changes to update this display."
        }
        HdrRowStatus::PendingConfirm(_) => {
            "HDR pending confirmation via the compositor 15-second safety timer."
        }
        HdrRowStatus::Active => {
            "10-bit ST 2084 PQ BT.2020 HDR output is actively running on this display."
        }
        HdrRowStatus::EnabledNotActive => {
            "HDR is enabled, waiting for the compositor to report active HDR output."
        }
        HdrRowStatus::Off => HDR_TOGGLE_META.description,
    }
}

fn hdr_toggle_pills(
    look: &KylverLook,
    selected: &OutputSummary,
    status: HdrRowStatus,
    forced: bool,
) -> El {
    let mut pills = row().gap(6.0).items_center();
    let badge_key = format!("displays-hdr-status-badge-{}", selected.name);
    let status_pill = match status {
        HdrRowStatus::Unsupported => Some(("Unsupported".to_owned(), BadgeTone::Muted)),
        HdrRowStatus::Disabled => None,
        HdrRowStatus::StagedOn => Some(("Staged".to_owned(), BadgeTone::Warning)),
        HdrRowStatus::StagedOff { live_active: true } => {
            Some(("Active \u{00B7} Staged off".to_owned(), BadgeTone::Warning))
        }
        HdrRowStatus::StagedOff { live_active: false } => {
            Some(("Staged off".to_owned(), BadgeTone::Warning))
        }
        HdrRowStatus::PendingConfirm(secs) => {
            Some((format!("Pending ({secs}s)"), BadgeTone::Warning))
        }
        HdrRowStatus::Active => Some(("Active".to_owned(), BadgeTone::Accent)),
        HdrRowStatus::EnabledNotActive => Some(("Enabled".to_owned(), BadgeTone::Muted)),
        HdrRowStatus::Off => None,
    };
    if let Some((label, tone)) = status_pill {
        pills = pills.child(badge_pill(look, label, tone).key(badge_key));
    } else if matches!(status, HdrRowStatus::Off)
        && let Some(peak) = selected.edid_max_luminance_nits
    {
        pills = pills.child(badge_pill(
            look,
            format!("EDID {peak} nit"),
            BadgeTone::Muted,
        ));
    }
    if forced && !matches!(status, HdrRowStatus::Unsupported) {
        pills = pills.child(badge_pill(look, "EDID Override", BadgeTone::Warning));
    }
    pills
}

pub(super) fn hdr_toggle_row(
    state: &SettingsState,
    look: &KylverLook,
    selected: &OutputSummary,
) -> El {
    let forced = state.hdr_output_config(&selected.name).force_hdr_capable;
    let capable = selected.hdr_capable || forced;
    let status = output_hdr_status(state, selected, capable);
    let locked = state.is_calibration_mutation_locked(Some(&selected.name));
    let disabled = !selected.enabled || !capable || locked;
    let desc = if locked {
        "Locked while calibration measurement or verification is active."
    } else {
        hdr_toggle_description(state, selected)
    };
    let pills = hdr_toggle_pills(look, selected, status, forced);
    let conn = selected.name.clone();
    let toggle = switch_control(
        look,
        format!("displays-hdr-toggle-{}", selected.name),
        &format!("High Dynamic Range on {}", selected.name),
        selected.hdr_enabled && capable,
        disabled,
        move |s, on, _| {
            s.update_display_draft(&conn, |out| out.hdr_enabled = on);
        },
    );

    option_row(
        look,
        RowSpec {
            description: desc,
            ..HDR_TOGGLE_META.row_spec()
        }
        .disabled(disabled),
        row().gap(10.0).items_center().child(pills).child(toggle),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::InMemorySettingsHost;
    use crate::pages::displays::hdr_calibration::{
        CalibrationPhase, CalibrationSelection, SweepProgress,
    };
    use crate::state::SettingsPage;
    use std::sync::Arc;

    #[test]
    fn hdr_toggle_hit_clears_focus_when_calibration_locked() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Displays);
        state.select_display("eDP-1");
        state.hdr.calibration_wizard.output = Some("eDP-1".to_owned());
        state.hdr.calibration_wizard.phase = CalibrationPhase::Measuring {
            selection: CalibrationSelection::default(),
            progress: SweepProgress::default(),
        };
        let selected = state
            .display_draft_outputs
            .iter()
            .find(|o| o.name == "eDP-1")
            .cloned()
            .expect("missing eDP-1");
        let hit = hdr_toggle_hit(&state, &selected, &SearchQuery::parse("hdr"))
            .expect("missing hdr toggle hit");
        assert!(hit.focus_key.is_empty());
        assert!(hit.parent.is_none());
    }

    #[test]
    fn peak_config_hit_omits_parent_when_calibration_locked() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Displays);
        state.select_display("DP-1");
        state.hdr.calibration_wizard.output = Some("DP-1".to_owned());
        state.hdr.calibration_wizard.phase = CalibrationPhase::Measuring {
            selection: CalibrationSelection::default(),
            progress: SweepProgress::default(),
        };
        let selected = state
            .display_draft_outputs
            .iter()
            .find(|o| o.name == "DP-1")
            .cloned()
            .expect("missing DP-1");
        let hit = peak_config_hit(&state, &selected, &SearchQuery::parse("peak"))
            .expect("missing peak config hit");
        assert_eq!(hit.focus_key, "hdr-open-config-DP-1-btn");
        assert!(hit.parent.is_none());
    }

    #[test]
    fn sdr_white_hit_clears_focus_when_calibration_locked() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Displays);
        state.select_display("DP-1");
        let selected = state
            .display_draft_outputs
            .iter()
            .find(|o| o.name == "DP-1")
            .cloned()
            .expect("missing DP-1");
        let cfg = state.hdr_output_config(&selected.name);
        let unlocked_hit = sdr_white_hit(&state, &selected, &cfg, &SearchQuery::parse("sdr"))
            .expect("missing unlocked sdr white hit");
        assert_eq!(unlocked_hit.focus_key, "hdr-sdr-white-DP-1-slider");

        state.hdr.calibration_wizard.output = Some("DP-1".to_owned());
        state.hdr.calibration_wizard.phase = CalibrationPhase::Measuring {
            selection: CalibrationSelection::default(),
            progress: SweepProgress::default(),
        };
        let locked_hit = sdr_white_hit(&state, &selected, &cfg, &SearchQuery::parse("sdr"))
            .expect("missing locked sdr white hit");
        assert!(locked_hit.focus_key.is_empty());
    }
}
