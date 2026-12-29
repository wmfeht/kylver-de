// SPDX-License-Identifier: MIT

use super::*;
use crate::search::SearchMeta;

pub const SCALE_PRESETS: &[(u32, &str)] = &[
    (120, "100%"),
    (150, "125%"),
    (180, "150%"),
    (210, "175%"),
    (240, "200%"),
];

const SCALE_MIN_120: u32 = 90;
const SCALE_MAX_120: u32 = 360;
const MAX_INLINE_REFRESH_PILLS: usize = 5;

#[must_use]
pub fn format_refresh_label(refresh_mhz: u32) -> String {
    if refresh_mhz == 0 {
        return String::new();
    }
    let centi_hz = (u64::from(refresh_mhz) + 5) / 10;
    let whole = centi_hz / 100;
    let frac = centi_hz % 100;
    if frac == 0 {
        format!("{whole} Hz")
    } else if frac % 10 == 0 {
        format!("{whole}.{} Hz", frac / 10)
    } else {
        format!("{whole}.{frac:02} Hz")
    }
}

#[must_use]
pub fn format_mode_label(width: u32, height: u32, refresh_mhz: u32) -> String {
    if refresh_mhz == 0 {
        format!("{width} \u{00D7} {height}")
    } else {
        let hz = f64::from(refresh_mhz) / 1000.0;
        format!("{width} \u{00D7} {height} @ {hz:.1} Hz")
    }
}

#[must_use]
pub fn collect_sorted_modes(output: &OutputSummary) -> Vec<OutputModeSummary> {
    let mut seen = BTreeSet::new();
    let mut modes = Vec::with_capacity(output.available_modes.len() + 1);

    for mode in &output.available_modes {
        if valid_resolution(mode.width, mode.height)
            && seen.insert((mode.width, mode.height, mode.refresh_mhz))
        {
            modes.push(mode.clone());
        }
    }

    if valid_resolution(output.width, output.height)
        && seen.insert((output.width, output.height, output.refresh_mhz))
    {
        modes.push(OutputModeSummary {
            width: output.width,
            height: output.height,
            refresh_mhz: output.refresh_mhz,
        });
    }

    modes.sort_by(|a, b| {
        let area_a = u64::from(a.width) * u64::from(a.height);
        let area_b = u64::from(b.width) * u64::from(b.height);
        area_b
            .cmp(&area_a)
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| b.refresh_mhz.cmp(&a.refresh_mhz))
    });

    modes
}

fn valid_resolution(width: u32, height: u32) -> bool {
    width > 0 && height > 0
}

#[must_use]
pub fn format_resolution_label(width: u32, height: u32) -> String {
    format!("{width} \u{00D7} {height}")
}

#[must_use]
pub fn collect_unique_resolutions(output: &OutputSummary) -> Vec<(u32, u32)> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for mode in collect_sorted_modes(output) {
        if seen.insert((mode.width, mode.height)) {
            out.push((mode.width, mode.height));
        }
    }
    out
}

#[must_use]
pub fn pick_refresh_rate_for_resolution(
    output: &OutputSummary,
    width: u32,
    height: u32,
    preferred_mhz: u32,
) -> u32 {
    let rates = collect_refresh_rates_for_resolution(output, width, height);
    if preferred_mhz > 0 && rates.contains(&preferred_mhz) {
        return preferred_mhz;
    }
    rates.first().copied().unwrap_or(0)
}

#[must_use]
pub fn collect_refresh_rates_for_resolution(
    output: &OutputSummary,
    width: u32,
    height: u32,
) -> Vec<u32> {
    collect_sorted_modes(output)
        .into_iter()
        .filter(|m| m.width == width && m.height == height && m.refresh_mhz > 0)
        .map(|m| m.refresh_mhz)
        .collect()
}

#[must_use]
pub fn scale_120_to_factor(scale_120: u32) -> f64 {
    f64::from(scale_120.max(1)) / 120.0
}

#[must_use]
pub fn factor_to_scale_120(factor: f64) -> u32 {
    if !factor.is_finite() {
        return 120;
    }
    ((factor.clamp(0.75, 3.0) * 120.0).round() as u32).clamp(SCALE_MIN_120, SCALE_MAX_120)
}

const ENABLE_META: SearchMeta = SearchMeta::new(
    "displays-enable",
    "Enable display",
    "Enable or disable output signal on this display connector.",
    "displays display monitor enable disable power active",
);
const MODE_META: SearchMeta = SearchMeta::new(
    "displays-mode",
    "Resolution",
    "Physical pixel resolution advertised by this panel.",
    "displays display monitor resolution pixels mode size",
);
const REFRESH_META: SearchMeta = SearchMeta::new(
    "displays-refresh-rate",
    "Refresh rate",
    "Native refresh rates available (highest refresh rate preferred by default).",
    "displays display monitor refresh rate hz high refresh 120hz 144hz 240hz",
);
const VRR_META: SearchMeta = SearchMeta::new(
    "displays-vrr",
    "Adaptive Sync (VRR)",
    "Synchronize panel refresh rate dynamically with frame delivery to eliminate judder without tearing.",
    "displays display monitor vrr variable refresh rate adaptive sync freesync gsync",
);
const SCALE_PRESETS_META: SearchMeta = SearchMeta::new(
    "displays-scale-presets",
    "Display scale",
    "Quick fractional UI scaling presets (100%–200%).",
    "displays display monitor scale scaling hidpi dpi fractional percent",
);
const SCALE_FINE_META: SearchMeta = SearchMeta::new(
    "displays-scale-fine",
    "Fine scale",
    "Fine-grained fractional scale factor (0.75\u{00D7}–3.00\u{00D7}, step 0.05\u{00D7}, 1.00\u{00D7} native).",
    "displays display monitor scale scaling hidpi dpi fractional factor native",
);
const ROTATION_META: SearchMeta = SearchMeta::new(
    "displays-rotation",
    "Orientation",
    "Rotate output orientation in 90\u{00B0} clockwise increments.",
    "displays display monitor rotation transform orientation portrait landscape degrees",
);
const MIRROR_META: SearchMeta = SearchMeta::new(
    "displays-mirror",
    "Mirror display",
    "Duplicate another active display onto this connector.",
    "displays display monitor mirror duplicate clone output",
);
const TEARING_META: SearchMeta = SearchMeta::new(
    "displays-tearing",
    "Screen tearing",
    "Allow immediate fullscreen Direct Scanout page flips to reduce latency (Off: VSync, Fullscreen: apps requesting tearing, Always: force fullscreen tearing).",
    "displays display monitor tearing screen tearing async page flip vsync low latency gaming fullscreen always",
);

fn row_metas(state: &SettingsState, selected: &OutputSummary) -> Vec<(SearchMeta, &'static str)> {
    let outputs = &state.display_draft_outputs;
    let constraints = MirrorConstraints::new(outputs, selected);
    let is_mirrored = selected
        .mirror_of
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let mirror_targets: Vec<String> = outputs
        .iter()
        .filter(|o| o.name != selected.name && is_independent_output(o))
        .map(|o| o.name.clone())
        .collect();
    let current_mirror = selected
        .mirror_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut items = vec![
        (
            ENABLE_META,
            enable_description(will_disable_last_enabled_output(outputs, selected)),
        ),
        (MODE_META, MODE_META.description),
        (VRR_META, vrr_description(selected)),
        (SCALE_PRESETS_META, SCALE_PRESETS_META.description),
        (SCALE_FINE_META, SCALE_FINE_META.description),
        (ROTATION_META, ROTATION_META.description),
        (
            MIRROR_META,
            constraints.description(&mirror_targets, current_mirror),
        ),
        (TEARING_META, tearing_description(selected, is_mirrored)),
        (
            super::hdr::HDR_TOGGLE_META,
            super::hdr::hdr_toggle_description(state, selected),
        ),
    ];
    if !collect_refresh_rates_for_resolution(selected, selected.width, selected.height).is_empty() {
        items.push((REFRESH_META, REFRESH_META.description));
    }
    items
}

pub(super) fn matches_query(
    state: &SettingsState,
    selected: &OutputSummary,
    query: &SearchQuery,
) -> bool {
    row_metas(state, selected)
        .into_iter()
        .any(|(meta, desc)| meta.matches_with(query, &[desc]))
        || super::lighting::selected_brightness_matches_any(state, selected, query)
}

pub(super) fn selected_display_section(
    ctx: &SectionContext<'_>,
    selected: &OutputSummary,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let state = ctx.state;
    let look = &state.look;
    let mut rows = Vec::new();
    let outputs = &state.display_draft_outputs;
    let constraints = MirrorConstraints::new(outputs, selected);
    let descs = dynamic_descriptions(state, selected, &constraints);
    let all_disabled = !outputs.iter().any(|o| o.enabled);
    let will_blank_all = will_disable_last_enabled_output(outputs, selected);

    ctx.push_if(
        &mut rows,
        ctx.matches_with(ENABLE_META, &[descs.enable]),
        || enable_row(look, selected, will_blank_all),
    );
    ctx.push_if(
        &mut rows,
        ctx.matches_with(ENABLE_META, &[descs.enable]) && (all_disabled || will_blank_all),
        || last_display_warning_row(look, &selected.name, all_disabled),
    );
    append_primary_rows(ctx, selected, menu_layer, &mut rows);
    ctx.push_if(
        &mut rows,
        ctx.matches_with(MIRROR_META, &[descs.mirror]),
        || mirror_row(state, selected, constraints, menu_layer),
    );
    rows.extend(super::lighting::selected_brightness_rows(ctx, selected));
    ctx.push_if(
        &mut rows,
        ctx.matches_with(super::hdr::HDR_TOGGLE_META, &[descs.hdr])
            || super::hdr::peak_luminance_query(ctx.query),
        || super::hdr::hdr_toggle_row(state, look, selected),
    );
    let vrr_desc = vrr_description(selected);
    ctx.push_if(&mut rows, ctx.matches_with(VRR_META, &[vrr_desc]), || {
        vrr_row(look, selected)
    });
    ctx.push_if(
        &mut rows,
        ctx.matches_with(TEARING_META, &[descs.tearing]),
        || tearing_row(look, selected),
    );
    let has_rows = !rows.is_empty();
    ctx.push_if(&mut rows, has_rows, || {
        draft_actions_footer(look, state.display_draft_has_changes())
    });

    group_card(look, rows)
}

struct DynamicDescriptions {
    enable: &'static str,
    mirror: &'static str,
    tearing: &'static str,
    hdr: &'static str,
}

fn dynamic_descriptions(
    state: &SettingsState,
    selected: &OutputSummary,
    constraints: &MirrorConstraints,
) -> DynamicDescriptions {
    let outputs = &state.display_draft_outputs;
    let current_mirror = selected
        .mirror_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mirror_targets: Vec<String> = outputs
        .iter()
        .filter(|o| o.name != selected.name && is_independent_output(o))
        .map(|o| o.name.clone())
        .collect();
    DynamicDescriptions {
        enable: enable_description(will_disable_last_enabled_output(outputs, selected)),
        mirror: constraints.description(&mirror_targets, current_mirror),
        tearing: tearing_description(selected, current_mirror.is_some()),
        hdr: super::hdr::hdr_toggle_description(state, selected),
    }
}

fn append_primary_rows(
    ctx: &SectionContext<'_>,
    selected: &OutputSummary,
    menu_layer: &mut Vec<El>,
    rows: &mut Vec<Option<El>>,
) {
    let look = &ctx.state.look;
    let mode_hit = ctx.matches(MODE_META);
    let show_refresh = mode_hit || ctx.matches(REFRESH_META);
    ctx.push_if(rows, mode_hit, || mode_row(ctx.state, selected, menu_layer));
    if show_refresh {
        rows.extend(refresh_row(ctx.state, selected, menu_layer).map(Some));
    }
    ctx.push_if(rows, ctx.matches(SCALE_PRESETS_META), || {
        scale_presets(look, selected)
    });
    ctx.push_if(rows, ctx.matches(SCALE_FINE_META), || {
        fine_scale(ctx.state, selected)
    });
    ctx.push_if(rows, ctx.matches(ROTATION_META), || {
        rotation_row(look, selected)
    });
}

fn will_disable_last_enabled_output(outputs: &[OutputSummary], selected: &OutputSummary) -> bool {
    selected.enabled && !outputs.iter().any(|o| o.name != selected.name && o.enabled)
}

fn enable_description(will_blank_all: bool) -> &'static str {
    if will_blank_all {
        "Disabling the last active display will blank the active display session."
    } else {
        ENABLE_META.description
    }
}

fn enable_row(look: &KylverLook, selected: &OutputSummary, will_blank_all: bool) -> El {
    let conn = selected.name.clone();
    let desc = enable_description(will_blank_all);
    switch_row(
        look,
        RowSpec {
            description: desc,
            ..ENABLE_META.row_spec()
        },
        selected.enabled,
        move |s, on, _| set_enabled(s, &conn, on),
    )
}

fn last_display_warning_row(look: &KylverLook, output_name: &str, all_disabled: bool) -> El {
    let danger = &look.kit.c.danger;
    let ink = crate::controls::readable_danger_ink_for_fills(
        look,
        look.kit.c.surface_raised,
        &[danger.bg],
        danger.fg,
    );
    let message = if all_disabled {
        "No active displays remain enabled. Applying this change will blank or disable the active display session."
    } else {
        "This is the last active display. Disabling it will blank or disable the active display session."
    };
    row()
        .key(format!("displays-last-active-warning-{output_name}"))
        .role("alert")
        .w_full()
        .px(18.0)
        .py(11.0)
        .gap(10.0)
        .items_center()
        .fill(danger.bg)
        .border(1.0, danger.border)
        .child(look.icon_el(IconName::Warning, 16.0, danger.icon))
        .child(
            text(message)
                .font(row_desc_font(look))
                .color(ink)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
}

fn detach_mirrors(outputs: &mut [OutputSummary], conn: &str) {
    for other in outputs {
        if other.mirror_of.as_deref() == Some(conn) {
            other.mirror_of = None;
        }
    }
}

fn set_enabled(s: &mut SettingsState, conn: &str, on: bool) {
    if !on {
        detach_mirrors(&mut s.display_draft_outputs, conn);
    }
    s.update_display_draft(conn, |out| {
        out.enabled = on;
        if !on {
            out.mirror_of = None;
        }
    });
}

fn mode_row(state: &SettingsState, selected: &OutputSummary, menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let resolutions = collect_unique_resolutions(selected);
    let current_label = format_resolution_label(selected.width, selected.height);
    let conn = selected.name.clone();
    let options: Vec<ChoiceOption> = resolutions
        .into_iter()
        .map(|(w, h)| {
            let is_cur = w == selected.width && h == selected.height;
            let target_conn = conn.clone();
            ChoiceOption::new(format_resolution_label(w, h), is_cur, move |s, _| {
                s.update_display_draft(&target_conn, |out| {
                    let next_hz = pick_refresh_rate_for_resolution(out, w, h, out.refresh_mhz);
                    out.width = w;
                    out.height = h;
                    out.refresh_mhz = next_hz;
                });
            })
        })
        .collect();

    let disabled = !selected.enabled || options.is_empty();
    let picker = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Owned(format!("displays-mode-{}", selected.name)),
            title: Cow::Borrowed("Resolution"),
            current: current_label,
            disabled,
            options,
        },
        menu_layer,
    );
    option_row(
        look,
        MODE_META.row_spec().disabled(!selected.enabled),
        picker,
    )
}

fn refresh_row(
    state: &SettingsState,
    selected: &OutputSummary,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let look = &state.look;
    let refresh_rates =
        collect_refresh_rates_for_resolution(selected, selected.width, selected.height);
    if refresh_rates.is_empty() {
        return None;
    }
    let disabled_refresh = !selected.enabled;
    let refresh_control = if refresh_rates.len() == 1 {
        badge_pill(
            look,
            format_refresh_label(refresh_rates[0]),
            BadgeTone::Muted,
        )
    } else if refresh_rates.len() <= MAX_INLINE_REFRESH_PILLS {
        refresh_pills(look, selected, &refresh_rates)
    } else {
        refresh_menu(state, selected, &refresh_rates, menu_layer)
    };
    let desc = format!(
        "Native refresh rates available at {} \u{00D7} {} (highest refresh rate preferred by default).",
        selected.width, selected.height
    );
    Some(option_row(
        look,
        RowSpec {
            description: &desc,
            ..REFRESH_META.row_spec()
        }
        .indented()
        .disabled(disabled_refresh),
        refresh_control,
    ))
}

fn refresh_pills(look: &KylverLook, selected: &OutputSummary, refresh_rates: &[u32]) -> El {
    if !selected.enabled {
        let labels: Vec<String> = refresh_rates
            .iter()
            .map(|&r| format_refresh_label(r))
            .collect();
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let active_idx = refresh_rates
            .iter()
            .position(|&r| r == selected.refresh_mhz);
        disabled_segmented_preview(look, &label_refs, active_idx)
    } else {
        let choices: Vec<OwnedSegmentChoice> = refresh_rates
            .iter()
            .map(|&r| {
                let target_conn = selected.name.clone();
                (
                    format_refresh_label(r),
                    selected.refresh_mhz == r,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.update_display_draft(&target_conn, |out| {
                            out.refresh_mhz = r;
                        });
                    }) as PickHandler,
                )
            })
            .collect();
        segmented_toggles_owned(
            look,
            &format!("displays-refresh-rate-{}", selected.name),
            choices,
        )
    }
}

fn refresh_menu(
    state: &SettingsState,
    selected: &OutputSummary,
    refresh_rates: &[u32],
    menu_layer: &mut Vec<El>,
) -> El {
    let look = &state.look;
    let current_hz = format_refresh_label(selected.refresh_mhz);
    let rate_options: Vec<ChoiceOption> = refresh_rates
        .iter()
        .map(|&r| {
            let target_conn = selected.name.clone();
            ChoiceOption::new(
                format_refresh_label(r),
                selected.refresh_mhz == r,
                move |s, _| {
                    s.update_display_draft(&target_conn, |out| {
                        out.refresh_mhz = r;
                    });
                },
            )
        })
        .collect();
    choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Owned(format!("displays-refresh-rate-{}", selected.name)),
            title: Cow::Borrowed("Refresh rate"),
            current: current_hz,
            disabled: !selected.enabled,
            options: rate_options,
        },
        menu_layer,
    )
}

fn vrr_description(selected: &OutputSummary) -> &'static str {
    if !selected.vrr_capable {
        "This display or graphics driver does not report Variable Refresh Rate (VRR) capability."
    } else if !selected.enabled {
        "Enable this display to configure Adaptive Sync (VRR)."
    } else if selected.vrr_active {
        "Synchronize panel refresh rate dynamically with frame delivery (VRR currently active)."
    } else {
        VRR_META.description
    }
}

fn vrr_row(look: &KylverLook, selected: &OutputSummary) -> El {
    let vrr_modes = [VrrMode::Off, VrrMode::FullscreenOnly, VrrMode::On];
    let vrr_labels = [
        VrrMode::Off.label(),
        VrrMode::FullscreenOnly.label(),
        VrrMode::On.label(),
    ];
    let disabled = !selected.enabled || !selected.vrr_capable;
    let desc = vrr_description(selected);
    let control = if !selected.vrr_capable {
        badge_pill(look, "Unsupported", BadgeTone::Muted)
    } else if disabled {
        let active_idx = vrr_modes.iter().position(|&m| m == selected.vrr);
        disabled_segmented_preview(look, &vrr_labels, active_idx)
    } else {
        let conn = selected.name.clone();
        let choices: Vec<OwnedSegmentChoice> = vrr_modes
            .iter()
            .zip(vrr_labels)
            .map(|(&mode, label)| {
                let target_conn = conn.clone();
                (
                    label.to_owned(),
                    selected.vrr == mode,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.update_display_draft(&target_conn, |out| out.vrr = mode);
                    }) as PickHandler,
                )
            })
            .collect();
        segmented_toggles_owned(look, &format!("displays-vrr-{}", selected.name), choices)
    };

    option_row(
        look,
        RowSpec {
            description: desc,
            ..VRR_META.row_spec()
        }
        .disabled(disabled),
        control,
    )
}

fn scale_presets(look: &KylverLook, selected: &OutputSummary) -> El {
    let disabled = !selected.enabled;
    let conn_presets = selected.name.clone();
    let preset_control = if disabled {
        let labels: Vec<&str> = SCALE_PRESETS.iter().map(|&(_, label)| label).collect();
        let active_idx = SCALE_PRESETS
            .iter()
            .position(|&(s120, _)| s120 == selected.scale_120);
        disabled_segmented_preview(look, &labels, active_idx)
    } else {
        let choices: Vec<OwnedSegmentChoice> = SCALE_PRESETS
            .iter()
            .map(|&(s120, label)| {
                let target_conn = conn_presets.clone();
                (
                    label.to_owned(),
                    selected.scale_120 == s120,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.update_display_draft(&target_conn, |out| out.scale_120 = s120);
                    }) as PickHandler,
                )
            })
            .collect();
        segmented_toggles_owned(
            look,
            &format!("displays-scale-presets-{}", selected.name),
            choices,
        )
    };

    option_row(
        look,
        SCALE_PRESETS_META.row_spec().disabled(disabled),
        preset_control,
    )
}

fn fine_scale(state: &SettingsState, selected: &OutputSummary) -> El {
    let look = &state.look;
    let disabled = !selected.enabled;
    let scale_range = Range::new(0.75, 3.0, 0.05).page(0.25);
    let current_factor = scale_120_to_factor(selected.scale_120);
    let conn_slider = selected.name.clone();
    let fine_slider = if disabled {
        disabled_slider_preview(look, current_factor, scale_range, "\u{00D7}")
    } else {
        keyed_slider_control(
            state,
            look,
            format!("displays-scale-fine-{}", selected.name),
            format!("{} fine scale", selected.name),
            current_factor,
            scale_range,
            "\u{00D7}",
            move |s, factor, _| {
                let s120 = factor_to_scale_120(factor);
                s.update_display_draft(&conn_slider, |out| out.scale_120 = s120);
            },
        )
    };

    option_row(
        look,
        SCALE_FINE_META.row_spec().indented().disabled(disabled),
        fine_slider,
    )
}

fn rotation_row(look: &KylverLook, selected: &OutputSummary) -> El {
    let disabled = !selected.enabled;
    let current_t = selected.transform % 4;
    let conn = selected.name.clone();
    let rot_labels = ["0\u{00B0}", "90\u{00B0}", "180\u{00B0}", "270\u{00B0}"];
    let control = if disabled {
        disabled_segmented_preview(look, &rot_labels, Some(usize::from(current_t)))
    } else {
        let choices: Vec<OwnedSegmentChoice> = rot_labels
            .iter()
            .enumerate()
            .map(|(idx, &label)| {
                let t_val = idx as u8;
                let target_conn = conn.clone();
                (
                    label.to_owned(),
                    current_t == t_val,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.update_display_draft(&target_conn, |out| out.transform = t_val);
                    }) as PickHandler,
                )
            })
            .collect();
        segmented_toggles_owned(
            look,
            &format!("displays-rotation-{}", selected.name),
            choices,
        )
    };

    option_row(look, ROTATION_META.row_spec().disabled(disabled), control)
}

struct MirrorConstraints {
    is_sole_independent: bool,
    has_mirror_dependents: bool,
}

fn mirror_row(
    state: &SettingsState,
    selected: &OutputSummary,
    constraints: MirrorConstraints,
    menu_layer: &mut Vec<El>,
) -> El {
    let look = &state.look;
    let outputs = &state.display_draft_outputs;
    let MirrorConstraints {
        is_sole_independent,
        has_mirror_dependents,
    } = constraints;
    let current_mirror = selected
        .mirror_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mirror_targets: Vec<String> = outputs
        .iter()
        .filter(|o| o.name != selected.name && is_independent_output(o))
        .map(|o| o.name.clone())
        .collect();

    let can_mirror = selected.enabled
        && !is_sole_independent
        && !has_mirror_dependents
        && (!mirror_targets.is_empty() || current_mirror.is_some());

    let options = mirror_options(outputs, selected, current_mirror, &mirror_targets);
    let current_label = current_mirror.map_or_else(
        || "Off".to_owned(),
        |target| crate::display_identity::format_display_label(outputs, target),
    );
    let desc = constraints.description(&mirror_targets, current_mirror);
    let picker = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Owned(format!("displays-mirror-{}", selected.name)),
            title: Cow::Borrowed("Mirror display"),
            current: current_label,
            disabled: !can_mirror,
            options,
        },
        menu_layer,
    );
    option_row(
        look,
        RowSpec {
            description: desc,
            ..MIRROR_META.row_spec()
        }
        .disabled(!can_mirror),
        picker,
    )
}

fn mirror_options(
    outputs: &[OutputSummary],
    selected: &OutputSummary,
    current_mirror: Option<&str>,
    mirror_targets: &[String],
) -> Vec<ChoiceOption> {
    let conn_off = selected.name.clone();
    let mut options = vec![ChoiceOption::new(
        "Off",
        current_mirror.is_none(),
        move |s, _| {
            s.update_display_draft(&conn_off, |out| out.mirror_of = None);
        },
    )];
    for target in mirror_targets {
        let conn_set = selected.name.clone();
        let target_name = target.clone();
        let label = crate::display_identity::format_display_label(outputs, target);
        options.push(ChoiceOption::new(
            label,
            current_mirror == Some(target.as_str()),
            move |s, _| {
                s.update_display_draft(&conn_set, |out| {
                    out.mirror_of = Some(target_name.clone());
                });
            },
        ));
    }

    options
}

impl MirrorConstraints {
    fn new(outputs: &[OutputSummary], selected: &OutputSummary) -> Self {
        let independent_count = outputs.iter().filter(|o| is_independent_output(o)).count();
        let is_sole_independent = is_independent_output(selected) && independent_count <= 1;
        let has_mirror_dependents = outputs.iter().any(|o| {
            o.name != selected.name && o.mirror_of.as_deref() == Some(selected.name.as_str())
        });

        Self {
            is_sole_independent,
            has_mirror_dependents,
        }
    }

    fn description(&self, mirror_targets: &[String], current_mirror: Option<&str>) -> &'static str {
        if self.is_sole_independent {
            "Cannot mirror the only active independent display."
        } else if self.has_mirror_dependents {
            "Another display is currently mirroring this output."
        } else if mirror_targets.is_empty() && current_mirror.is_none() {
            "Connect a second enabled display to mirror its desktop surface."
        } else {
            "Duplicate another active display onto this connector."
        }
    }
}

fn tearing_row(look: &KylverLook, selected: &OutputSummary) -> El {
    let is_mirrored = selected
        .mirror_of
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let supported = selected.async_flip_capable;
    let disabled = !selected.enabled || is_mirrored || !supported;
    let desc = tearing_description(selected, is_mirrored);
    let control = if !supported {
        badge_pill(look, "Unsupported", BadgeTone::Muted)
    } else if disabled {
        let labels: Vec<&str> = TearingPolicy::ALL.iter().map(|p| p.label()).collect();
        let active_idx = TearingPolicy::ALL
            .iter()
            .position(|&p| p == selected.tearing);
        disabled_segmented_preview(look, &labels, active_idx)
    } else {
        let conn = selected.name.clone();
        let choices: Vec<OwnedSegmentChoice> = TearingPolicy::ALL
            .iter()
            .map(|&policy| {
                let target_conn = conn.clone();
                (
                    policy.label().to_owned(),
                    selected.tearing == policy,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.update_display_draft(&target_conn, |out| out.tearing = policy);
                    }) as PickHandler,
                )
            })
            .collect();
        segmented_toggles_owned(
            look,
            &format!("displays-tearing-{}", selected.name),
            choices,
        )
    };

    option_row(
        look,
        RowSpec {
            description: desc,
            ..TEARING_META.row_spec()
        }
        .disabled(disabled),
        control,
    )
}

fn tearing_description(selected: &OutputSummary, is_mirrored: bool) -> &'static str {
    if !selected.async_flip_capable {
        "Unavailable on this driver or display backend (requires DRM async page-flip capability)."
    } else if !selected.enabled {
        "Enable this display to configure asynchronous page flips."
    } else if is_mirrored {
        "Asynchronous page flips are unavailable while mirroring another display."
    } else {
        "Allow immediate fullscreen Direct Scanout page flips to reduce latency (Off: VSync, Fullscreen: apps requesting tearing, Always: force fullscreen tearing)."
    }
}
