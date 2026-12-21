// SPDX-License-Identifier: MIT

//! HDR Capture & Streaming configuration section on the Displays & Color page.

use std::rc::Rc;

use kylver_tokens::hdr::{
    CaptureHdrPatch, ClearableF32, MAX_DESKTOP_SDR_WHITE_NITS, MIN_DESKTOP_SDR_WHITE_NITS,
    RecordingColorMode, ScreenshotColorMode,
};
use rune::{El, Tx, row};

use crate::controls::{
    BadgeTone, OwnedSegmentChoice, PickHandler, Range, badge_pill, group_card,
    keyed_slider_control, option_row, segmented_toggles_owned, switch_control, switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const SCREENSHOTS_META: SearchMeta = SearchMeta::new(
    "hdr-capture-screenshots",
    "HDR screenshots",
    "Save dual 16-bit HDR PNG + 8-bit SDR PNG, SDR only, or HDR only.",
    "hdr capture screenshot both sdr only hdr only",
);
const RECORDING_META: SearchMeta = SearchMeta::new(
    "hdr-capture-recording",
    "Recording color mode",
    "Color encoding used by native compositor screen recordings.",
    "hdr capture recording streaming hdr10 sdr auto",
);
const STREAM_WHITE_META: SearchMeta = SearchMeta::new(
    "hdr-capture-white",
    "SDR stream white",
    "Reference white used when tone-mapping HDR captures to SDR (Auto or 80–600 nits).",
    "hdr capture streaming white auto tonemap custom stream sdr white",
);
const REVERSE_SDR_META: SearchMeta = SearchMeta::new(
    "hdr-capture-reverse-sdr",
    "Reverse SDR \u{2192} HDR on window capture",
    "Bypass SDR-to-HDR expansion when capturing an isolated SDR window. XDG Portal ScreenCast / Discord streams always receive scene-peak-aware BT.2390 SDR frames in v1, while direct Wayland ext-image-copy-capture-v1 / zwlr_screencopy_manager_v1 clients can request 10-bit/FP16 HDR DMA-BUFs.",
    "hdr capture streaming discord screencast reverse sdr",
);

const CAPTURE_METAS: &[SearchMeta] = &[
    SCREENSHOTS_META,
    RECORDING_META,
    STREAM_WHITE_META,
    REVERSE_SDR_META,
];

pub(super) fn capture_matches_query(query: &SearchQuery) -> bool {
    CAPTURE_METAS.iter().any(|meta| meta.matches(query))
}

pub(super) fn capture_section(state: &SettingsState, query: &SearchQuery) -> Option<El> {
    let look = &state.look;
    let mut rows = Vec::new();
    if SCREENSHOTS_META.matches(query) {
        rows.push(Some(screenshots_row(state)));
    }
    if RECORDING_META.matches(query) {
        rows.push(Some(recording_row(state)));
    }
    if STREAM_WHITE_META.matches(query) {
        rows.push(Some(stream_white_row(state)));
    }
    if REVERSE_SDR_META.matches(query) {
        rows.push(Some(reverse_sdr_row(state)));
    }
    group_card(look, rows)
}

fn screenshots_row(state: &SettingsState) -> El {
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
    option_row(
        look,
        SCREENSHOTS_META.row_spec(),
        segmented_toggles_owned(look, SCREENSHOTS_META.id, screenshot_choices),
    )
}

fn recording_row(state: &SettingsState) -> El {
    let look = &state.look;
    let cap = &state.hdr.capture;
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
    option_row(
        look,
        RECORDING_META.row_spec(),
        segmented_toggles_owned(look, RECORDING_META.id, recording_choices),
    )
}

fn stream_white_row(state: &SettingsState) -> El {
    let look = &state.look;
    let cap = &state.hdr.capture;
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
    option_row(look, STREAM_WHITE_META.row_spec(), white_control)
}

fn reverse_sdr_row(state: &SettingsState) -> El {
    let look = &state.look;
    switch_row(
        look,
        REVERSE_SDR_META.row_spec(),
        state.hdr.capture.bypass_sdr_to_hdr_on_window_capture,
        |s, on, _| {
            s.update_hdr_capture(CaptureHdrPatch {
                bypass_sdr_to_hdr_on_window_capture: Some(on),
                ..CaptureHdrPatch::default()
            });
        },
    )
}
