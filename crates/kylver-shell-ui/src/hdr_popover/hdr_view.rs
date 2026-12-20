// SPDX-License-Identifier: MIT

//! Native HDR content controls and collapsible Advanced section for [`super::HdrPopoverSurface`].

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, SegmentOption, resolve_panel_radius, scale_text_style};
use kylver_tokens::hdr::{
    ClearableF32, MAX_BLACK_LEVEL_OFFSET, MAX_EXPOSURE_EV, MAX_HDR_PEAK_NITS, MAX_MIDTONE_GAMMA,
    MAX_ROLLOFF_KNEE, MAX_SATURATION, MIN_BLACK_LEVEL_OFFSET, MIN_EXPOSURE_EV, MIN_HDR_PEAK_NITS,
    MIN_MIDTONE_GAMMA, MIN_ROLLOFF_KNEE, MIN_SATURATION, ToneMapOperator,
};
use rune::{Cursor, El, col, row, text};

use super::adjust::{COLOR_OVERRIDES, TONE_MAPS};
use super::controls::{SegmentRowSpec, SliderRowSpec, segment_row, slider_row};
use super::state::{HdrControlRow, HdrPopoverState};
use super::view::lerp;

const TONE_MAP_OPTS: [SegmentOption<'static>; 4] = [
    SegmentOption {
        id: "pass",
        label: "Pass",
        disabled: false,
    },
    SegmentOption {
        id: "bt2390",
        label: "BT.2390",
        disabled: false,
    },
    SegmentOption {
        id: "spline",
        label: "Spline",
        disabled: false,
    },
    SegmentOption {
        id: "clip",
        label: "Clip",
        disabled: false,
    },
];

const COLOR_OVERRIDE_OPTS: [SegmentOption<'static>; 4] = [
    SegmentOption {
        id: "auto",
        label: "Auto",
        disabled: false,
    },
    SegmentOption {
        id: "sdr",
        label: "SDR",
        disabled: false,
    },
    SegmentOption {
        id: "pq",
        label: "PQ",
        disabled: false,
    },
    SegmentOption {
        id: "scrgb",
        label: "scRGB",
        disabled: false,
    },
];

pub(super) fn native_hdr_controls(
    state: &HdrPopoverState,
    look: &KylverLook,
    style: PanelStyle,
) -> El {
    let hdr = state.snapshot.resolved_window.hdr;
    let auto_peak = state.snapshot.output_calibration.effective_peak_nits;
    let peak_val = hdr.target_peak_nits.as_option().unwrap_or(auto_peak);
    let peak_label = match hdr.target_peak_nits {
        ClearableF32::Auto => format!("{auto_peak:.0} nit (Auto)"),
        ClearableF32::Value(v) => format!("{v:.0} nit"),
    };
    let tm_idx = TONE_MAPS
        .iter()
        .position(|&m| m == hdr.tone_map)
        .unwrap_or(1);

    let mut body = col()
        .key("hdr-native-controls")
        .w_full()
        .gap(5.0)
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-exposure-ev",
                label: "Exposure Trim",
                value_label: &format!("{:+.2} EV", hdr.exposure_ev),
                row_id: HdrControlRow::ExposureEv,
                value: f64::from(hdr.exposure_ev),
                min: f64::from(MIN_EXPOSURE_EV),
                max: f64::from(MAX_EXPOSURE_EV),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| s.set_hdr_exposure(lerp(norm, MIN_EXPOSURE_EV, MAX_EXPOSURE_EV)),
        ))
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-target-peak",
                label: "Target Peak",
                value_label: &peak_label,
                row_id: HdrControlRow::TargetPeakNits,
                value: f64::from(peak_val),
                min: f64::from(MIN_HDR_PEAK_NITS),
                max: f64::from(MAX_HDR_PEAK_NITS),
                step: Some(50.0),
            },
            look,
            style,
            |s, norm, _tx| {
                s.set_hdr_target_peak(ClearableF32::Value(lerp(
                    norm,
                    MIN_HDR_PEAK_NITS,
                    MAX_HDR_PEAK_NITS,
                )));
            },
        ))
        .child(segment_row(
            state,
            SegmentRowSpec {
                key: "hdr-tone-map",
                label: "Tone Mapping",
                row_id: HdrControlRow::ToneMap,
                options: &TONE_MAP_OPTS,
                selected: tm_idx,
            },
            look,
            style,
            |s, idx| s.set_hdr_tone_map(TONE_MAPS[idx.min(TONE_MAPS.len() - 1)]),
        ));

    if hdr.tone_map == ToneMapOperator::SplineRolloff {
        body = body.child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-rolloff-knee",
                label: "Rolloff Knee",
                value_label: &format!("{:.0}%", hdr.rolloff_knee * 100.0),
                row_id: HdrControlRow::RolloffKnee,
                value: f64::from(hdr.rolloff_knee),
                min: f64::from(MIN_ROLLOFF_KNEE),
                max: f64::from(MAX_ROLLOFF_KNEE),
                step: Some(0.01),
            },
            look,
            style,
            |s, norm, _tx| s.set_hdr_rolloff_knee(lerp(norm, MIN_ROLLOFF_KNEE, MAX_ROLLOFF_KNEE)),
        ));
    }

    body.child(slider_row(
        state,
        SliderRowSpec {
            key: "hdr-midtone-gamma",
            label: "Midtone Gamma",
            value_label: &format!("{:.2}", hdr.midtone_gamma),
            row_id: HdrControlRow::MidtoneGamma,
            value: f64::from(hdr.midtone_gamma),
            min: f64::from(MIN_MIDTONE_GAMMA),
            max: f64::from(MAX_MIDTONE_GAMMA),
            step: Some(0.02),
        },
        look,
        style,
        |s, norm, _tx| s.set_hdr_midtone_gamma(lerp(norm, MIN_MIDTONE_GAMMA, MAX_MIDTONE_GAMMA)),
    ))
    .child(slider_row(
        state,
        SliderRowSpec {
            key: "hdr-black-floor",
            label: "Black Floor Trim",
            value_label: &format!("{:+.3}", hdr.black_level_offset),
            row_id: HdrControlRow::HdrBlackLevel,
            value: f64::from(hdr.black_level_offset),
            min: f64::from(MIN_BLACK_LEVEL_OFFSET),
            max: f64::from(MAX_BLACK_LEVEL_OFFSET),
            step: Some(0.001),
        },
        look,
        style,
        |s, norm, _tx| {
            s.set_hdr_black_level(lerp(norm, MIN_BLACK_LEVEL_OFFSET, MAX_BLACK_LEVEL_OFFSET));
        },
    ))
    .child(slider_row(
        state,
        SliderRowSpec {
            key: "hdr-saturation",
            label: "Color Saturation",
            value_label: &format!("{:.2}×", hdr.saturation),
            row_id: HdrControlRow::HdrSaturation,
            value: f64::from(hdr.saturation),
            min: f64::from(MIN_SATURATION),
            max: f64::from(MAX_SATURATION),
            step: Some(0.05),
        },
        look,
        style,
        |s, norm, _tx| s.set_hdr_saturation(lerp(norm, MIN_SATURATION, MAX_SATURATION)),
    ))
    .child(advanced_section(state, look, style))
}

fn advanced_section(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let hdr = state.snapshot.resolved_window.hdr;
    let focused = state.focused_row == Some(HdrControlRow::AdvancedToggle);
    let icon = if state.advanced_expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    let mut toggle = row()
        .key("hdr-advanced-toggle")
        .role("button")
        .label("Toggle Advanced HDR Controls")
        .w_full()
        .h(24.0)
        .px(4.0)
        .gap(5.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .hover_fill(c.hover)
        .cursor(Cursor::Pointer)
        .on_press(HdrPopoverState::toggle_advanced)
        .child(icon_el(icon, 13.0, c.text_muted))
        .child(
            text("Advanced (Source MaxCLL · Color Override)")
                .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                .color(if focused { c.text_strong } else { c.text_muted }),
        );
    if focused {
        toggle = toggle
            .fill(kit.alpha(c.bg_accent, 0.08))
            .border(1.0, kit.alpha(c.bg_accent, 0.45));
    }

    let mut sec = col()
        .key("hdr-advanced-section")
        .w_full()
        .gap(4.0)
        .child(toggle);
    if state.advanced_expanded {
        let src_val = hdr.source_max_nits_override.as_option().unwrap_or(1000.0);
        let src_label = match hdr.source_max_nits_override {
            ClearableF32::Auto => "Auto".to_owned(),
            ClearableF32::Value(v) => format!("{v:.0} nit"),
        };
        let co_idx = COLOR_OVERRIDES
            .iter()
            .position(|&m| m == hdr.color_override)
            .unwrap_or(0);
        sec = sec
            .child(slider_row(
                state,
                SliderRowSpec {
                    key: "hdr-source-max-nits",
                    label: "Source MaxCLL Override",
                    value_label: &src_label,
                    row_id: HdrControlRow::SourceMaxNitsOverride,
                    value: f64::from(src_val),
                    min: f64::from(MIN_HDR_PEAK_NITS),
                    max: f64::from(MAX_HDR_PEAK_NITS),
                    step: Some(50.0),
                },
                look,
                style,
                |s, norm, _tx| {
                    s.set_hdr_source_max(ClearableF32::Value(lerp(
                        norm,
                        MIN_HDR_PEAK_NITS,
                        MAX_HDR_PEAK_NITS,
                    )));
                },
            ))
            .child(segment_row(
                state,
                SegmentRowSpec {
                    key: "hdr-color-override",
                    label: "Color Override",
                    row_id: HdrControlRow::ColorOverride,
                    options: &COLOR_OVERRIDE_OPTS,
                    selected: co_idx,
                },
                look,
                style,
                |s, idx| {
                    s.set_hdr_color_override(COLOR_OVERRIDES[idx.min(COLOR_OVERRIDES.len() - 1)]);
                },
            ));
    }
    sec
}
