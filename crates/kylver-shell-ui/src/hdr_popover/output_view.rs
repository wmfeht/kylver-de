// SPDX-License-Identifier: MIT

//! Display Output tab view builder for [`super::HdrPopoverSurface`].

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, SegmentOption};
use kylver_tokens::hdr::{
    ClearableF32, HdrMetadataMode, MAX_DESKTOP_SDR_WHITE_NITS, MAX_DISPLAY_MIN_NITS,
    MAX_GLOBAL_HDR_SCALE, MAX_HDR_PEAK_NITS, MAX_MAX_FALL_NITS, MIN_DESKTOP_SDR_WHITE_NITS,
    MIN_DISPLAY_MIN_NITS, MIN_GLOBAL_HDR_SCALE, MIN_MAX_FALL_NITS,
};
use rune::{El, col};

use super::adjust::{METADATA_MODES, OUTPUT_BPCS};
use super::controls::{
    SegmentRowSpec, SliderRowSpec, ToggleRowSpec, focusable_toggle_row, segment_row, slider_row,
};
use super::state::{HdrControlRow, HdrPopoverState};
use super::view::lerp;

const META_OPTS: [SegmentOption<'static>; 2] = [
    SegmentOption {
        id: "auto-edid",
        label: "Auto EDID",
        disabled: false,
    },
    SegmentOption {
        id: "manual",
        label: "Manual",
        disabled: false,
    },
];

const BPC_OPTS: [SegmentOption<'static>; 3] = [
    SegmentOption {
        id: "auto",
        label: "Auto",
        disabled: false,
    },
    SegmentOption {
        id: "bpc10",
        label: "10-bit",
        disabled: false,
    },
    SegmentOption {
        id: "bpc12",
        label: "12-bit",
        disabled: false,
    },
];

pub(super) fn output_tab(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let mut body = col().key("hdr-output-tab").w_full().gap(5.0);
    for row_id in state.visible_rows() {
        if let Some(item) = output_row(state, row_id, look, style) {
            body = body.child(item);
        }
    }
    body
}

fn output_row(
    state: &HdrPopoverState,
    row_id: HdrControlRow,
    look: &KylverLook,
    style: PanelStyle,
) -> Option<El> {
    match row_id {
        HdrControlRow::OutputHdrEnabled
        | HdrControlRow::LinkDesktopWhite
        | HdrControlRow::ForceHdrCapable => output_toggle_row(state, row_id, look, style),
        HdrControlRow::OutputDimmer => Some(output_dimmer_row(state, look, style)),
        HdrControlRow::DesktopWhite => Some(output_desktop_white_row(state, look, style)),
        HdrControlRow::PeakLuminance
        | HdrControlRow::MaxFall
        | HdrControlRow::MinLuminance
        | HdrControlRow::OutputPeakCap => output_calibration_row(state, row_id, look, style),
        HdrControlRow::MetadataMode | HdrControlRow::OutputBpc => {
            output_segment_row(state, row_id, look, style)
        }
        _ => None,
    }
}

fn output_toggle_row(
    state: &HdrPopoverState,
    row_id: HdrControlRow,
    look: &KylverLook,
    style: PanelStyle,
) -> Option<El> {
    let cfg = &state.snapshot.output_config;
    match row_id {
        HdrControlRow::OutputHdrEnabled => {
            let hdr_capable = state.snapshot.output_hdr_capable || cfg.force_hdr_capable;
            Some(focusable_toggle_row(
                state,
                ToggleRowSpec {
                    key: "hdr-output-enabled",
                    label: "High Dynamic Range (HDR)",
                    row_id,
                    checked: state.snapshot.output_hdr_enabled,
                    disabled: !hdr_capable,
                },
                look,
                style,
                |s| s.toggle_output_hdr(!s.snapshot.output_hdr_enabled),
            ))
        }
        HdrControlRow::LinkDesktopWhite => Some(focusable_toggle_row(
            state,
            ToggleRowSpec {
                key: "hdr-link-desktop",
                label: "Link Desktop White to SDR Default",
                row_id,
                checked: cfg.link_desktop_to_sdr_default,
                disabled: false,
            },
            look,
            style,
            HdrPopoverState::toggle_link_desktop_white,
        )),
        HdrControlRow::ForceHdrCapable => Some(focusable_toggle_row(
            state,
            ToggleRowSpec {
                key: "hdr-force-capable",
                label: "Allow Unverified HDR",
                row_id,
                checked: cfg.force_hdr_capable,
                disabled: false,
            },
            look,
            style,
            HdrPopoverState::toggle_force_hdr_capable,
        )),
        _ => None,
    }
}

fn output_dimmer_row(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let scale = state.snapshot.output_config.global_hdr_luminance_scale;
    slider_row(
        state,
        SliderRowSpec {
            key: "hdr-output-dimmer",
            label: "Output Dimmer",
            value_label: &format!("{:.0}%", scale * 100.0),
            row_id: HdrControlRow::OutputDimmer,
            value: f64::from(scale),
            min: f64::from(MIN_GLOBAL_HDR_SCALE),
            max: f64::from(MAX_GLOBAL_HDR_SCALE),
            step: Some(0.05),
        },
        look,
        style,
        |s, norm, _tx| {
            s.set_output_dimmer(lerp(norm, MIN_GLOBAL_HDR_SCALE, MAX_GLOBAL_HDR_SCALE));
        },
    )
}

fn output_desktop_white_row(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let white = state.snapshot.output_config.desktop_sdr_white_nits;
    slider_row(
        state,
        SliderRowSpec {
            key: "hdr-desktop-white",
            label: "Desktop Chrome White",
            value_label: &format!("{white:.0} nit"),
            row_id: HdrControlRow::DesktopWhite,
            value: f64::from(white),
            min: f64::from(MIN_DESKTOP_SDR_WHITE_NITS),
            max: f64::from(MAX_DESKTOP_SDR_WHITE_NITS),
            step: Some(10.0),
        },
        look,
        style,
        |s, norm, _tx| {
            s.set_output_desktop_white(lerp(
                norm,
                MIN_DESKTOP_SDR_WHITE_NITS,
                MAX_DESKTOP_SDR_WHITE_NITS,
            ));
        },
    )
}

struct CalRowDesc {
    key: &'static str,
    label: &'static str,
    row_id: HdrControlRow,
    min: f32,
    max: f32,
    step: f64,
    setter: fn(&mut HdrPopoverState, ClearableF32),
}

struct ClearableSliderSpec {
    desc: CalRowDesc,
    value: ClearableF32,
    fallback: f32,
    auto_label: String,
    value_label: String,
}

impl ClearableSliderSpec {
    fn from_desc(desc: CalRowDesc, value: ClearableF32, fallback: f32, auto_label: String) -> Self {
        let current = value.as_option().unwrap_or(fallback);
        let value_label = if desc.step < 0.1 {
            format!("{current:.4} nit")
        } else {
            format!("{current:.0} nit")
        };
        Self {
            desc,
            value,
            fallback,
            auto_label,
            value_label,
        }
    }
}

fn clearable_slider_row(
    state: &HdrPopoverState,
    spec: ClearableSliderSpec,
    look: &KylverLook,
    style: PanelStyle,
) -> El {
    let label = match spec.value {
        ClearableF32::Auto => spec.auto_label,
        ClearableF32::Value(_) => spec.value_label,
    };
    let (min, max, setter) = (spec.desc.min, spec.desc.max, spec.desc.setter);
    slider_row(
        state,
        SliderRowSpec {
            key: spec.desc.key,
            label: spec.desc.label,
            value_label: &label,
            row_id: spec.desc.row_id,
            value: f64::from(spec.value.as_option().unwrap_or(spec.fallback)),
            min: f64::from(min),
            max: f64::from(max),
            step: Some(spec.desc.step),
        },
        look,
        style,
        move |s, norm, _tx| setter(s, ClearableF32::Value(lerp(norm, min, max))),
    )
}

const PEAK_DESC: CalRowDesc = CalRowDesc {
    key: "hdr-cal-peak",
    label: "Peak Luminance",
    row_id: HdrControlRow::PeakLuminance,
    min: 200.0,
    max: MAX_HDR_PEAK_NITS,
    step: 50.0,
    setter: HdrPopoverState::set_output_peak,
};
const MAX_FALL_DESC: CalRowDesc = CalRowDesc {
    key: "hdr-cal-maxfall",
    label: "Sustained MaxFALL",
    row_id: HdrControlRow::MaxFall,
    min: MIN_MAX_FALL_NITS,
    max: MAX_MAX_FALL_NITS,
    step: 25.0,
    setter: HdrPopoverState::set_output_max_fall,
};
const MIN_LUM_DESC: CalRowDesc = CalRowDesc {
    key: "hdr-cal-min",
    label: "Black Floor",
    row_id: HdrControlRow::MinLuminance,
    min: MIN_DISPLAY_MIN_NITS,
    max: MAX_DISPLAY_MIN_NITS,
    step: 0.01,
    setter: HdrPopoverState::set_output_min_nits,
};
const PEAK_CAP_DESC: CalRowDesc = CalRowDesc {
    key: "hdr-output-peak-cap",
    label: "Peak Ceiling Cap",
    row_id: HdrControlRow::OutputPeakCap,
    min: 150.0,
    max: MAX_HDR_PEAK_NITS,
    step: 50.0,
    setter: HdrPopoverState::set_output_peak_cap,
};

fn output_calibration_spec(
    state: &HdrPopoverState,
    row_id: HdrControlRow,
) -> Option<ClearableSliderSpec> {
    let cfg = &state.snapshot.output_config;
    let cal = state.snapshot.output_calibration;
    let spec = match row_id {
        HdrControlRow::PeakLuminance => ClearableSliderSpec::from_desc(
            PEAK_DESC,
            cfg.peak_luminance_nits,
            cal.peak_luminance_nits,
            format!("{:.0} nit (EDID)", cal.peak_luminance_nits),
        ),
        HdrControlRow::MaxFall => ClearableSliderSpec::from_desc(
            MAX_FALL_DESC,
            cfg.max_frame_avg_luminance_nits,
            cal.max_frame_avg_luminance_nits,
            format!("{:.0} nit (EDID)", cal.max_frame_avg_luminance_nits),
        ),
        HdrControlRow::MinLuminance => ClearableSliderSpec::from_desc(
            MIN_LUM_DESC,
            cfg.min_luminance_nits,
            cal.min_luminance_nits,
            format!("{:.4} nit (EDID)", cal.min_luminance_nits),
        ),
        HdrControlRow::OutputPeakCap => ClearableSliderSpec::from_desc(
            PEAK_CAP_DESC,
            cfg.output_max_nits_clamp,
            cal.peak_luminance_nits,
            "Off".to_owned(),
        ),
        _ => return None,
    };
    Some(spec)
}

fn output_calibration_row(
    state: &HdrPopoverState,
    row_id: HdrControlRow,
    look: &KylverLook,
    style: PanelStyle,
) -> Option<El> {
    let spec = output_calibration_spec(state, row_id)?;
    Some(clearable_slider_row(state, spec, look, style))
}

fn output_segment_row(
    state: &HdrPopoverState,
    row_id: HdrControlRow,
    look: &KylverLook,
    style: PanelStyle,
) -> Option<El> {
    let cfg = &state.snapshot.output_config;
    match row_id {
        HdrControlRow::MetadataMode => {
            let meta_idx = usize::from(cfg.hdr_metadata_mode == HdrMetadataMode::Manual);
            Some(segment_row(
                state,
                SegmentRowSpec {
                    key: "hdr-metadata-mode",
                    label: "HDR Metadata",
                    row_id,
                    options: &META_OPTS,
                    selected: meta_idx,
                },
                look,
                style,
                |s, idx| {
                    s.set_output_metadata_mode(METADATA_MODES[idx.min(METADATA_MODES.len() - 1)]);
                },
            ))
        }
        HdrControlRow::OutputBpc => {
            let bpc_idx = OUTPUT_BPCS
                .iter()
                .position(|&b| b == cfg.output_bpc)
                .unwrap_or(0);
            Some(segment_row(
                state,
                SegmentRowSpec {
                    key: "hdr-output-bpc",
                    label: "Bit Depth",
                    row_id,
                    options: &BPC_OPTS,
                    selected: bpc_idx,
                },
                look,
                style,
                |s, idx| s.set_output_bpc(OUTPUT_BPCS[idx.min(OUTPUT_BPCS.len() - 1)]),
            ))
        }
        _ => None,
    }
}
