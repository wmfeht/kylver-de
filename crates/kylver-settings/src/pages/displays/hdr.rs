// SPDX-License-Identifier: MIT

//! HDR calibration controls and section re-exports on the Displays & Color page.

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::OutputSummary;
use kylver_tokens::hdr::{
    ClearableF32, DEFAULT_DISPLAY_MAX_FALL_NITS, DEFAULT_DISPLAY_MIN_NITS,
    DEFAULT_DISPLAY_PEAK_NITS, HdrContentConfig, HdrMetadataMode, MAX_DESKTOP_SDR_WHITE_NITS,
    MIN_DESKTOP_SDR_WHITE_NITS, OutputBpc, OutputHdrConfig, OutputHdrPatch, SdrToHdrConfig,
};
use rune::{El, Tx, row};

use super::SectionContext;
use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, DISABLED_OPACITY, OwnedSegmentChoice, PickHandler, Range,
    RowSpec, action_button, badge_pill, choice_menu, group_card, keyed_slider_control, option_row,
    segmented_toggles_owned, switch_control,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

pub(super) use super::hdr_capture::{capture_matches_query, capture_section};
pub(super) use super::hdr_mapping::{
    hdr_content_matches_query, hdr_content_section, sdr_mapping_matches_query, sdr_mapping_section,
};

const PEAK_META: SearchMeta = SearchMeta::new(
    "hdr-peak",
    "Peak luminance (MaxCLL)",
    "Maximum display peak luminance in cd/m\u{00B2} (200–10000 nits).",
    "hdr calibration peak luminance maxcll edid reset edid",
);
const MAXFALL_META: SearchMeta = SearchMeta::new(
    "hdr-maxfall",
    "Sustained luminance (MaxFALL)",
    "Maximum full-frame average luminance in cd/m\u{00B2} (100–4000 nits).",
    "hdr calibration sustained luminance maxfall edid reset edid",
);
const MIN_LUM_META: SearchMeta = SearchMeta::new(
    "hdr-min",
    "Black floor (Min luminance)",
    "Minimum panel luminance in cd/m\u{00B2} (0.0000–1.0000 nits).",
    "hdr calibration min black floor luminance edid reset edid",
);
const DIMMER_META: SearchMeta = SearchMeta::new(
    "hdr-dimmer",
    "Output dimmer",
    "Software master HDR dimmer (25–100%, capped at 100% to avoid post-tonemap HDR clipping).",
    "hdr calibration dimmer brightness scale effective scaled sdr white",
);
const PEAK_CAP_META: SearchMeta = SearchMeta::new(
    "hdr-peak-cap",
    "Peak cap",
    "Optional night comfort ceiling clamping output peak luminance (150 nits to panel peak).",
    "hdr calibration peak cap ceiling enable hdr peak cap",
);
const DESKTOP_WHITE_META: SearchMeta = SearchMeta::new(
    "hdr-desktop-white",
    "Desktop & shell SDR white",
    "Diffuse white luminance for desktop chrome (80–600 nits). Toggle switch to link with SDR Default.",
    "hdr calibration desktop shell sdr white link to sdr default linked",
);
const METADATA_MODE_META: SearchMeta = SearchMeta::new(
    "hdr-metadata-mode",
    "HDR metadata",
    "CTA-861 static HDR_OUTPUT_METADATA signaling mode sent to the monitor.",
    "hdr calibration metadata auto edid manual",
);
const OUTPUT_BPC_META: SearchMeta = SearchMeta::new(
    "hdr-bpc",
    "Bit depth (max bpc)",
    "Preferred connector bit depth negotiated under HDR mode.",
    "hdr calibration bit depth max bpc auto 10-bit 12-bit",
);
const FORCE_CAPABLE_META: SearchMeta = SearchMeta::new(
    "hdr-force-capable",
    "Allow unverified HDR (EDID override)",
    "Forces HDR toggle availability on displays missing CTA-861 HDR metadata blocks. May produce blank or clipped output.",
    "hdr calibration unverified edid override force",
);

const FULL_CALIBRATION_METAS: &[SearchMeta] = &[
    PEAK_META,
    MAXFALL_META,
    MIN_LUM_META,
    DIMMER_META,
    PEAK_CAP_META,
    DESKTOP_WHITE_META,
    METADATA_MODE_META,
    OUTPUT_BPC_META,
];

pub(super) fn calibration_matches_query(
    state: &SettingsState,
    selected: &OutputSummary,
    query: &SearchQuery,
) -> bool {
    let cfg = state.hdr_output_config(&selected.name);
    let show_full = selected.hdr_capable || cfg.force_hdr_capable;
    FORCE_CAPABLE_META.matches(query)
        || (show_full
            && FULL_CALIBRATION_METAS
                .iter()
                .any(|meta| meta.matches(query)))
}

/// Resolves the effective SDR -> HDR defaults for `output` by overlaying its sparse
/// `sdr_defaults` onto global `[defaults.sdr]`.
#[must_use]
pub(super) fn effective_output_sdr(state: &SettingsState, cfg: &OutputHdrConfig) -> SdrToHdrConfig {
    let base = state.hdr.defaults.sdr;
    let mut resolved = base;
    cfg.sdr_defaults.apply_to(&mut resolved, &base);
    resolved
}

/// Resolves the effective HDR content defaults for `output` by overlaying its sparse
/// `hdr_defaults` onto global `[defaults.hdr]`.
#[must_use]
pub(super) fn effective_output_hdr(
    state: &SettingsState,
    cfg: &OutputHdrConfig,
) -> HdrContentConfig {
    let base = state.hdr.defaults.hdr;
    let mut resolved = base;
    cfg.hdr_defaults.apply_to(&mut resolved, &base);
    resolved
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
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let state = ctx.state;
    let look = &state.look;
    let cfg = state.hdr_output_config(&selected.name);
    let target = OutputRowTarget {
        selected,
        cfg: &cfg,
        locked: state.is_calibration_mutation_locked(Some(&selected.name)),
    };
    let show_full = selected.hdr_capable || cfg.force_hdr_capable;
    let mut rows = Vec::new();
    if target.locked {
        rows.push(Some(calibration_lock_banner_row(look, &selected.name)));
    }
    if show_full {
        append_full_calibration_rows(ctx, target, menu_layer, &mut rows);
    }
    ctx.push_if(&mut rows, ctx.matches(FORCE_CAPABLE_META), || {
        force_capable_row(look, target)
    });
    group_card(look, rows)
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

fn append_full_calibration_rows(
    ctx: &SectionContext<'_>,
    target: OutputRowTarget<'_>,
    menu_layer: &mut Vec<El>,
    rows: &mut Vec<Option<El>>,
) {
    let state = ctx.state;
    let look = &state.look;
    let sdr = effective_output_sdr(state, target.cfg);
    append_luminance_rows(ctx, target, rows);
    ctx.push_if(rows, ctx.matches(DIMMER_META), || {
        dimmer_row(state, target, sdr.sdr_white_nits)
    });
    ctx.push_if(rows, ctx.matches(PEAK_CAP_META), || {
        peak_cap_row(state, target)
    });
    ctx.push_if(rows, ctx.matches(DESKTOP_WHITE_META), || {
        desktop_white_row(state, target, sdr.sdr_white_nits)
    });
    ctx.push_if(rows, ctx.matches(METADATA_MODE_META), || {
        metadata_mode_row(state, target, menu_layer)
    });
    ctx.push_if(rows, ctx.matches(OUTPUT_BPC_META), || {
        output_bpc_row(look, target)
    });
}

struct LuminanceRowInput {
    meta: SearchMeta,
    value: f64,
    range: Range,
    is_manual: bool,
    make_patch: fn(ClearableF32) -> OutputHdrPatch,
}

fn peak_patch(val: ClearableF32) -> OutputHdrPatch {
    OutputHdrPatch {
        peak_luminance_nits: Some(val),
        ..OutputHdrPatch::default()
    }
}

fn maxfall_patch(val: ClearableF32) -> OutputHdrPatch {
    OutputHdrPatch {
        max_frame_avg_luminance_nits: Some(val),
        ..OutputHdrPatch::default()
    }
}

fn min_lum_patch(val: ClearableF32) -> OutputHdrPatch {
    OutputHdrPatch {
        min_luminance_nits: Some(val),
        ..OutputHdrPatch::default()
    }
}

fn append_luminance_rows(
    ctx: &SectionContext<'_>,
    target: OutputRowTarget<'_>,
    rows: &mut Vec<Option<El>>,
) {
    let selected = target.selected;
    let cfg = target.cfg;
    let edid_peak = f64::from(
        selected
            .edid_max_luminance_nits
            .unwrap_or(DEFAULT_DISPLAY_PEAK_NITS as u32),
    );
    let edid_fall = f64::from(
        selected
            .edid_max_fall_nits
            .unwrap_or(DEFAULT_DISPLAY_MAX_FALL_NITS as u32),
    );
    let edid_min = selected
        .edid_min_luminance_10000th_nits
        .map_or(f64::from(DEFAULT_DISPLAY_MIN_NITS), |v| {
            f64::from(v) / 10_000.0
        });
    let specs = [
        LuminanceRowInput {
            meta: PEAK_META,
            value: cfg
                .peak_luminance_nits
                .as_option()
                .map_or(edid_peak, f64::from),
            range: Range::new(200.0, 10_000.0, 50.0).page(200.0),
            is_manual: matches!(cfg.peak_luminance_nits, ClearableF32::Value(_)),
            make_patch: peak_patch,
        },
        LuminanceRowInput {
            meta: MAXFALL_META,
            value: cfg
                .max_frame_avg_luminance_nits
                .as_option()
                .map_or(edid_fall, f64::from),
            range: Range::new(100.0, 4000.0, 25.0).page(100.0),
            is_manual: matches!(cfg.max_frame_avg_luminance_nits, ClearableF32::Value(_)),
            make_patch: maxfall_patch,
        },
        LuminanceRowInput {
            meta: MIN_LUM_META,
            value: cfg
                .min_luminance_nits
                .as_option()
                .map_or(edid_min, f64::from),
            range: Range::new(0.0, 1.0, 0.0001).page(0.01),
            is_manual: matches!(cfg.min_luminance_nits, ClearableF32::Value(_)),
            make_patch: min_lum_patch,
        },
    ];
    for spec in specs {
        ctx.push_if(rows, ctx.matches(spec.meta), || {
            luminance_row(ctx.state, target, spec)
        });
    }
}

fn luminance_row(
    state: &SettingsState,
    target: OutputRowTarget<'_>,
    input: LuminanceRowInput,
) -> El {
    let selected = target.selected;
    let out_set = selected.name.clone();
    let out_reset = selected.name.clone();
    let key = format!("{}-{}", input.meta.id, selected.name);
    let make_patch = input.make_patch;
    clearable_nits_row(
        state,
        ClearableNitsSpec {
            key: &key,
            title: input.meta.label,
            desc: input.meta.description,
            value: input.value,
            range: input.range,
            unit: " nit",
            is_manual: input.is_manual,
            locked: target.locked,
        },
        move |s, v| {
            s.update_hdr_output(&out_set, make_patch(ClearableF32::Value(v as f32)));
        },
        move |s| {
            s.update_hdr_output(&out_reset, make_patch(ClearableF32::Auto));
        },
    )
}

struct ClearableNitsSpec<'a> {
    key: &'a str,
    title: &'a str,
    desc: &'a str,
    value: f64,
    range: Range,
    unit: &'a str,
    is_manual: bool,
    locked: bool,
}

fn clearable_nits_row(
    state: &SettingsState,
    spec: ClearableNitsSpec<'_>,
    on_set: impl Fn(&mut SettingsState, f64) + 'static,
    on_reset: impl Fn(&mut SettingsState) + 'static,
) -> El {
    let look = &state.look;
    let slider = keyed_slider_control(
        state,
        look,
        spec.key.to_owned(),
        spec.title.to_owned(),
        spec.value,
        spec.range,
        spec.unit,
        move |s, v, _| on_set(s, v),
    )
    .disabled(spec.locked);
    let reset = action_button(
        look,
        format!("{}-reset-edid", spec.key),
        "Reset EDID",
        Some(IconName::Refresh),
        false,
        spec.locked || !spec.is_manual,
        move |s, _| on_reset(s),
    );
    option_row(
        look,
        RowSpec::new(spec.key, spec.title, spec.desc)
            .overridden(spec.is_manual)
            .disabled(spec.locked),
        row()
            .gap(8.0)
            .items_center()
            .layer_opacity(if spec.locked { DISABLED_OPACITY } else { 1.0 })
            .child(slider)
            .child(reset),
    )
}

pub(super) fn dimmer_description(sdr_white_nits: f32, scale: f32) -> String {
    let clamped = scale.clamp(0.25, 1.0);
    if clamped < 0.999 {
        let effective_sdr = (sdr_white_nits * clamped).round();
        format!(
            "Software master HDR dimmer (25–100%). Effective scaled SDR white: {effective_sdr:.0} nit (capped at 100% to avoid clipping)."
        )
    } else {
        "Software master HDR dimmer (25–100%, capped at 100% to avoid post-tonemap HDR clipping)."
            .to_owned()
    }
}

fn dimmer_row(state: &SettingsState, target: OutputRowTarget<'_>, sdr_white_nits: f32) -> El {
    let look = &state.look;
    let selected = target.selected;
    let cfg = target.cfg;
    let locked = target.locked;
    let pct = (f64::from(cfg.global_hdr_luminance_scale.clamp(0.25, 1.0)) * 100.0).round();
    let desc = dimmer_description(sdr_white_nits, cfg.global_hdr_luminance_scale);
    let conn = selected.name.clone();
    let slider = keyed_slider_control(
        state,
        look,
        format!("hdr-dimmer-{}", selected.name),
        format!("{} HDR output dimmer", selected.name),
        pct,
        Range::new(25.0, 100.0, 1.0).page(10.0),
        "%",
        move |s, val, _| {
            s.update_hdr_output(
                &conn,
                OutputHdrPatch {
                    global_hdr_luminance_scale: Some((val as f32 / 100.0).clamp(0.25, 1.0)),
                    ..OutputHdrPatch::default()
                },
            );
        },
    )
    .disabled(locked);
    let key = format!("{}-{}", DIMMER_META.id, selected.name);
    option_row(
        look,
        RowSpec {
            key: &key,
            description: &desc,
            ..DIMMER_META.row_spec()
        }
        .disabled(locked),
        slider,
    )
}

fn peak_cap_row(state: &SettingsState, target: OutputRowTarget<'_>) -> El {
    let look = &state.look;
    let panel_peak = f64::from(
        target
            .cfg
            .peak_luminance_nits
            .as_option()
            .or_else(|| target.selected.edid_max_luminance_nits.map(|v| v as f32))
            .unwrap_or(DEFAULT_DISPLAY_PEAK_NITS)
            .max(150.0),
    );
    let control = peak_cap_control(state, target, panel_peak);
    let key = format!("{}-{}", PEAK_CAP_META.id, target.selected.name);
    option_row(
        look,
        RowSpec {
            key: &key,
            ..PEAK_CAP_META.row_spec()
        }
        .disabled(target.locked),
        control,
    )
}

fn peak_cap_control(state: &SettingsState, target: OutputRowTarget<'_>, panel_peak: f64) -> El {
    let look = &state.look;
    let name = &target.selected.name;
    let enabled = matches!(target.cfg.output_max_nits_clamp, ClearableF32::Value(_));
    let conn_t = name.clone();
    let toggle = switch_control(
        look,
        format!("hdr-peak-cap-toggle-{name}"),
        "Enable HDR peak cap",
        enabled,
        target.locked,
        move |s, on, _| {
            let val = if on {
                ClearableF32::Value(panel_peak.min(600.0) as f32)
            } else {
                ClearableF32::Auto
            };
            s.update_hdr_output(
                &conn_t,
                OutputHdrPatch {
                    output_max_nits_clamp: Some(val),
                    ..OutputHdrPatch::default()
                },
            );
        },
    );
    if !enabled {
        return row()
            .gap(10.0)
            .items_center()
            .child(badge_pill(look, "Off", BadgeTone::Muted))
            .child(toggle);
    }
    let current = target
        .cfg
        .output_max_nits_clamp
        .as_option()
        .map_or(panel_peak, |v| f64::from(v).clamp(150.0, panel_peak));
    let conn_s = name.clone();
    let slider = keyed_slider_control(
        state,
        look,
        format!("hdr-peak-cap-{name}"),
        "Peak cap ceiling".to_owned(),
        current,
        Range::new(150.0, panel_peak.max(150.0), 10.0).page(50.0),
        " nit",
        move |s, val, _| {
            s.update_hdr_output(
                &conn_s,
                OutputHdrPatch {
                    output_max_nits_clamp: Some(ClearableF32::Value(val as f32)),
                    ..OutputHdrPatch::default()
                },
            );
        },
    )
    .disabled(target.locked);
    row().gap(10.0).items_center().child(slider).child(toggle)
}

fn desktop_white_row(
    state: &SettingsState,
    target: OutputRowTarget<'_>,
    sdr_default_white: f32,
) -> El {
    let look = &state.look;
    let linked = target.cfg.link_desktop_to_sdr_default;
    let shown = if linked {
        sdr_default_white
    } else {
        target.cfg.desktop_sdr_white_nits
    }
    .clamp(MIN_DESKTOP_SDR_WHITE_NITS, MAX_DESKTOP_SDR_WHITE_NITS);
    let control = desktop_white_control(state, target, linked, shown);
    let key = format!("{}-{}", DESKTOP_WHITE_META.id, target.selected.name);
    option_row(
        look,
        RowSpec {
            key: &key,
            ..DESKTOP_WHITE_META.row_spec()
        }
        .disabled(linked || target.locked),
        control,
    )
}

fn desktop_white_control(
    state: &SettingsState,
    target: OutputRowTarget<'_>,
    linked: bool,
    shown: f32,
) -> El {
    let look = &state.look;
    let name = &target.selected.name;
    let conn_l = name.clone();
    let link_switch = switch_control(
        look,
        format!("hdr-link-desktop-{name}"),
        "Link to SDR Default",
        linked,
        target.locked,
        move |s, on, _| {
            s.update_hdr_output(
                &conn_l,
                OutputHdrPatch {
                    link_desktop_to_sdr_default: Some(on),
                    ..OutputHdrPatch::default()
                },
            );
        },
    );
    if linked {
        return row()
            .gap(10.0)
            .items_center()
            .child(badge_pill(
                look,
                format!("Linked \u{00B7} {shown:.0} nit"),
                BadgeTone::Muted,
            ))
            .child(link_switch);
    }
    let conn_s = name.clone();
    let slider = keyed_slider_control(
        state,
        look,
        format!("hdr-desktop-white-{name}"),
        "Desktop & shell SDR white".to_owned(),
        f64::from(shown),
        Range::new(
            f64::from(MIN_DESKTOP_SDR_WHITE_NITS),
            f64::from(MAX_DESKTOP_SDR_WHITE_NITS),
            1.0,
        )
        .page(20.0),
        " nit",
        move |s, val, _| {
            s.update_hdr_output(
                &conn_s,
                OutputHdrPatch {
                    desktop_sdr_white_nits: Some(val as f32),
                    ..OutputHdrPatch::default()
                },
            );
        },
    )
    .disabled(target.locked);
    row()
        .gap(10.0)
        .items_center()
        .child(slider)
        .child(link_switch)
}

fn metadata_mode_row(
    state: &SettingsState,
    target: OutputRowTarget<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let look = &state.look;
    let selected = target.selected;
    let cfg = target.cfg;
    let locked = target.locked;
    let label = match cfg.hdr_metadata_mode {
        HdrMetadataMode::AutoEdid => "Auto EDID",
        HdrMetadataMode::Manual => "Manual",
    };
    let conn_a = selected.name.clone();
    let conn_m = selected.name.clone();
    let menu = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Owned(format!("hdr-metadata-mode-{}", selected.name)),
            title: Cow::Borrowed("HDR metadata"),
            current: label.to_owned(),
            disabled: locked,
            options: vec![
                ChoiceOption::new(
                    "Auto EDID",
                    cfg.hdr_metadata_mode == HdrMetadataMode::AutoEdid,
                    move |s, _| {
                        s.update_hdr_output(
                            &conn_a,
                            OutputHdrPatch {
                                hdr_metadata_mode: Some(HdrMetadataMode::AutoEdid),
                                ..OutputHdrPatch::default()
                            },
                        );
                    },
                ),
                ChoiceOption::new(
                    "Manual",
                    cfg.hdr_metadata_mode == HdrMetadataMode::Manual,
                    move |s, _| {
                        s.update_hdr_output(
                            &conn_m,
                            OutputHdrPatch {
                                hdr_metadata_mode: Some(HdrMetadataMode::Manual),
                                ..OutputHdrPatch::default()
                            },
                        );
                    },
                ),
            ],
        },
        menu_layer,
    );
    let key = format!("{}-{}", METADATA_MODE_META.id, selected.name);
    option_row(
        look,
        RowSpec {
            key: &key,
            ..METADATA_MODE_META.row_spec()
        }
        .disabled(locked),
        menu,
    )
}

fn output_bpc_row(look: &KylverLook, target: OutputRowTarget<'_>) -> El {
    let selected = target.selected;
    let cfg = target.cfg;
    let locked = target.locked;
    let modes = [
        (OutputBpc::Auto, "Auto"),
        (OutputBpc::Bpc10, "10-bit"),
        (OutputBpc::Bpc12, "12-bit"),
    ];
    let key = format!("{}-{}", OUTPUT_BPC_META.id, selected.name);
    let control = if locked {
        let active_idx = modes.iter().position(|(m, _)| *m == cfg.output_bpc);
        super::disabled_segmented_preview(look, &["Auto", "10-bit", "12-bit"], active_idx)
    } else {
        let choices: Vec<OwnedSegmentChoice> = modes
            .into_iter()
            .map(|(mode, label)| {
                let conn = selected.name.clone();
                (
                    label.to_owned(),
                    cfg.output_bpc == mode,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.update_hdr_output(
                            &conn,
                            OutputHdrPatch {
                                output_bpc: Some(mode),
                                ..OutputHdrPatch::default()
                            },
                        );
                    }) as PickHandler,
                )
            })
            .collect();
        segmented_toggles_owned(look, &key, choices)
    };
    option_row(
        look,
        RowSpec {
            key: &key,
            ..OUTPUT_BPC_META.row_spec()
        }
        .disabled(locked),
        control,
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
