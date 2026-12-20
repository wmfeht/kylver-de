// SPDX-License-Identifier: MIT

//! HDR Capture & Streaming configuration section on the Displays & Color page.

use std::rc::Rc;

use kylver_tokens::hdr::{
    CaptureHdrPatch, ClearableF32, MAX_DESKTOP_SDR_WHITE_NITS, MIN_DESKTOP_SDR_WHITE_NITS,
    RecordingColorMode, ScreenshotColorMode,
};
use rune::{El, Tx, row};

use crate::controls::{
    BadgeTone, OwnedSegmentChoice, PickHandler, Range, RowSpec, badge_pill, group_card,
    keyed_slider_control, option_row, segmented_toggles_owned, switch_control, switch_row,
};
use crate::state::SettingsState;

pub(super) fn capture_section(
    state: &SettingsState,
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    if !matches(
        "hdr capture screenshot streaming recording discord screencast both sdr only hdr only hdr10 auto tonemap white reverse",
    ) {
        return None;
    }
    let look = &state.look;
    let cap = &state.hdr.capture;

    let screenshot_choices: Vec<OwnedSegmentChoice> = [
        ("Both", ScreenshotColorMode::Both),
        ("SDR Only", ScreenshotColorMode::SdrOnly),
        ("HDR Only", ScreenshotColorMode::HdrOnly),
    ]
    .into_iter()
    .map(|(label, mode)| {
        (
            label.to_owned(),
            cap.screenshot_mode == mode,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.update_hdr_capture(CaptureHdrPatch {
                    screenshot_mode: Some(mode),
                    ..CaptureHdrPatch::default()
                });
            }) as PickHandler,
        )
    })
    .collect();

    let recording_choices: Vec<OwnedSegmentChoice> = [
        ("SDR", RecordingColorMode::Sdr),
        ("HDR10", RecordingColorMode::Hdr10),
        ("Auto", RecordingColorMode::Auto),
    ]
    .into_iter()
    .map(|(label, mode)| {
        (
            label.to_owned(),
            cap.recording_color_mode == mode,
            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                s.update_hdr_capture(CaptureHdrPatch {
                    recording_color_mode: Some(mode),
                    ..CaptureHdrPatch::default()
                });
            }) as PickHandler,
        )
    })
    .collect();

    let white_manual = matches!(cap.sdr_tonemap_white_nits, ClearableF32::Value(_));
    let white_val = cap
        .sdr_tonemap_white_nits
        .as_option()
        .map_or(203.0, f64::from);
    let white_toggle = switch_control(
        look,
        "hdr-capture-white-auto".to_owned(),
        "Custom stream SDR white",
        white_manual,
        false,
        |s, manual, _| {
            s.update_hdr_capture(CaptureHdrPatch {
                sdr_tonemap_white_nits: Some(if manual {
                    ClearableF32::Value(203.0)
                } else {
                    ClearableF32::Auto
                }),
                ..CaptureHdrPatch::default()
            });
        },
    );
    let white_control = if white_manual {
        let slider = keyed_slider_control(
            state,
            look,
            "hdr-capture-white".to_owned(),
            "SDR stream white".to_owned(),
            white_val,
            Range::new(
                f64::from(MIN_DESKTOP_SDR_WHITE_NITS),
                f64::from(MAX_DESKTOP_SDR_WHITE_NITS),
                1.0,
            )
            .page(20.0),
            " nit",
            |s, v, _| {
                s.update_hdr_capture(CaptureHdrPatch {
                    sdr_tonemap_white_nits: Some(ClearableF32::Value(v as f32)),
                    ..CaptureHdrPatch::default()
                });
            },
        );
        row()
            .gap(10.0)
            .items_center()
            .child(slider)
            .child(white_toggle)
    } else {
        row()
            .gap(10.0)
            .items_center()
            .child(badge_pill(look, "Auto", BadgeTone::Muted))
            .child(white_toggle)
    };

    group_card(
        look,
        vec![
            Some(option_row(
                look,
                RowSpec::new(
                    "hdr-capture-screenshots",
                    "HDR screenshots",
                    "Save dual 16-bit HDR PNG + 8-bit SDR PNG, SDR only, or HDR only.",
                ),
                segmented_toggles_owned(look, "hdr-capture-screenshots", screenshot_choices),
            )),
            Some(option_row(
                look,
                RowSpec::new(
                    "hdr-capture-recording",
                    "Recording color mode",
                    "Color encoding used by native compositor screen recordings.",
                ),
                segmented_toggles_owned(look, "hdr-capture-recording", recording_choices),
            )),
            Some(option_row(
                look,
                RowSpec::new(
                    "hdr-capture-white",
                    "SDR stream white",
                    "Reference white used when tone-mapping HDR captures to SDR (Auto or 80–600 nits).",
                ),
                white_control,
            )),
            Some(switch_row(
                look,
                RowSpec::new(
                    "hdr-capture-reverse-sdr",
                    "Reverse SDR \u{2192} HDR on window capture",
                    "Bypass SDR-to-HDR expansion when capturing an isolated SDR window. XDG Portal ScreenCast / Discord streams always receive scene-peak-aware BT.2390 SDR frames in v1, while direct Wayland ext-image-copy-capture-v1 / zwlr_screencopy_manager_v1 clients can request 10-bit/FP16 HDR DMA-BUFs.",
                ),
                cap.bypass_sdr_to_hdr_on_window_capture,
                |s, on, _| {
                    s.update_hdr_capture(CaptureHdrPatch {
                        bypass_sdr_to_hdr_on_window_capture: Some(on),
                        ..CaptureHdrPatch::default()
                    });
                },
            )),
        ],
    )
}
