// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};

use super::super::recording::ffmpeg::{
    FfmpegArgsSpec, RecordingGpuContext, build_ffmpeg_args, is_vaapi_encoder,
    select_hdr10_encoder_for_gpu, select_sdr_encoder_from_list, software_fallback_for_encoder,
};
use super::*;

const ALL_ENCODERS: &str =
    "h264_nvenc h264_vaapi libx264 hevc_nvenc hevc_vaapi av1_nvenc av1_vaapi libx265";

fn gpu_ctx(
    render_node_path: Option<&str>,
    is_nvidia: bool,
    is_software: bool,
) -> RecordingGpuContext {
    RecordingGpuContext {
        render_node_path: render_node_path.map(PathBuf::from),
        is_nvidia,
        is_software,
        allow_nvenc: false,
    }
}

#[test]
fn power_aware_selection_skips_nvenc_for_non_nvidia_and_uses_render_node_for_vaapi() {
    let intel = gpu_ctx(Some("/dev/dri/renderD129"), false, false);
    assert_eq!(
        select_sdr_encoder_from_list(ALL_ENCODERS, &intel, true, true),
        "h264_vaapi"
    );
    assert_eq!(
        select_hdr10_encoder_for_gpu(ALL_ENCODERS, &intel, true, true),
        Some("hevc_vaapi")
    );

    let nvidia = gpu_ctx(Some("/dev/dri/renderD129"), true, false);
    assert_eq!(
        select_sdr_encoder_from_list(ALL_ENCODERS, &nvidia, true, true),
        "h264_nvenc"
    );
    assert_eq!(
        select_hdr10_encoder_for_gpu(ALL_ENCODERS, &nvidia, true, true),
        Some("hevc_nvenc")
    );
}

#[test]
fn power_aware_selection_skips_vaapi_for_software_or_missing_render_node() {
    let sw = gpu_ctx(Some("/dev/dri/renderD129"), false, true);
    let headless = gpu_ctx(None, false, false);
    for ctx in [&sw, &headless] {
        assert_eq!(
            select_sdr_encoder_from_list(ALL_ENCODERS, ctx, true, true),
            "libx264"
        );
        assert_eq!(
            select_hdr10_encoder_for_gpu(ALL_ENCODERS, ctx, true, true),
            Some("libx265")
        );
    }
}

#[test]
fn vaapi_args_use_actual_render_node_and_ffmpeg_has_no_hardcoded_render_d128() {
    let out = Path::new("/tmp/test.mp4");
    for (encoder, is_hdr10) in [
        ("h264_vaapi", false),
        ("hevc_vaapi", true),
        ("av1_vaapi", true),
    ] {
        let args = build_ffmpeg_args(
            &FfmpegArgsSpec {
                width: 1920,
                height: 1080,
                fps: 60,
                audio: CaptureAudioMode::None,
                is_hdr10,
                encoder,
                vaapi_device: Some(Path::new("/dev/dri/renderD129")),
                display_peak_nits: 1000.0,
                display_min_nits: 0.0,
                max_fall_nits: 400.0,
                output_path: out,
            },
            None,
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-vaapi_device", "/dev/dri/renderD129"])
        );
        assert!(!args.iter().any(|a| a == "/dev/dri/renderD128"));
    }

    let ffmpeg_src = include_str!("../recording/ffmpeg.rs");
    assert!(
        !ffmpeg_src.contains("/dev/dri/renderD128"),
        "ffmpeg.rs must not hardcode /dev/dri/renderD128"
    );
}

#[test]
fn failed_vaapi_encoder_is_never_permanently_cached_and_falls_back_to_software() {
    assert!(is_vaapi_encoder("h264_vaapi"));
    assert!(is_vaapi_encoder("hevc_vaapi"));
    assert!(is_vaapi_encoder("av1_vaapi"));
    assert!(!is_vaapi_encoder("libx264"));
    assert_eq!(software_fallback_for_encoder(false), "libx264");
    assert_eq!(software_fallback_for_encoder(true), "libx265");

    let mut mgr = CaptureManager::new();
    mgr.set_recording_gpu_context(gpu_ctx(Some("/dev/dri/renderD129"), false, false));
    mgr.detected_sdr_encoder = Some("h264_vaapi".to_owned());
    mgr.detected_hdr10_encoder = Some(Some("hevc_vaapi".to_owned()));
    mgr.clear_failed_vaapi_encoder_cache("h264_vaapi", false);
    mgr.clear_failed_vaapi_encoder_cache("hevc_vaapi", true);
    assert!(mgr.detected_sdr_encoder.is_none());
    assert!(mgr.detected_hdr10_encoder.is_none());
    assert!(mgr.vaapi_sdr_failed);
    assert!(mgr.vaapi_hdr10_failed);
    assert_eq!(mgr.detect_sdr_encoder(), "libx264");
    assert_eq!(mgr.detect_hdr10_encoder().as_deref(), Some("libx265"));

    mgr.set_recording_gpu_context(gpu_ctx(Some("/dev/dri/renderD130"), false, false));
    assert!(!mgr.vaapi_sdr_failed);
    assert!(!mgr.vaapi_hdr10_failed);
}
