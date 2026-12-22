// SPDX-License-Identifier: MIT

use super::*;
use crate::search::SearchMeta;

/// Quick-pick fractional scale presets (`scale_120`, label) shown above the fine-grained scale
/// slider.
pub const SCALE_PRESETS: &[(u32, &str)] = &[
    (120, "100%"),
    (150, "125%"),
    (180, "150%"),
    (210, "175%"),
    (240, "200%"),
];

const SCALE_MIN_120: u32 = 90;
const SCALE_MAX_120: u32 = 360;
const HIGH_REFRESH_BADGE_THRESHOLD_MHZ: u32 = 119_500;
const MAX_INLINE_REFRESH_PILLS: usize = 5;

/// Formats a refresh rate in millihertz cleanly for display pills and selectors
/// (e.g. `240_000` → `"240 Hz"`, `144_000` → `"144 Hz"`, `59_940` → `"59.94 Hz"`,
/// `59_500` → `"59.5 Hz"`, returning `""` when `refresh_mhz == 0`).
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

/// Formats a physical display mode as `"2560 × 1440 @ 144.0 Hz"` (omitting refresh when `0`).
#[must_use]
pub fn format_mode_label(width: u32, height: u32, refresh_mhz: u32) -> String {
    if refresh_mhz == 0 {
        format!("{width} \u{00D7} {height}")
    } else {
        let hz = f64::from(refresh_mhz) / 1000.0;
        format!("{width} \u{00D7} {height} @ {hz:.1} Hz")
    }
}

/// Collects deduplicated display modes sorted descending by pixel area and refresh rate, always
/// preserving `output`'s active mode even if `available_modes` is empty.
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

/// Collects deduplicated non-zero refresh rates (in millihertz) supported by `output` at the
/// requested physical resolution `(width, height)`, sorted descending (highest Hz first).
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

/// Converts a 1/120th fractional scale numerator (e.g. `150` → `1.25×`) to a floating-point
/// scale multiplier.
#[must_use]
pub fn scale_120_to_factor(scale_120: u32) -> f64 {
    f64::from(scale_120.max(1)) / 120.0
}

/// Converts a UI scale multiplier (`0.75..=3.00×`) into a clamped `scale_120` numerator
/// (`90..=360`).
#[must_use]
pub fn factor_to_scale_120(factor: f64) -> u32 {
    if !factor.is_finite() {
        return 120;
    }
    ((factor.clamp(0.75, 3.0) * 120.0).round() as u32).clamp(SCALE_MIN_120, SCALE_MAX_120)
}

const HEADER_META: SearchMeta = SearchMeta::new(
    "displays-selected-header",
    "Selected Display",
    "Connected display output",
    "displays display monitor selected internal external connector description focused",
);
const ENABLE_META: SearchMeta = SearchMeta::new(
    "displays-enable",
    "Enable display",
    "Enable or disable output signal on this display connector.",
    "displays display monitor enable disable power active",
);
const MODE_META: SearchMeta = SearchMeta::new(
    "displays-mode",
    "Resolution & refresh rate",
    "Physical pixel mode and vertical refresh rate advertised by this panel.",
    "displays display monitor resolution refresh rate hz mode high refresh 120hz 144hz 240hz",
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
    "Rotation",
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
const HDR_TOGGLE_META: SearchMeta = SearchMeta::new(
    "displays-hdr",
    "High Dynamic Range (HDR)",
    "Enable binary HDR mode (ST 2084 PQ, BT.2020). Confirmed via a 15-second safety countdown.",
    "displays display monitor hdr high dynamic range pq st2084 bt2020 10-bit 12-bit edid nits override unverified",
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
    let forced = state.hdr_output_config(&selected.name).force_hdr_capable;

    let mut items = vec![
        (HEADER_META, ""),
        (
            ENABLE_META,
            enable_description(constraints.is_sole_independent),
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
        (HDR_TOGGLE_META, hdr_toggle_description(selected, forced)),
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

    ctx.push_if(&mut rows, ctx.matches(HEADER_META), || {
        header(look, selected, outputs)
    });
    ctx.push_if(
        &mut rows,
        ctx.matches_with(ENABLE_META, &[descs.enable]),
        || enable_row(look, selected, constraints.is_sole_independent),
    );
    append_mode_and_geometry_rows(ctx, selected, menu_layer, &mut rows);
    ctx.push_if(
        &mut rows,
        ctx.matches_with(MIRROR_META, &[descs.mirror]),
        || mirror_row(state, selected, constraints, menu_layer),
    );
    ctx.push_if(
        &mut rows,
        ctx.matches_with(TEARING_META, &[descs.tearing]),
        || tearing_row(look, selected),
    );
    ctx.push_if(
        &mut rows,
        ctx.matches_with(HDR_TOGGLE_META, &[descs.hdr]),
        || hdr_toggle_row(state, look, selected),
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
    let forced = state.hdr_output_config(&selected.name).force_hdr_capable;
    DynamicDescriptions {
        enable: enable_description(constraints.is_sole_independent),
        mirror: constraints.description(&mirror_targets, current_mirror),
        tearing: tearing_description(selected, current_mirror.is_some()),
        hdr: hdr_toggle_description(selected, forced),
    }
}

fn append_mode_and_geometry_rows(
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
    let vrr_desc = vrr_description(selected);
    ctx.push_if(rows, ctx.matches_with(VRR_META, &[vrr_desc]), || {
        vrr_row(look, selected)
    });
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

fn subtitle(selected: &OutputSummary) -> String {
    if !selected.description.trim().is_empty() {
        selected.description.clone()
    } else {
        let parts: Vec<&str> = [selected.make.trim(), selected.model.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() {
            "Connected display output".to_owned()
        } else {
            parts.join(" ")
        }
    }
}

fn header(look: &KylverLook, selected: &OutputSummary, outputs: &[OutputSummary]) -> El {
    let subtitle = subtitle(selected);
    let badges = header_badges(look, selected);
    let mut header = col()
        .key(format!("displays-selected-header-{}", selected.name))
        .w_full()
        .px(18.0)
        .py(14.0)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_center()
                .child(look.icon_el(IconName::Monitor, 16.0, look.kit.c.icon_accent))
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(selected.name.clone())
                                .font(row_title_font(look))
                                .color(look.kit.c.text_base)
                                .truncate(),
                        )
                        .child(
                            text(subtitle)
                                .font(row_desc_font(look))
                                .color(look.kit.c.text_muted)
                                .wrap(),
                        ),
                )
                .child(badges),
        );

    if outputs.len() >= 2 {
        let selector_choices: Vec<OwnedSegmentChoice> = outputs
            .iter()
            .map(|out| {
                let name = out.name.clone();
                let active = out.name == selected.name;
                (
                    out.name.clone(),
                    active,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.select_display(&name);
                    }) as PickHandler,
                )
            })
            .collect();
        header = header.child(segmented_toggles_owned(
            look,
            "displays-selector-pills",
            selector_choices,
        ));
    }

    header
}

fn header_badges(look: &KylverLook, selected: &OutputSummary) -> El {
    let (label, tone) = if selected.internal {
        ("Internal", BadgeTone::Accent)
    } else {
        ("External", BadgeTone::Muted)
    };
    let mut badges = row()
        .gap(6.0)
        .items_center()
        .child(badge_pill(look, label, tone));
    if selected.focused {
        badges = badges.child(badge_pill(look, "Focused", BadgeTone::Accent));
    }
    badges = refresh_badge(look, selected, badges);
    let vrr_active = selected.enabled && selected.vrr_capable && selected.vrr_active;
    if vrr_active {
        badges = badges.child(badge_pill(look, "VRR Active", BadgeTone::Accent));
    }
    output_status(look, selected, badges)
}

fn refresh_badge(look: &KylverLook, selected: &OutputSummary, mut badges: El) -> El {
    if selected.enabled && selected.refresh_mhz > 0 {
        let hz_tone = if selected.refresh_mhz >= HIGH_REFRESH_BADGE_THRESHOLD_MHZ {
            BadgeTone::Accent
        } else {
            BadgeTone::Muted
        };
        badges = badges.child(badge_pill(
            look,
            format_refresh_label(selected.refresh_mhz),
            hz_tone,
        ));
    }
    badges
}

fn output_status(look: &KylverLook, selected: &OutputSummary, mut badges: El) -> El {
    if !selected.enabled {
        badges = badges.child(badge_pill(look, "Disabled", BadgeTone::Danger));
    } else if let Some(target) = selected
        .mirror_of
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        badges = badges.child(badge_pill(
            look,
            format!("Mirror of {target}"),
            BadgeTone::Accent,
        ));
    } else if selected.async_flip_capable && selected.tearing != TearingPolicy::Off {
        badges = badges.child(badge_pill(
            look,
            format!("Tearing: {}", selected.tearing.label()),
            BadgeTone::Accent,
        ));
    }
    badges
}

fn enable_description(is_sole_independent: bool) -> &'static str {
    if is_sole_independent {
        "At least one independent display must remain enabled."
    } else {
        ENABLE_META.description
    }
}

fn enable_row(look: &KylverLook, selected: &OutputSummary, is_sole_independent: bool) -> El {
    let conn = selected.name.clone();
    let desc = enable_description(is_sole_independent);
    switch_row(
        look,
        RowSpec {
            description: desc,
            ..ENABLE_META.row_spec()
        }
        .disabled(is_sole_independent),
        selected.enabled,
        move |s, on, _| set_enabled(s, &conn, on),
    )
}

fn last_independent(s: &SettingsState, conn: &str) -> bool {
    let indep = s
        .display_draft_outputs
        .iter()
        .filter(|o| is_independent_output(o))
        .count();
    let sel_indep = s
        .display_draft_outputs
        .iter()
        .find(|o| o.name == conn)
        .is_some_and(is_independent_output);
    sel_indep && indep <= 1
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
        if last_independent(s, conn) {
            return;
        }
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
    let modes = collect_sorted_modes(selected);
    let current_label = format_mode_label(selected.width, selected.height, selected.refresh_mhz);
    let conn = selected.name.clone();
    let options: Vec<ChoiceOption> = modes
        .into_iter()
        .map(|mode| {
            let is_cur = mode.width == selected.width
                && mode.height == selected.height
                && mode.refresh_mhz == selected.refresh_mhz;
            let target_conn = conn.clone();
            let w = mode.width;
            let h = mode.height;
            let r = mode.refresh_mhz;
            ChoiceOption::new(format_mode_label(w, h, r), is_cur, move |s, _| {
                s.update_display_draft(&target_conn, |out| {
                    out.width = w;
                    out.height = h;
                    out.refresh_mhz = r;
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
            title: Cow::Borrowed("Resolution & refresh rate"),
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

    let options = mirror_options(selected, current_mirror, &mirror_targets);
    let desc = constraints.description(&mirror_targets, current_mirror);
    let picker = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Owned(format!("displays-mirror-{}", selected.name)),
            title: Cow::Borrowed("Mirror display"),
            current: current_mirror.unwrap_or("Off").to_owned(),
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
        options.push(ChoiceOption::new(
            target.clone(),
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

fn hdr_toggle_description(selected: &OutputSummary, forced: bool) -> &'static str {
    let capable = selected.hdr_capable || forced;
    if !capable {
        "No CTA-861 HDR metadata detected. Enable 'Allow unverified HDR' below to override."
    } else if !selected.enabled {
        "Enable this display to toggle High Dynamic Range (HDR)."
    } else if selected.hdr_active {
        "10-bit ST 2084 PQ BT.2020 HDR output is actively running on this display."
    } else if selected.hdr_enabled {
        "HDR staged or pending confirmation via the compositor 15-second safety timer."
    } else {
        HDR_TOGGLE_META.description
    }
}

fn hdr_toggle_pills(
    look: &KylverLook,
    selected: &OutputSummary,
    capable: bool,
    forced: bool,
) -> El {
    let mut pills = row().gap(6.0).items_center();
    if !capable {
        return pills.child(badge_pill(look, "Unsupported", BadgeTone::Muted));
    }
    pills = pills.child(badge_pill(look, "BT.2020", BadgeTone::Muted));
    let bpc = selected.output_bpc.max(10);
    pills = pills.child(badge_pill(look, format!("{bpc}-bit"), BadgeTone::Muted));
    if let Some(peak) = selected.edid_max_luminance_nits {
        pills.child(badge_pill(
            look,
            format!("EDID {peak} nit"),
            BadgeTone::Accent,
        ))
    } else if forced {
        pills.child(badge_pill(look, "EDID Override", BadgeTone::Warning))
    } else {
        pills
    }
}

fn hdr_toggle_row(state: &SettingsState, look: &KylverLook, selected: &OutputSummary) -> El {
    let forced = state.hdr_output_config(&selected.name).force_hdr_capable;
    let capable = selected.hdr_capable || forced;
    let locked = state.is_calibration_mutation_locked(Some(&selected.name));
    let disabled = !selected.enabled || !capable || locked;
    let desc = if locked {
        "Locked while calibration measurement or verification is active."
    } else {
        hdr_toggle_description(selected, forced)
    };
    let pills = hdr_toggle_pills(look, selected, capable, forced);
    let conn = selected.name.clone();
    let toggle = crate::controls::switch_control(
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
