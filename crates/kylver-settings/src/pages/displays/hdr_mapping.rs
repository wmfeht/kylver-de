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

use super::hdr::{effective_output_hdr, effective_output_sdr};
use crate::controls::{
    OwnedSegmentChoice, PickHandler, Range, RowSpec, group_card, keyed_slider_control, option_row,
    row_desc_font, segmented_toggles_owned,
};
use crate::state::SettingsState;

pub(super) fn sdr_mapping_section(
    state: &SettingsState,
    selected: &OutputSummary,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    if !matches(
        "hdr sdr white nits gamma 2.2 2.4 srgb eotf contrast black level saturation gamut rec709 p3 vivid inverse tone map rollout autohdr preset",
    ) {
        return None;
    }
    let look = &state.look;
    let cfg = state.hdr_output_config(&selected.name);
    let sdr = effective_output_sdr(state, &cfg);
    let mut rows = Vec::new();
    if !selected.hdr_enabled {
        rows.push(Some(hdr_off_hint(look, &selected.name)));
    }
    rows.push(Some(preset_pills_row(state, &selected.name)));
    rows.extend(sdr_control_rows(state, &selected.name, &sdr));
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

fn preset_pills_row(state: &SettingsState, connector: &str) -> El {
    let look = &state.look;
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
    option_row(
        look,
        RowSpec::new(
            &format!("hdr-presets-{connector}"),
            "Preset",
            "Apply a built-in SDR/HDR tuning bundle to this output.",
        ),
        segmented_toggles_owned(look, &format!("hdr-presets-{connector}"), choices),
    )
}

fn sdr_control_rows(state: &SettingsState, name: &str, sdr: &SdrToHdrConfig) -> Vec<Option<El>> {
    let look = &state.look;
    let mut rows = vec![
        Some(sdr_slider(
            state,
            name,
            "sdr-white",
            "SDR white level",
            "Diffuse white luminance for SDR windows (50–1000 nits).",
            f64::from(sdr.sdr_white_nits),
            Range::new(
                f64::from(MIN_SDR_WHITE_NITS),
                f64::from(MAX_SDR_WHITE_NITS),
                1.0,
            )
            .page(25.0),
            " nit",
            false,
            |v| SdrToHdrPatch {
                sdr_white_nits: Some(v as f32),
                ..SdrToHdrPatch::default()
            },
        )),
        Some(sdr_eotf_row(look, name, sdr.eotf)),
    ];
    if let SdrEotfMode::Custom { gamma } = sdr.eotf {
        rows.push(Some(sdr_slider(
            state,
            name,
            "sdr-custom-gamma",
            "Custom gamma",
            "Power-law EOTF exponent (1.80–2.80).",
            f64::from(gamma),
            Range::new(
                f64::from(MIN_CUSTOM_GAMMA),
                f64::from(MAX_CUSTOM_GAMMA),
                0.05,
            )
            .page(0.1),
            "",
            true,
            |v| SdrToHdrPatch {
                eotf: Some(SdrEotfMode::Custom { gamma: v as f32 }),
                ..SdrToHdrPatch::default()
            },
        )));
    }
    rows.extend([
        Some(sdr_slider(
            state,
            name,
            "sdr-contrast",
            "Contrast",
            "White-pinned mid-gray contrast exponent (0.50–2.00\u{00D7}).",
            f64::from(sdr.contrast),
            Range::new(
                f64::from(MIN_SDR_CONTRAST),
                f64::from(MAX_SDR_CONTRAST),
                0.02,
            )
            .page(0.1),
            "\u{00D7}",
            false,
            |v| SdrToHdrPatch {
                contrast: Some(v as f32),
                ..SdrToHdrPatch::default()
            },
        )),
        Some(sdr_slider(
            state,
            name,
            "sdr-black",
            "Black level",
            "Perceptual black-floor trim (-0.02 to +0.02).",
            f64::from(sdr.black_level_offset),
            Range::new(
                f64::from(MIN_BLACK_LEVEL_OFFSET),
                f64::from(MAX_BLACK_LEVEL_OFFSET),
                0.002,
            )
            .page(0.005),
            "",
            false,
            |v| SdrToHdrPatch {
                black_level_offset: Some(v as f32),
                ..SdrToHdrPatch::default()
            },
        )),
        Some(sdr_slider(
            state,
            name,
            "sdr-saturation",
            "Saturation",
            "Luminance-preserving saturation multiplier (0.50–1.50\u{00D7}).",
            f64::from(sdr.saturation),
            Range::new(f64::from(MIN_SATURATION), f64::from(MAX_SATURATION), 0.02).page(0.1),
            "\u{00D7}",
            false,
            |v| SdrToHdrPatch {
                saturation: Some(v as f32),
                ..SdrToHdrPatch::default()
            },
        )),
        Some(sdr_gamut_row(look, name, sdr.gamut_mapping)),
    ]);
    if sdr.gamut_mapping != SdrGamutMapping::AccurateRec709 {
        rows.push(Some(sdr_slider(
            state,
            name,
            "sdr-gamut-expansion",
            "Gamut expansion",
            "Blend strength toward the expanded gamut (0–100%).",
            f64::from(sdr.gamut_expansion * 100.0),
            Range::new(0.0, 100.0, 5.0).page(10.0),
            "%",
            true,
            |v| SdrToHdrPatch {
                gamut_expansion: Some((v / 100.0) as f32),
                ..SdrToHdrPatch::default()
            },
        )));
    }
    rows.push(Some(sdr_itm_row(look, name, sdr.inverse_tone_map)));
    if sdr.inverse_tone_map != InverseToneMapMode::Off {
        append_itm_sub_rows(state, name, sdr, &mut rows);
    }
    rows
}

fn append_itm_sub_rows(
    state: &SettingsState,
    name: &str,
    sdr: &SdrToHdrConfig,
    rows: &mut Vec<Option<El>>,
) {
    rows.push(Some(sdr_slider(
        state,
        name,
        "sdr-itm-peak",
        "ITM peak luminance",
        "Target peak luminance for expanded highlights.",
        f64::from(sdr.itm_peak_nits.max(sdr.sdr_white_nits)),
        Range::new(f64::from(sdr.sdr_white_nits.max(100.0)), 1500.0, 20.0).page(100.0),
        " nit",
        true,
        |v| SdrToHdrPatch {
            itm_peak_nits: Some(v as f32),
            ..SdrToHdrPatch::default()
        },
    )));
    rows.push(Some(sdr_slider(
        state,
        name,
        "sdr-itm-knee",
        "ITM knee",
        "Relative luminance where highlight boost starts (50–95%).",
        f64::from(sdr.itm_knee * 100.0),
        Range::new(50.0, 95.0, 1.0).page(5.0),
        "%",
        true,
        |v| SdrToHdrPatch {
            itm_knee: Some((v / 100.0) as f32),
            ..SdrToHdrPatch::default()
        },
    )));
    if sdr.inverse_tone_map == InverseToneMapMode::AutoHdr {
        rows.push(Some(sdr_slider(
            state,
            name,
            "sdr-itm-strength",
            "AutoHDR strength",
            "Chroma- and luminance-weighted AutoHDR expansion strength (0–100%).",
            f64::from(sdr.itm_strength * 100.0),
            Range::new(0.0, 100.0, 5.0).page(10.0),
            "%",
            true,
            |v| SdrToHdrPatch {
                itm_strength: Some((v / 100.0) as f32),
                ..SdrToHdrPatch::default()
            },
        )));
    }
}

pub(super) fn hdr_content_section(
    state: &SettingsState,
    selected: &OutputSummary,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    if !matches(
        "hdr content tone mapping passthrough bt2390 spline hard clip exposure ev midtone gamma black floor saturation",
    ) {
        return None;
    }
    let look = &state.look;
    let cfg = state.hdr_output_config(&selected.name);
    let hdr = effective_output_hdr(state, &cfg);
    let name = &selected.name;
    let mut rows = vec![
        Some(hdr_tonemap_row(look, name, hdr.tone_map)),
        Some(hdr_slider(
            state,
            name,
            "hdr-exposure",
            "Exposure trim",
            "Pre-tonemap exposure adjustment (-2.00 to +2.00 EV).",
            f64::from(hdr.exposure_ev),
            Range::new(f64::from(MIN_EXPOSURE_EV), f64::from(MAX_EXPOSURE_EV), 0.05).page(0.25),
            " EV",
            |v| HdrContentPatch {
                exposure_ev: Some(v as f32),
                ..HdrContentPatch::default()
            },
        )),
        Some(hdr_slider(
            state,
            name,
            "hdr-midtone-gamma",
            "Midtone gamma",
            "Perceptual PQ midtone gamma curve (0.70–1.40).",
            f64::from(hdr.midtone_gamma),
            Range::new(
                f64::from(MIN_MIDTONE_GAMMA),
                f64::from(MAX_MIDTONE_GAMMA),
                0.02,
            )
            .page(0.1),
            "",
            |v| HdrContentPatch {
                midtone_gamma: Some(v as f32),
                ..HdrContentPatch::default()
            },
        )),
        Some(hdr_slider(
            state,
            name,
            "hdr-black-floor",
            "Black floor",
            "White-pinned PQ black floor trim (-0.02 to +0.02).",
            f64::from(hdr.black_level_offset),
            Range::new(
                f64::from(MIN_BLACK_LEVEL_OFFSET),
                f64::from(MAX_BLACK_LEVEL_OFFSET),
                0.002,
            )
            .page(0.005),
            "",
            |v| HdrContentPatch {
                black_level_offset: Some(v as f32),
                ..HdrContentPatch::default()
            },
        )),
        Some(hdr_slider(
            state,
            name,
            "hdr-saturation",
            "Saturation",
            "Linear BT.2020 saturation multiplier (0.50–1.50\u{00D7}).",
            f64::from(hdr.saturation),
            Range::new(f64::from(MIN_SATURATION), f64::from(MAX_SATURATION), 0.02).page(0.1),
            "\u{00D7}",
            |v| HdrContentPatch {
                saturation: Some(v as f32),
                ..HdrContentPatch::default()
            },
        )),
    ];
    if hdr.tone_map == ToneMapOperator::SplineRolloff {
        rows.push(Some(hdr_slider(
            state,
            name,
            "hdr-rolloff-knee",
            "Roll-off knee",
            "Shoulder roll-off start fraction for Spline tone mapping (0.50–0.95).",
            f64::from(hdr.rolloff_knee),
            Range::new(
                f64::from(MIN_ROLLOFF_KNEE),
                f64::from(MAX_ROLLOFF_KNEE),
                0.02,
            )
            .page(0.1),
            "",
            |v| HdrContentPatch {
                rolloff_knee: Some(v as f32),
                ..HdrContentPatch::default()
            },
        )));
    }
    group_card(look, rows)
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared SDR slider builder eliminates repetitive option_row/OutputHdrPatch wiring"
)]
fn sdr_slider(
    state: &SettingsState,
    connector: &str,
    slug: &str,
    title: &str,
    desc: &str,
    value: f64,
    range: Range,
    unit: &str,
    indented: bool,
    make_patch: impl Fn(f64) -> SdrToHdrPatch + 'static,
) -> El {
    let look = &state.look;
    let conn = connector.to_owned();
    let key = format!("hdr-{slug}-{connector}");
    let slider = keyed_slider_control(
        state,
        look,
        key.clone(),
        title.to_owned(),
        value,
        range,
        unit,
        move |s, v, _| {
            s.update_hdr_output(
                &conn,
                OutputHdrPatch {
                    sdr_defaults: Some(make_patch(v)),
                    ..OutputHdrPatch::default()
                },
            );
        },
    );
    let mut spec = RowSpec::new(&key, title, desc);
    if indented {
        spec = spec.indented();
    }
    option_row(look, spec, slider)
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared HDR content slider builder mirrors sdr_slider"
)]
fn hdr_slider(
    state: &SettingsState,
    connector: &str,
    slug: &str,
    title: &str,
    desc: &str,
    value: f64,
    range: Range,
    unit: &str,
    make_patch: impl Fn(f64) -> HdrContentPatch + 'static,
) -> El {
    let look = &state.look;
    let conn = connector.to_owned();
    let key = format!("{slug}-{connector}");
    let slider = keyed_slider_control(
        state,
        look,
        key.clone(),
        title.to_owned(),
        value,
        range,
        unit,
        move |s, v, _| {
            s.update_hdr_output(
                &conn,
                OutputHdrPatch {
                    hdr_defaults: Some(make_patch(v)),
                    ..OutputHdrPatch::default()
                },
            );
        },
    );
    option_row(look, RowSpec::new(&key, title, desc), slider)
}

fn sdr_eotf_row(look: &KylverLook, name: &str, current: SdrEotfMode) -> El {
    let custom_g = match current {
        SdrEotfMode::Custom { gamma } => gamma,
        _ => 2.2,
    };
    let choices: Vec<OwnedSegmentChoice> = [
        ("sRGB", SdrEotfMode::SrgbPiecewise),
        ("2.2", SdrEotfMode::Gamma22),
        ("2.4", SdrEotfMode::Gamma24),
        ("Custom", SdrEotfMode::Custom { gamma: custom_g }),
    ]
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
    option_row(
        look,
        RowSpec::new(
            &format!("hdr-eotf-{name}"),
            "SDR curve (EOTF)",
            "Decode curve applied to SDR content (Gamma 2.2 recommended on OLED panels).",
        ),
        segmented_toggles_owned(look, &format!("hdr-eotf-{name}"), choices),
    )
}

fn sdr_gamut_row(look: &KylverLook, name: &str, current: SdrGamutMapping) -> El {
    segment_sdr_row(
        look,
        name,
        "hdr-gamut",
        "Gamut mapping",
        "Target color gamut expansion when converting SDR Rec.709 into BT.2020.",
        &[
            ("Rec.709", SdrGamutMapping::AccurateRec709),
            ("P3", SdrGamutMapping::ExpandedP3),
            ("Vivid", SdrGamutMapping::VividBt2020),
        ],
        current,
        |mode| SdrToHdrPatch {
            gamut_mapping: Some(mode),
            ..SdrToHdrPatch::default()
        },
    )
}

fn sdr_itm_row(look: &KylverLook, name: &str, current: InverseToneMapMode) -> El {
    segment_sdr_row(
        look,
        name,
        "hdr-itm",
        "Inverse tone mapping",
        "Expand bright SDR highlights above diffuse white.",
        &[
            ("Off", InverseToneMapMode::Off),
            ("Rollout", InverseToneMapMode::HighlightRollout),
            ("AutoHDR", InverseToneMapMode::AutoHdr),
        ],
        current,
        |mode| SdrToHdrPatch {
            inverse_tone_map: Some(mode),
            ..SdrToHdrPatch::default()
        },
    )
}

fn hdr_tonemap_row(look: &KylverLook, name: &str, current: ToneMapOperator) -> El {
    let options = [
        ("Passthrough", ToneMapOperator::Passthrough),
        ("BT.2390", ToneMapOperator::Bt2390Eetf),
        ("Spline", ToneMapOperator::SplineRolloff),
        ("Hard Clip", ToneMapOperator::HardClip),
    ];
    let choices: Vec<OwnedSegmentChoice> = options
        .into_iter()
        .map(|(label, op)| {
            let conn = name.to_owned();
            (
                label.to_owned(),
                current == op,
                Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                    s.update_hdr_output(
                        &conn,
                        OutputHdrPatch {
                            hdr_defaults: Some(HdrContentPatch {
                                tone_map: Some(op),
                                ..HdrContentPatch::default()
                            }),
                            ..OutputHdrPatch::default()
                        },
                    );
                }) as PickHandler,
            )
        })
        .collect();
    option_row(
        look,
        RowSpec::new(
            &format!("hdr-tonemap-{name}"),
            "Tone mapping",
            "Highlight compression operator applied to native HDR surfaces.",
        ),
        segmented_toggles_owned(look, &format!("hdr-tonemap-{name}"), choices),
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "generic segmented SDR row helper removes duplicate toggle boilerplate"
)]
fn segment_sdr_row<T: Copy + PartialEq + 'static>(
    look: &KylverLook,
    name: &str,
    prefix: &str,
    title: &str,
    desc: &str,
    options: &[(&str, T)],
    current: T,
    make_patch: impl Fn(T) -> SdrToHdrPatch + Copy + 'static,
) -> El {
    let choices: Vec<OwnedSegmentChoice> = options
        .iter()
        .map(|&(label, mode)| {
            let conn = name.to_owned();
            (
                label.to_owned(),
                current == mode,
                Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                    s.update_hdr_output(
                        &conn,
                        OutputHdrPatch {
                            sdr_defaults: Some(make_patch(mode)),
                            ..OutputHdrPatch::default()
                        },
                    );
                }) as PickHandler,
            )
        })
        .collect();
    option_row(
        look,
        RowSpec::new(&format!("{prefix}-{name}"), title, desc),
        segmented_toggles_owned(look, &format!("{prefix}-{name}"), choices),
    )
}
