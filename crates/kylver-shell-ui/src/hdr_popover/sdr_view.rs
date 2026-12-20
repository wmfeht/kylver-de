// SPDX-License-Identifier: MIT

//! SDR -> HDR mapping controls for [`super::HdrPopoverSurface`].

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, SegmentOption};
use kylver_tokens::hdr::{
    InverseToneMapMode, MAX_BLACK_LEVEL_OFFSET, MAX_CUSTOM_GAMMA, MAX_ROLLOFF_KNEE, MAX_SATURATION,
    MAX_SDR_CONTRAST, MAX_SDR_WHITE_NITS, MIN_BLACK_LEVEL_OFFSET, MIN_CUSTOM_GAMMA,
    MIN_ROLLOFF_KNEE, MIN_SATURATION, MIN_SDR_CONTRAST, MIN_SDR_WHITE_NITS, SdrEotfMode,
    SdrGamutMapping,
};
use rune::{El, col};

use super::adjust::{GAMUTS, ITM_MODES, eotf_index};
use super::controls::{SegmentRowSpec, SliderRowSpec, segment_row, slider_row};
use super::state::{HdrControlRow, HdrPopoverState};
use super::view::lerp;

const EOTF_OPTS: [SegmentOption<'static>; 4] = [
    SegmentOption {
        id: "srgb",
        label: "sRGB",
        disabled: false,
    },
    SegmentOption {
        id: "g22",
        label: "2.2",
        disabled: false,
    },
    SegmentOption {
        id: "g24",
        label: "2.4",
        disabled: false,
    },
    SegmentOption {
        id: "custom",
        label: "Custom",
        disabled: false,
    },
];

const GAMUT_OPTS: [SegmentOption<'static>; 3] = [
    SegmentOption {
        id: "rec709",
        label: "Rec.709",
        disabled: false,
    },
    SegmentOption {
        id: "p3",
        label: "P3",
        disabled: false,
    },
    SegmentOption {
        id: "vivid",
        label: "Vivid",
        disabled: false,
    },
];

const ITM_OPTS: [SegmentOption<'static>; 3] = [
    SegmentOption {
        id: "off",
        label: "Off",
        disabled: false,
    },
    SegmentOption {
        id: "rollout",
        label: "Rollout",
        disabled: false,
    },
    SegmentOption {
        id: "autohdr",
        label: "AutoHDR",
        disabled: false,
    },
];

pub(super) fn sdr_to_hdr_controls(
    state: &HdrPopoverState,
    look: &KylverLook,
    style: PanelStyle,
) -> El {
    let sdr = state.snapshot.resolved_window.sdr;
    let gamut_idx = GAMUTS
        .iter()
        .position(|&g| g == sdr.gamut_mapping)
        .unwrap_or(0);
    let itm_idx = ITM_MODES
        .iter()
        .position(|&m| m == sdr.inverse_tone_map)
        .unwrap_or(0);

    let mut body = col()
        .key("hdr-sdr-controls")
        .w_full()
        .gap(5.0)
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-white-nits",
                label: "SDR White Level",
                value_label: &format!("{:.0} nit", sdr.sdr_white_nits),
                row_id: HdrControlRow::SdrWhiteNits,
                value: f64::from(sdr.sdr_white_nits),
                min: f64::from(MIN_SDR_WHITE_NITS),
                max: f64::from(MAX_SDR_WHITE_NITS),
                step: Some(5.0),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_white(lerp(norm, MIN_SDR_WHITE_NITS, MAX_SDR_WHITE_NITS)),
        ))
        .child(segment_row(
            state,
            SegmentRowSpec {
                key: "sdr-eotf",
                label: "SDR Curve (EOTF)",
                row_id: HdrControlRow::SdrEotf,
                options: &EOTF_OPTS,
                selected: eotf_index(sdr.eotf),
            },
            look,
            style,
            |s, idx| {
                let mode = match idx {
                    0 => SdrEotfMode::SrgbPiecewise,
                    1 => SdrEotfMode::Gamma22,
                    2 => SdrEotfMode::Gamma24,
                    _ => SdrEotfMode::Custom { gamma: 2.2 },
                };
                s.set_sdr_eotf(mode);
            },
        ));

    if let SdrEotfMode::Custom { gamma } = sdr.eotf {
        body = body.child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-custom-gamma",
                label: "Custom Gamma",
                value_label: &format!("{gamma:.2}"),
                row_id: HdrControlRow::SdrCustomGamma,
                value: f64::from(gamma),
                min: f64::from(MIN_CUSTOM_GAMMA),
                max: f64::from(MAX_CUSTOM_GAMMA),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| {
                s.set_sdr_eotf(SdrEotfMode::Custom {
                    gamma: lerp(norm, MIN_CUSTOM_GAMMA, MAX_CUSTOM_GAMMA),
                });
            },
        ));
    }

    body = body
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-contrast",
                label: "Contrast",
                value_label: &format!("{:.2}×", sdr.contrast),
                row_id: HdrControlRow::SdrContrast,
                value: f64::from(sdr.contrast),
                min: f64::from(MIN_SDR_CONTRAST),
                max: f64::from(MAX_SDR_CONTRAST),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_contrast(lerp(norm, MIN_SDR_CONTRAST, MAX_SDR_CONTRAST)),
        ))
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-black-level",
                label: "Black Level",
                value_label: &format!("{:+.3}", sdr.black_level_offset),
                row_id: HdrControlRow::SdrBlackLevel,
                value: f64::from(sdr.black_level_offset),
                min: f64::from(MIN_BLACK_LEVEL_OFFSET),
                max: f64::from(MAX_BLACK_LEVEL_OFFSET),
                step: Some(0.001),
            },
            look,
            style,
            |s, norm, _tx| {
                s.set_sdr_black_level(lerp(norm, MIN_BLACK_LEVEL_OFFSET, MAX_BLACK_LEVEL_OFFSET));
            },
        ))
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-saturation",
                label: "Saturation",
                value_label: &format!("{:.2}×", sdr.saturation),
                row_id: HdrControlRow::SdrSaturation,
                value: f64::from(sdr.saturation),
                min: f64::from(MIN_SATURATION),
                max: f64::from(MAX_SATURATION),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_saturation(lerp(norm, MIN_SATURATION, MAX_SATURATION)),
        ))
        .child(segment_row(
            state,
            SegmentRowSpec {
                key: "sdr-gamut",
                label: "Gamut Mapping",
                row_id: HdrControlRow::GamutMapping,
                options: &GAMUT_OPTS,
                selected: gamut_idx,
            },
            look,
            style,
            |s, idx| s.set_sdr_gamut(GAMUTS[idx.min(GAMUTS.len() - 1)]),
        ));

    if sdr.gamut_mapping != SdrGamutMapping::AccurateRec709 {
        body = body.child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-gamut-expansion",
                label: "Gamut Expansion",
                value_label: &format!("{:.0}%", sdr.gamut_expansion * 100.0),
                row_id: HdrControlRow::GamutExpansion,
                value: f64::from(sdr.gamut_expansion),
                min: 0.0,
                max: 1.0,
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_gamut_expansion(norm.clamp(0.0, 1.0)),
        ));
    }

    body = body.child(segment_row(
        state,
        SegmentRowSpec {
            key: "sdr-itm",
            label: "Highlight Boost",
            row_id: HdrControlRow::InverseToneMap,
            options: &ITM_OPTS,
            selected: itm_idx,
        },
        look,
        style,
        |s, idx| s.set_sdr_itm(ITM_MODES[idx.min(ITM_MODES.len() - 1)]),
    ));

    if sdr.inverse_tone_map != InverseToneMapMode::Off {
        body = body
            .child(slider_row(
                state,
                SliderRowSpec {
                    key: "sdr-itm-peak",
                    label: "Peak / Knee",
                    value_label: &format!(
                        "{:.0} nit · {:.0}%",
                        sdr.itm_peak_nits,
                        sdr.itm_knee * 100.0
                    ),
                    row_id: HdrControlRow::ItmPeakNits,
                    value: f64::from(sdr.itm_peak_nits),
                    min: f64::from(sdr.sdr_white_nits),
                    max: 2000.0,
                    step: Some(10.0),
                },
                look,
                style,
                |s, norm, _tx| {
                    let min = s.snapshot.resolved_window.sdr.sdr_white_nits;
                    s.set_sdr_itm_peak(lerp(norm, min, 2000.0));
                },
            ))
            .child(slider_row(
                state,
                SliderRowSpec {
                    key: "sdr-itm-knee",
                    label: "Highlight Knee",
                    value_label: &format!("{:.0}%", sdr.itm_knee * 100.0),
                    row_id: HdrControlRow::ItmKnee,
                    value: f64::from(sdr.itm_knee),
                    min: f64::from(MIN_ROLLOFF_KNEE),
                    max: f64::from(MAX_ROLLOFF_KNEE),
                    step: Some(0.01),
                },
                look,
                style,
                |s, norm, _tx| s.set_sdr_itm_knee(lerp(norm, MIN_ROLLOFF_KNEE, MAX_ROLLOFF_KNEE)),
            ));
    }
    if sdr.inverse_tone_map == InverseToneMapMode::AutoHdr {
        body = body.child(slider_row(
            state,
            SliderRowSpec {
                key: "sdr-itm-strength",
                label: "AutoHDR Strength",
                value_label: &format!("{:.0}%", sdr.itm_strength * 100.0),
                row_id: HdrControlRow::ItmStrength,
                value: f64::from(sdr.itm_strength),
                min: 0.0,
                max: 1.0,
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_sdr_itm_strength(norm.clamp(0.0, 1.0)),
        ));
    }
    body
}
