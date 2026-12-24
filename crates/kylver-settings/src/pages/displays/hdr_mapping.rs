// SPDX-License-Identifier: MIT

//! Default SDR -> HDR and native HDR content mapping sections on the Displays & Color page.

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::{HdrPresetTarget, OutputSummary};
use kylver_tokens::hdr::{
    HdrContentPatch, InverseToneMapMode, MAX_BLACK_LEVEL_OFFSET, MAX_CUSTOM_GAMMA, MAX_EXPOSURE_EV,
    MAX_MIDTONE_GAMMA, MAX_ROLLOFF_KNEE, MAX_SATURATION, MAX_SDR_CONTRAST, MAX_SDR_WHITE_NITS,
    MIN_BLACK_LEVEL_OFFSET, MIN_CUSTOM_GAMMA, MIN_EXPOSURE_EV, MIN_MIDTONE_GAMMA, MIN_ROLLOFF_KNEE,
    MIN_SATURATION, MIN_SDR_CONTRAST, MIN_SDR_WHITE_NITS, OutputHdrPatch, SdrEotfMode,
    SdrGamutMapping, SdrToHdrConfig, SdrToHdrPatch, ToneMapOperator,
};
use rune::{El, Tx, row, text};

use super::SectionContext;
use super::hdr::{effective_output_hdr, effective_output_sdr};
use crate::controls::{
    OwnedSegmentChoice, PickHandler, Range, RowSpec, group_card, keyed_slider_control, option_row,
    row_desc_font, segmented_toggles_owned,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const SDR_PRESETS_META: SearchMeta = SearchMeta::new(
    "hdr-presets",
    "Preset",
    "Apply a built-in SDR/HDR tuning bundle to this output.",
    "hdr sdr preset tuning bundle autohdr",
);
const SDR_WHITE_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-white",
    "SDR white level",
    "Diffuse white luminance for SDR windows (50–1000 nits).",
    "hdr sdr white nits",
);
const SDR_EOTF_META: SearchMeta = SearchMeta::new(
    "hdr-eotf",
    "SDR curve (EOTF)",
    "Decode curve applied to SDR content (Gamma 2.2 recommended on OLED panels).",
    "hdr sdr gamma 2.2 2.4 srgb eotf custom",
);
const SDR_CUSTOM_GAMMA_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-custom-gamma",
    "Custom gamma",
    "Power-law EOTF exponent (1.80–2.80).",
    "hdr sdr custom gamma eotf",
);
const SDR_CONTRAST_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-contrast",
    "Contrast",
    "White-pinned mid-gray contrast exponent (0.50–2.00\u{00D7}).",
    "hdr sdr contrast",
);
const SDR_BLACK_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-black",
    "Black level",
    "Perceptual black-floor trim (-0.02 to +0.02).",
    "hdr sdr black level",
);
const SDR_SATURATION_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-saturation",
    "Saturation",
    "Luminance-preserving saturation multiplier (0.50–1.50\u{00D7}).",
    "hdr sdr saturation",
);
const SDR_GAMUT_META: SearchMeta = SearchMeta::new(
    "hdr-gamut",
    "Gamut mapping",
    "Target color gamut expansion when converting SDR Rec.709 into BT.2020.",
    "hdr sdr gamut rec709 p3 vivid",
);
const SDR_GAMUT_EXPANSION_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-gamut-expansion",
    "Gamut expansion",
    "Blend strength toward the expanded gamut (0–100%).",
    "hdr sdr gamut expansion rec709 p3 vivid",
);
const SDR_ITM_META: SearchMeta = SearchMeta::new(
    "hdr-itm",
    "Inverse tone mapping",
    "Expand bright SDR highlights above diffuse white.",
    "hdr sdr inverse tone map rollout autohdr",
);
const SDR_ITM_PEAK_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-itm-peak",
    "ITM peak luminance",
    "Target peak luminance for expanded highlights.",
    "hdr sdr inverse tone map peak luminance",
);
const SDR_ITM_KNEE_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-itm-knee",
    "ITM knee",
    "Relative luminance where highlight boost starts (50–95%).",
    "hdr sdr inverse tone map knee",
);
const SDR_ITM_STRENGTH_META: SearchMeta = SearchMeta::new(
    "hdr-sdr-itm-strength",
    "AutoHDR strength",
    "Chroma- and luminance-weighted AutoHDR expansion strength (0–100%).",
    "hdr sdr autohdr strength inverse tone map",
);

const HDR_TONEMAP_META: SearchMeta = SearchMeta::new(
    "hdr-tonemap",
    "Tone mapping",
    "Highlight compression operator applied to native HDR surfaces.",
    "hdr content tone mapping passthrough bt2390 spline hard clip",
);
const HDR_EXPOSURE_META: SearchMeta = SearchMeta::new(
    "hdr-exposure",
    "Exposure trim",
    "Pre-tonemap exposure adjustment (-2.00 to +2.00 EV).",
    "hdr content exposure ev trim",
);
const HDR_MIDTONE_GAMMA_META: SearchMeta = SearchMeta::new(
    "hdr-midtone-gamma",
    "Midtone gamma",
    "Perceptual PQ midtone gamma curve (0.70–1.40).",
    "hdr content midtone gamma",
);
const HDR_BLACK_FLOOR_META: SearchMeta = SearchMeta::new(
    "hdr-black-floor",
    "Black floor",
    "White-pinned PQ black floor trim (-0.02 to +0.02).",
    "hdr content black floor",
);
const HDR_SATURATION_META: SearchMeta = SearchMeta::new(
    "hdr-saturation",
    "Saturation",
    "Linear BT.2020 saturation multiplier (0.50–1.50\u{00D7}).",
    "hdr content saturation",
);
const HDR_ROLLOFF_KNEE_META: SearchMeta = SearchMeta::new(
    "hdr-rolloff-knee",
    "Roll-off knee",
    "Shoulder roll-off start fraction for Spline tone mapping (0.50–0.95).",
    "hdr content spline rolloff knee",
);

const BASE_SDR_METAS: &[SearchMeta] = &[
    SDR_PRESETS_META,
    SDR_WHITE_META,
    SDR_EOTF_META,
    SDR_CONTRAST_META,
    SDR_BLACK_META,
    SDR_SATURATION_META,
    SDR_GAMUT_META,
    SDR_ITM_META,
];

const BASE_HDR_METAS: &[SearchMeta] = &[
    HDR_TONEMAP_META,
    HDR_EXPOSURE_META,
    HDR_MIDTONE_GAMMA_META,
    HDR_BLACK_FLOOR_META,
    HDR_SATURATION_META,
];

struct HdrSliderSpec<'a> {
    connector: &'a str,
    meta: SearchMeta,
    value: f64,
    range: Range,
    unit: &'a str,
    indented: bool,
}

struct SegmentRowSpec<'a, T> {
    connector: &'a str,
    meta: SearchMeta,
    options: &'a [(&'a str, T)],
    current: T,
    locked: bool,
}

fn sdr_preset_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    SDR_PRESETS_META.matches(query)
        || state
            .hdr
            .presets
            .iter()
            .any(|preset| SDR_PRESETS_META.matches_with(query, &[&preset.label]))
}

fn sdr_itm_matches(sdr: &SdrToHdrConfig, query: &SearchQuery) -> bool {
    if sdr.inverse_tone_map == InverseToneMapMode::Off {
        return false;
    }
    let autohdr =
        sdr.inverse_tone_map == InverseToneMapMode::AutoHdr && SDR_ITM_STRENGTH_META.matches(query);
    SDR_ITM_PEAK_META.matches(query) || SDR_ITM_KNEE_META.matches(query) || autohdr
}

pub(super) fn sdr_mapping_matches_query(
    state: &SettingsState,
    selected: &OutputSummary,
    query: &SearchQuery,
) -> bool {
    let cfg = state.hdr_output_config(&selected.name);
    let sdr = effective_output_sdr(state, &cfg);
    let custom_gamma =
        matches!(sdr.eotf, SdrEotfMode::Custom { .. }) && SDR_CUSTOM_GAMMA_META.matches(query);
    let gamut_exp = sdr.gamut_mapping != SdrGamutMapping::AccurateRec709
        && SDR_GAMUT_EXPANSION_META.matches(query);
    sdr_preset_matches(state, query)
        || BASE_SDR_METAS.iter().any(|meta| meta.matches(query))
        || custom_gamma
        || gamut_exp
        || sdr_itm_matches(&sdr, query)
}

pub(super) fn hdr_content_matches_query(
    state: &SettingsState,
    selected: &OutputSummary,
    query: &SearchQuery,
) -> bool {
    let cfg = state.hdr_output_config(&selected.name);
    let hdr = effective_output_hdr(state, &cfg);
    BASE_HDR_METAS.iter().any(|meta| meta.matches(query))
        || (hdr.tone_map == ToneMapOperator::SplineRolloff && HDR_ROLLOFF_KNEE_META.matches(query))
}

type SdrSlider<'a> = (HdrSliderSpec<'a>, fn(f64) -> SdrToHdrPatch);
type HdrSlider<'a> = (HdrSliderSpec<'a>, fn(f64) -> HdrContentPatch);

struct MappingCtx<'a> {
    section: &'a SectionContext<'a>,
    name: &'a str,
    sdr: &'a SdrToHdrConfig,
    locked: bool,
}

impl MappingCtx<'_> {
    fn push_sdr(
        &self,
        rows: &mut Vec<Option<El>>,
        spec: HdrSliderSpec<'_>,
        make_patch: fn(f64) -> SdrToHdrPatch,
    ) {
        self.section
            .push_if(rows, self.section.matches(spec.meta), || {
                sdr_slider(self.section.state, spec, self.locked, make_patch)
            });
    }
}

pub(super) fn sdr_mapping_section(
    ctx: &SectionContext<'_>,
    selected: &OutputSummary,
) -> Option<El> {
    if !ctx.output_hit && !sdr_mapping_matches_query(ctx.state, selected, ctx.query) {
        return None;
    }
    let look = &ctx.state.look;
    let cfg = ctx.state.hdr_output_config(&selected.name);
    let sdr = effective_output_sdr(ctx.state, &cfg);
    let mctx = MappingCtx {
        section: ctx,
        name: &selected.name,
        sdr: &sdr,
        locked: ctx
            .state
            .is_calibration_mutation_locked(Some(&selected.name)),
    };
    let mut rows = Vec::new();
    ctx.push_if(&mut rows, !selected.hdr_enabled, || {
        hdr_off_hint(look, mctx.name)
    });
    ctx.push_if(
        &mut rows,
        ctx.output_hit || sdr_preset_matches(ctx.state, ctx.query),
        || preset_pills_row(ctx.state, mctx.name, mctx.locked),
    );
    append_sdr_base_rows(&mctx, &mut rows);
    append_sdr_color_rows(&mctx, &mut rows);
    append_sdr_itm_rows(&mctx, &mut rows);
    group_card(look, rows)
}

fn hdr_off_hint(look: &KylverLook, name: &str) -> El {
    row()
        .key(format!("hdr-off-hint-{name}"))
        .w_full()
        .px(18.0)
        .py(10.0)
        .gap(8.0)
        .items_center()
        .child(look.icon_el(IconName::Warning, 14.0, look.kit.c.warning.fg))
        .child(
            text(format!(
                "HDR is currently OFF on {name}. Changes apply as soon as HDR is enabled."
            ))
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted)
            .wrap(),
        )
}

fn preset_pills_row(state: &SettingsState, connector: &str, locked: bool) -> El {
    let look = &state.look;
    let key = format!("{}-{connector}", SDR_PRESETS_META.id);
    let control = if locked {
        let labels: Vec<&str> = state.hdr.presets.iter().map(|p| p.label.as_str()).collect();
        super::disabled_segmented_preview(look, &labels, None)
    } else {
        let choices: Vec<OwnedSegmentChoice> = state
            .hdr
            .presets
            .iter()
            .map(|preset| {
                let slug = preset.slug.clone();
                let target = HdrPresetTarget::Output {
                    name: connector.to_owned(),
                };
                (
                    preset.label.clone(),
                    false,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.apply_hdr_preset(target.clone(), &slug);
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
            ..SDR_PRESETS_META.row_spec()
        }
        .disabled(locked),
        control,
    )
}

fn slider_spec<'a>(
    connector: &'a str,
    meta: SearchMeta,
    (value, range, unit): (f64, Range, &'a str),
    indented: bool,
) -> HdrSliderSpec<'a> {
    HdrSliderSpec {
        connector,
        meta,
        value,
        range,
        unit,
        indented,
    }
}

fn sdr_white_patch(v: f64) -> SdrToHdrPatch {
    SdrToHdrPatch {
        sdr_white_nits: Some(v as f32),
        ..SdrToHdrPatch::default()
    }
}

fn sdr_custom_gamma_patch(v: f64) -> SdrToHdrPatch {
    SdrToHdrPatch {
        eotf: Some(SdrEotfMode::Custom { gamma: v as f32 }),
        ..SdrToHdrPatch::default()
    }
}

fn sdr_contrast_patch(v: f64) -> SdrToHdrPatch {
    SdrToHdrPatch {
        contrast: Some(v as f32),
        ..SdrToHdrPatch::default()
    }
}

fn sdr_black_patch(v: f64) -> SdrToHdrPatch {
    SdrToHdrPatch {
        black_level_offset: Some(v as f32),
        ..SdrToHdrPatch::default()
    }
}

fn sdr_saturation_patch(v: f64) -> SdrToHdrPatch {
    SdrToHdrPatch {
        saturation: Some(v as f32),
        ..SdrToHdrPatch::default()
    }
}

fn sdr_gamut_exp_patch(v: f64) -> SdrToHdrPatch {
    SdrToHdrPatch {
        gamut_expansion: Some((v / 100.0) as f32),
        ..SdrToHdrPatch::default()
    }
}

fn sdr_itm_peak_patch(v: f64) -> SdrToHdrPatch {
    SdrToHdrPatch {
        itm_peak_nits: Some(v as f32),
        ..SdrToHdrPatch::default()
    }
}

fn sdr_itm_knee_patch(v: f64) -> SdrToHdrPatch {
    SdrToHdrPatch {
        itm_knee: Some((v / 100.0) as f32),
        ..SdrToHdrPatch::default()
    }
}

fn sdr_itm_strength_patch(v: f64) -> SdrToHdrPatch {
    SdrToHdrPatch {
        itm_strength: Some((v / 100.0) as f32),
        ..SdrToHdrPatch::default()
    }
}

fn append_sdr_base_rows(mctx: &MappingCtx<'_>, rows: &mut Vec<Option<El>>) {
    let ctx = mctx.section;
    let sdr = mctx.sdr;
    let white_range = Range::new(
        f64::from(MIN_SDR_WHITE_NITS),
        f64::from(MAX_SDR_WHITE_NITS),
        1.0,
    )
    .page(25.0);
    mctx.push_sdr(
        rows,
        slider_spec(
            mctx.name,
            SDR_WHITE_META,
            (f64::from(sdr.sdr_white_nits), white_range, " nit"),
            false,
        ),
        sdr_white_patch,
    );
    ctx.push_if(rows, ctx.matches(SDR_EOTF_META), || {
        sdr_eotf_row(&ctx.state.look, mctx.name, sdr.eotf, mctx.locked)
    });
    if let SdrEotfMode::Custom { gamma } = sdr.eotf {
        let range = Range::new(
            f64::from(MIN_CUSTOM_GAMMA),
            f64::from(MAX_CUSTOM_GAMMA),
            0.05,
        )
        .page(0.1);
        mctx.push_sdr(
            rows,
            slider_spec(
                mctx.name,
                SDR_CUSTOM_GAMMA_META,
                (f64::from(gamma), range, ""),
                true,
            ),
            sdr_custom_gamma_patch,
        );
    }
}

fn sdr_color_sliders<'a>(name: &'a str, sdr: &SdrToHdrConfig) -> [SdrSlider<'a>; 3] {
    let contrast_range = Range::new(
        f64::from(MIN_SDR_CONTRAST),
        f64::from(MAX_SDR_CONTRAST),
        0.02,
    )
    .page(0.1);
    let black_range = Range::new(
        f64::from(MIN_BLACK_LEVEL_OFFSET),
        f64::from(MAX_BLACK_LEVEL_OFFSET),
        0.002,
    )
    .page(0.005);
    let sat_range =
        Range::new(f64::from(MIN_SATURATION), f64::from(MAX_SATURATION), 0.02).page(0.1);
    [
        (
            slider_spec(
                name,
                SDR_CONTRAST_META,
                (f64::from(sdr.contrast), contrast_range, "\u{00D7}"),
                false,
            ),
            sdr_contrast_patch,
        ),
        (
            slider_spec(
                name,
                SDR_BLACK_META,
                (f64::from(sdr.black_level_offset), black_range, ""),
                false,
            ),
            sdr_black_patch,
        ),
        (
            slider_spec(
                name,
                SDR_SATURATION_META,
                (f64::from(sdr.saturation), sat_range, "\u{00D7}"),
                false,
            ),
            sdr_saturation_patch,
        ),
    ]
}

fn append_sdr_color_rows(mctx: &MappingCtx<'_>, rows: &mut Vec<Option<El>>) {
    let ctx = mctx.section;
    let sdr = mctx.sdr;
    for (spec, patch) in sdr_color_sliders(mctx.name, sdr) {
        mctx.push_sdr(rows, spec, patch);
    }
    ctx.push_if(rows, ctx.matches(SDR_GAMUT_META), || {
        sdr_segment_row(
            &ctx.state.look,
            SegmentRowSpec {
                connector: mctx.name,
                meta: SDR_GAMUT_META,
                options: &[
                    ("Rec.709", SdrGamutMapping::AccurateRec709),
                    ("P3", SdrGamutMapping::ExpandedP3),
                    ("Vivid", SdrGamutMapping::VividBt2020),
                ],
                current: sdr.gamut_mapping,
                locked: mctx.locked,
            },
            |mode| SdrToHdrPatch {
                gamut_mapping: Some(mode),
                ..SdrToHdrPatch::default()
            },
        )
    });
    if sdr.gamut_mapping != SdrGamutMapping::AccurateRec709 {
        let range = Range::new(0.0, 100.0, 5.0).page(10.0);
        let pct = f64::from(sdr.gamut_expansion * 100.0);
        mctx.push_sdr(
            rows,
            slider_spec(mctx.name, SDR_GAMUT_EXPANSION_META, (pct, range, "%"), true),
            sdr_gamut_exp_patch,
        );
    }
}

fn sdr_segment_row<T: Copy + PartialEq + 'static>(
    look: &KylverLook,
    spec: SegmentRowSpec<'_, T>,
    make_sdr_patch: impl Fn(T) -> SdrToHdrPatch + Copy + 'static,
) -> El {
    segment_row(look, spec, move |mode| OutputHdrPatch {
        sdr_defaults: Some(make_sdr_patch(mode)),
        ..OutputHdrPatch::default()
    })
}

fn append_sdr_itm_rows(mctx: &MappingCtx<'_>, rows: &mut Vec<Option<El>>) {
    let ctx = mctx.section;
    let sdr = mctx.sdr;
    ctx.push_if(rows, ctx.matches(SDR_ITM_META), || {
        sdr_segment_row(
            &ctx.state.look,
            SegmentRowSpec {
                connector: mctx.name,
                meta: SDR_ITM_META,
                options: &[
                    ("Off", InverseToneMapMode::Off),
                    ("Rollout", InverseToneMapMode::HighlightRollout),
                    ("AutoHDR", InverseToneMapMode::AutoHdr),
                ],
                current: sdr.inverse_tone_map,
                locked: mctx.locked,
            },
            |mode| SdrToHdrPatch {
                inverse_tone_map: Some(mode),
                ..SdrToHdrPatch::default()
            },
        )
    });
    if sdr.inverse_tone_map == InverseToneMapMode::Off {
        return;
    }
    let peak_range = Range::new(f64::from(sdr.sdr_white_nits.max(100.0)), 1500.0, 20.0).page(100.0);
    let peak = f64::from(sdr.itm_peak_nits.max(sdr.sdr_white_nits));
    mctx.push_sdr(
        rows,
        slider_spec(
            mctx.name,
            SDR_ITM_PEAK_META,
            (peak, peak_range, " nit"),
            true,
        ),
        sdr_itm_peak_patch,
    );
    let knee_range = Range::new(50.0, 95.0, 1.0).page(5.0);
    mctx.push_sdr(
        rows,
        slider_spec(
            mctx.name,
            SDR_ITM_KNEE_META,
            (f64::from(sdr.itm_knee * 100.0), knee_range, "%"),
            true,
        ),
        sdr_itm_knee_patch,
    );
    if sdr.inverse_tone_map == InverseToneMapMode::AutoHdr {
        let strength_range = Range::new(0.0, 100.0, 5.0).page(10.0);
        mctx.push_sdr(
            rows,
            slider_spec(
                mctx.name,
                SDR_ITM_STRENGTH_META,
                (f64::from(sdr.itm_strength * 100.0), strength_range, "%"),
                true,
            ),
            sdr_itm_strength_patch,
        );
    }
}

fn hdr_exposure_patch(v: f64) -> HdrContentPatch {
    HdrContentPatch {
        exposure_ev: Some(v as f32),
        ..HdrContentPatch::default()
    }
}

fn hdr_midtone_patch(v: f64) -> HdrContentPatch {
    HdrContentPatch {
        midtone_gamma: Some(v as f32),
        ..HdrContentPatch::default()
    }
}

fn hdr_black_patch(v: f64) -> HdrContentPatch {
    HdrContentPatch {
        black_level_offset: Some(v as f32),
        ..HdrContentPatch::default()
    }
}

fn hdr_saturation_patch(v: f64) -> HdrContentPatch {
    HdrContentPatch {
        saturation: Some(v as f32),
        ..HdrContentPatch::default()
    }
}

fn hdr_rolloff_patch(v: f64) -> HdrContentPatch {
    HdrContentPatch {
        rolloff_knee: Some(v as f32),
        ..HdrContentPatch::default()
    }
}

fn tonemap_row(look: &KylverLook, name: &str, current: ToneMapOperator, locked: bool) -> El {
    segment_row(
        look,
        SegmentRowSpec {
            connector: name,
            meta: HDR_TONEMAP_META,
            options: &[
                ("Passthrough", ToneMapOperator::Passthrough),
                ("BT.2390", ToneMapOperator::Bt2390Eetf),
                ("Spline", ToneMapOperator::SplineRolloff),
                ("Hard Clip", ToneMapOperator::HardClip),
            ],
            current,
            locked,
        },
        |op| OutputHdrPatch {
            hdr_defaults: Some(HdrContentPatch {
                tone_map: Some(op),
                ..HdrContentPatch::default()
            }),
            ..OutputHdrPatch::default()
        },
    )
}

fn hdr_content_sliders<'a>(
    name: &'a str,
    hdr: &kylver_tokens::hdr::HdrContentConfig,
) -> [HdrSlider<'a>; 4] {
    let ev_range =
        Range::new(f64::from(MIN_EXPOSURE_EV), f64::from(MAX_EXPOSURE_EV), 0.05).page(0.25);
    let gamma_range = Range::new(
        f64::from(MIN_MIDTONE_GAMMA),
        f64::from(MAX_MIDTONE_GAMMA),
        0.02,
    )
    .page(0.1);
    let black_range = Range::new(
        f64::from(MIN_BLACK_LEVEL_OFFSET),
        f64::from(MAX_BLACK_LEVEL_OFFSET),
        0.002,
    )
    .page(0.005);
    let sat_range =
        Range::new(f64::from(MIN_SATURATION), f64::from(MAX_SATURATION), 0.02).page(0.1);
    [
        (
            slider_spec(
                name,
                HDR_EXPOSURE_META,
                (f64::from(hdr.exposure_ev), ev_range, " EV"),
                false,
            ),
            hdr_exposure_patch,
        ),
        (
            slider_spec(
                name,
                HDR_MIDTONE_GAMMA_META,
                (f64::from(hdr.midtone_gamma), gamma_range, ""),
                false,
            ),
            hdr_midtone_patch,
        ),
        (
            slider_spec(
                name,
                HDR_BLACK_FLOOR_META,
                (f64::from(hdr.black_level_offset), black_range, ""),
                false,
            ),
            hdr_black_patch,
        ),
        (
            slider_spec(
                name,
                HDR_SATURATION_META,
                (f64::from(hdr.saturation), sat_range, "\u{00D7}"),
                false,
            ),
            hdr_saturation_patch,
        ),
    ]
}

pub(super) fn hdr_content_section(
    ctx: &SectionContext<'_>,
    selected: &OutputSummary,
) -> Option<El> {
    if !ctx.output_hit && !hdr_content_matches_query(ctx.state, selected, ctx.query) {
        return None;
    }
    let look = &ctx.state.look;
    let cfg = ctx.state.hdr_output_config(&selected.name);
    let hdr = effective_output_hdr(ctx.state, &cfg);
    let name = &selected.name;
    let locked = ctx.state.is_calibration_mutation_locked(Some(name));
    let mut rows = Vec::new();
    ctx.push_if(&mut rows, ctx.matches(HDR_TONEMAP_META), || {
        tonemap_row(look, name, hdr.tone_map, locked)
    });
    for (spec, patch) in hdr_content_sliders(name, &hdr) {
        ctx.push_if(&mut rows, ctx.matches(spec.meta), || {
            hdr_slider(ctx.state, spec, locked, patch)
        });
    }
    if hdr.tone_map == ToneMapOperator::SplineRolloff {
        let range = Range::new(
            f64::from(MIN_ROLLOFF_KNEE),
            f64::from(MAX_ROLLOFF_KNEE),
            0.02,
        )
        .page(0.1);
        ctx.push_if(&mut rows, ctx.matches(HDR_ROLLOFF_KNEE_META), || {
            hdr_slider(
                ctx.state,
                slider_spec(
                    name,
                    HDR_ROLLOFF_KNEE_META,
                    (f64::from(hdr.rolloff_knee), range, ""),
                    true,
                ),
                locked,
                hdr_rolloff_patch,
            )
        });
    }
    group_card(look, rows)
}

fn sdr_slider(
    state: &SettingsState,
    spec: HdrSliderSpec<'_>,
    locked: bool,
    make_patch: impl Fn(f64) -> SdrToHdrPatch + 'static,
) -> El {
    output_slider_row(state, spec, locked, move |v| OutputHdrPatch {
        sdr_defaults: Some(make_patch(v)),
        ..OutputHdrPatch::default()
    })
}

fn hdr_slider(
    state: &SettingsState,
    spec: HdrSliderSpec<'_>,
    locked: bool,
    make_patch: impl Fn(f64) -> HdrContentPatch + 'static,
) -> El {
    output_slider_row(state, spec, locked, move |v| OutputHdrPatch {
        hdr_defaults: Some(make_patch(v)),
        ..OutputHdrPatch::default()
    })
}

fn output_slider_row(
    state: &SettingsState,
    spec: HdrSliderSpec<'_>,
    locked: bool,
    make_patch: impl Fn(f64) -> OutputHdrPatch + 'static,
) -> El {
    let look = &state.look;
    let conn = spec.connector.to_owned();
    let key = format!("{}-{}", spec.meta.id, spec.connector);
    let slider = if locked {
        super::disabled_slider_preview(look, spec.value, spec.range, spec.unit)
    } else {
        keyed_slider_control(
            state,
            look,
            key.clone(),
            spec.meta.label.to_owned(),
            spec.value,
            spec.range,
            spec.unit,
            move |s, v, _| {
                s.update_hdr_output(&conn, make_patch(v));
            },
        )
    };
    let mut row_spec = RowSpec {
        key: &key,
        ..spec.meta.row_spec()
    }
    .disabled(locked);
    if spec.indented {
        row_spec = row_spec.indented();
    }
    option_row(look, row_spec, slider)
}

fn sdr_eotf_row(look: &KylverLook, name: &str, current: SdrEotfMode, locked: bool) -> El {
    let custom_g = match current {
        SdrEotfMode::Custom { gamma } => gamma,
        _ => 2.2,
    };
    let modes = [
        ("sRGB", SdrEotfMode::SrgbPiecewise),
        ("2.2", SdrEotfMode::Gamma22),
        ("2.4", SdrEotfMode::Gamma24),
        ("Custom", SdrEotfMode::Custom { gamma: custom_g }),
    ];
    let key = format!("{}-{name}", SDR_EOTF_META.id);
    let control = if locked {
        let labels = ["sRGB", "2.2", "2.4", "Custom"];
        let active_idx = modes
            .iter()
            .position(|(_, m)| std::mem::discriminant(&current) == std::mem::discriminant(m));
        super::disabled_segmented_preview(look, &labels, active_idx)
    } else {
        let choices: Vec<OwnedSegmentChoice> = modes
            .into_iter()
            .map(|(label, mode)| {
                let conn = name.to_owned();
                let active = std::mem::discriminant(&current) == std::mem::discriminant(&mode);
                (
                    label.to_owned(),
                    active,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.update_hdr_output(
                            &conn,
                            OutputHdrPatch {
                                sdr_defaults: Some(SdrToHdrPatch {
                                    eotf: Some(mode),
                                    ..SdrToHdrPatch::default()
                                }),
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
            ..SDR_EOTF_META.row_spec()
        }
        .disabled(locked),
        control,
    )
}

fn segment_row<T: Copy + PartialEq + 'static>(
    look: &KylverLook,
    spec: SegmentRowSpec<'_, T>,
    make_patch: impl Fn(T) -> OutputHdrPatch + Copy + 'static,
) -> El {
    let key = format!("{}-{}", spec.meta.id, spec.connector);
    let control = if spec.locked {
        let labels: Vec<&str> = spec.options.iter().map(|&(label, _)| label).collect();
        let active_idx = spec
            .options
            .iter()
            .position(|&(_, mode)| spec.current == mode);
        super::disabled_segmented_preview(look, &labels, active_idx)
    } else {
        let choices: Vec<OwnedSegmentChoice> = spec
            .options
            .iter()
            .map(|&(label, mode)| {
                let conn = spec.connector.to_owned();
                (
                    label.to_owned(),
                    spec.current == mode,
                    Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                        s.update_hdr_output(&conn, make_patch(mode));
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
            ..spec.meta.row_spec()
        }
        .disabled(spec.locked),
        control,
    )
}
