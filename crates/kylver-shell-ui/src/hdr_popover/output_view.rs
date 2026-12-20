//! Display Output tab view builder for [`super::HdrPopoverSurface`].

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, SegmentOption, toggle_switch_styled};
use kylver_tokens::hdr::{
    ClearableF32, HdrMetadataMode, MAX_DESKTOP_SDR_WHITE_NITS, MAX_DISPLAY_MIN_NITS,
    MAX_GLOBAL_HDR_SCALE, MAX_HDR_PEAK_NITS, MAX_MAX_FALL_NITS, MIN_DESKTOP_SDR_WHITE_NITS,
    MIN_DISPLAY_MIN_NITS, MIN_GLOBAL_HDR_SCALE, MIN_MAX_FALL_NITS, OutputHdrPatch,
};
use rune::{El, col};

use super::adjust::{METADATA_MODES, OUTPUT_BPCS};
use super::controls::{SegmentRowSpec, SliderRowSpec, segment_row, slider_row};
use super::state::{HdrControlRow, HdrPopoverState};
use super::view::lerp;

pub(super) fn output_tab(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let cfg = &state.snapshot.output_config;
    let cal = state.snapshot.output_calibration;
    let meta_opts = [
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
    let bpc_opts = [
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
    let meta_idx = usize::from(cfg.hdr_metadata_mode == HdrMetadataMode::Manual);
    let bpc_idx = OUTPUT_BPCS
        .iter()
        .position(|&b| b == cfg.output_bpc)
        .unwrap_or(0);
    let peak_label = match cfg.peak_luminance_nits {
        ClearableF32::Auto => format!("{:.0} nit (EDID)", cal.peak_luminance_nits),
        ClearableF32::Value(v) => format!("{v:.0} nit"),
    };
    let fall_label = match cfg.max_frame_avg_luminance_nits {
        ClearableF32::Auto => format!("{:.0} nit (EDID)", cal.max_frame_avg_luminance_nits),
        ClearableF32::Value(v) => format!("{v:.0} nit"),
    };
    let min_label = match cfg.min_luminance_nits {
        ClearableF32::Auto => format!("{:.4} nit (EDID)", cal.min_luminance_nits),
        ClearableF32::Value(v) => format!("{v:.4} nit"),
    };
    let cap_label = match cfg.output_max_nits_clamp {
        ClearableF32::Auto => "Off".to_owned(),
        ClearableF32::Value(v) => format!("{v:.0} nit"),
    };

    let mut body = col()
        .key("hdr-output-tab")
        .w_full()
        .gap(5.0)
        .child(toggle_switch_styled(
            "hdr-output-enabled",
            "High Dynamic Range (HDR)",
            state.snapshot.output_hdr_enabled,
            look,
            style,
            |s: &mut HdrPopoverState| s.toggle_output_hdr(!s.snapshot.output_hdr_enabled),
        ))
        .child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-output-dimmer",
                label: "Output Dimmer",
                value_label: &format!("{:.0}%", cfg.global_hdr_luminance_scale * 100.0),
                row_id: HdrControlRow::OutputDimmer,
                value: f64::from(cfg.global_hdr_luminance_scale),
                min: f64::from(MIN_GLOBAL_HDR_SCALE),
                max: f64::from(MAX_GLOBAL_HDR_SCALE),
                step: Some(0.05),
            },
            look,
            style,
            |s, norm, _tx| {
                s.set_output_dimmer(lerp(norm, MIN_GLOBAL_HDR_SCALE, MAX_GLOBAL_HDR_SCALE));
            },
        ))
        .child(toggle_switch_styled(
            "hdr-link-desktop",
            "Link Desktop White to SDR Default",
            cfg.link_desktop_to_sdr_default,
            look,
            style,
            |s: &mut HdrPopoverState| {
                let next = !s.snapshot.output_config.link_desktop_to_sdr_default;
                s.snapshot.output_config.link_desktop_to_sdr_default = next;
                s.measured_card_rect = None;
                s.emit_output_patch(OutputHdrPatch {
                    link_desktop_to_sdr_default: Some(next),
                    ..OutputHdrPatch::default()
                });
            },
        ));

    if !cfg.link_desktop_to_sdr_default {
        body = body.child(slider_row(
            state,
            SliderRowSpec {
                key: "hdr-desktop-white",
                label: "Desktop Chrome White",
                value_label: &format!("{:.0} nit", cfg.desktop_sdr_white_nits),
                row_id: HdrControlRow::DesktopWhite,
                value: f64::from(cfg.desktop_sdr_white_nits),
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
        ));
    }

    body.child(slider_row(
        state,
        SliderRowSpec {
            key: "hdr-cal-peak",
            label: "Peak Luminance",
            value_label: &peak_label,
            row_id: HdrControlRow::PeakLuminance,
            value: f64::from(
                cfg.peak_luminance_nits
                    .as_option()
                    .unwrap_or(cal.peak_luminance_nits),
            ),
            min: 200.0,
            max: f64::from(MAX_HDR_PEAK_NITS),
            step: Some(50.0),
        },
        look,
        style,
        |s, norm, _tx| s.set_output_peak(ClearableF32::Value(lerp(norm, 200.0, MAX_HDR_PEAK_NITS))),
    ))
    .child(slider_row(
        state,
        SliderRowSpec {
            key: "hdr-cal-maxfall",
            label: "Sustained MaxFALL",
            value_label: &fall_label,
            row_id: HdrControlRow::MaxFall,
            value: f64::from(
                cfg.max_frame_avg_luminance_nits
                    .as_option()
                    .unwrap_or(cal.max_frame_avg_luminance_nits),
            ),
            min: f64::from(MIN_MAX_FALL_NITS),
            max: f64::from(MAX_MAX_FALL_NITS),
            step: Some(25.0),
        },
        look,
        style,
        |s, norm, _tx| {
            s.set_output_max_fall(ClearableF32::Value(lerp(
                norm,
                MIN_MAX_FALL_NITS,
                MAX_MAX_FALL_NITS,
            )));
        },
    ))
    .child(slider_row(
        state,
        SliderRowSpec {
            key: "hdr-cal-min",
            label: "Black Floor",
            value_label: &min_label,
            row_id: HdrControlRow::MinLuminance,
            value: f64::from(
                cfg.min_luminance_nits
                    .as_option()
                    .unwrap_or(cal.min_luminance_nits),
            ),
            min: f64::from(MIN_DISPLAY_MIN_NITS),
            max: f64::from(MAX_DISPLAY_MIN_NITS),
            step: Some(0.01),
        },
        look,
        style,
        |s, norm, _tx| {
            s.set_output_min_nits(ClearableF32::Value(lerp(
                norm,
                MIN_DISPLAY_MIN_NITS,
                MAX_DISPLAY_MIN_NITS,
            )));
        },
    ))
    .child(slider_row(
        state,
        SliderRowSpec {
            key: "hdr-output-peak-cap",
            label: "Peak Ceiling Cap",
            value_label: &cap_label,
            row_id: HdrControlRow::OutputPeakCap,
            value: f64::from(
                cfg.output_max_nits_clamp
                    .as_option()
                    .unwrap_or(cal.peak_luminance_nits),
            ),
            min: 150.0,
            max: f64::from(MAX_HDR_PEAK_NITS),
            step: Some(50.0),
        },
        look,
        style,
        |s, norm, _tx| {
            s.set_output_peak_cap(ClearableF32::Value(lerp(norm, 150.0, MAX_HDR_PEAK_NITS)));
        },
    ))
    .child(segment_row(
        state,
        SegmentRowSpec {
            key: "hdr-metadata-mode",
            label: "HDR Metadata",
            row_id: HdrControlRow::MetadataMode,
            options: &meta_opts,
            selected: meta_idx,
        },
        look,
        style,
        |s, idx| {
            s.set_output_metadata_mode(METADATA_MODES[idx.min(METADATA_MODES.len() - 1)]);
        },
    ))
    .child(segment_row(
        state,
        SegmentRowSpec {
            key: "hdr-output-bpc",
            label: "Bit Depth",
            row_id: HdrControlRow::OutputBpc,
            options: &bpc_opts,
            selected: bpc_idx,
        },
        look,
        style,
        |s, idx| s.set_output_bpc(OUTPUT_BPCS[idx.min(OUTPUT_BPCS.len() - 1)]),
    ))
    .child(toggle_switch_styled(
        "hdr-force-capable",
        "Allow Unverified HDR",
        cfg.force_hdr_capable,
        look,
        style,
        |s: &mut HdrPopoverState| {
            let next = !s.snapshot.output_config.force_hdr_capable;
            s.snapshot.output_config.force_hdr_capable = next;
            s.emit_output_patch(OutputHdrPatch {
                force_hdr_capable: Some(next),
                ..OutputHdrPatch::default()
            });
        },
    ))
}
