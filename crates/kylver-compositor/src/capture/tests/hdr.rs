// SPDX-License-Identifier: MIT

use std::io::Cursor;

use kylver_core::{OutputId, Size, hdr::decode_sdr_eotf_scalar, hdr::linear_to_pq};
use kylver_gpu::{
    CaptureDmabufFormat, CapturePixelFormat, CaptureReadbackF16Result, DRM_FORMAT_ABGR16161616F,
    DRM_FORMAT_ARGB8888, DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR2101010,
    DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010, MappedCaptureFrame,
};
use kylver_protocol::{
    ipc::{CaptureAudioMode, CaptureEventPayload, CaptureTarget},
    recorder::{RecorderProbeResult, RecordingRingFormat},
};
use kylver_tokens::hdr::{ScreenshotColorMode, SdrEotfMode};
use smithay::reexports::wayland_server::Display;

use super::super::{
    ActiveRecording, AsyncCaptureCompletion, CaptureManager,
    hdr_png::{HdrScreenshotParams, encode_hdr_screenshot_pair, hdr_companion_path},
    recording::{
        build_hdr10_metadata,
        client::{ProbeState, RecordingRingState, copy_mapped_frame_to_slice, select_encoder_plan},
    },
    wgpu_readback::frames::is_screencopy_dmabuf_fourcc_allowed,
};
use crate::state::KylverState;

fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x007f_ffff;
    if exp <= 0 {
        return sign;
    }
    if exp >= 31 {
        return sign | 0x7c00;
    }
    let half = sign | ((exp as u16) << 10) | ((mant >> 13) as u16);
    if (mant & 0x1000) != 0 {
        half.saturating_add(1)
    } else {
        half
    }
}

fn init_capture_test_state() -> (Display<KylverState>, KylverState) {
    let display: Display<KylverState> = Display::new().expect("create Display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-capture-hdr-test".to_owned(),
        Size::new(64, 64),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;
    (display, state)
}

#[test]
fn hdr_png_dual_encode_emits_cicp_mdcv_clli_maxfall_and_is_outlier_immune() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sdr_path = dir.path().join("shot.png");

    // 100x20 = 2000 pixels: 1999 pixels at (203, 0, 0) nits + 1 pixel at (1000, 1000, 1000) nits.
    let (w, h) = (100_u32, 20_u32);
    let mut f16 = Vec::with_capacity((w * h * 4) as usize);
    let sdr_w = f32_to_f16(203.0);
    let zero = f32_to_f16(0.0);
    let spike = f32_to_f16(1000.0);
    let one = f32_to_f16(1.0);
    for i in 0..(w * h) {
        if i == 0 {
            f16.extend_from_slice(&[spike, spike, spike, one]);
        } else {
            f16.extend_from_slice(&[sdr_w, zero, zero, one]);
        }
    }
    let frame = CaptureReadbackF16Result {
        width: w,
        height: h,
        rgba_f16: f16,
    };
    let params = HdrScreenshotParams {
        mode: ScreenshotColorMode::Both,
        sdr_white_nits: 203.0,
        sdr_oetf: SdrEotfMode::Gamma22,
        display_peak_nits: 1000.0,
        display_min_nits: 0.005,
    };

    let encoded =
        encode_hdr_screenshot_pair(sdr_path.clone(), &frame, None, params, true).expect("encode");
    assert_eq!(encoded.path, sdr_path);
    let hdr_path = hdr_companion_path(&sdr_path);
    assert_eq!(encoded.hdr_path.as_deref(), Some(hdr_path.as_path()));
    assert!(encoded.clipboard_png.is_some());

    let hdr_bytes = std::fs::read(&hdr_path).expect("read hdr png");
    let reader = png::Decoder::new(Cursor::new(&hdr_bytes))
        .read_info()
        .expect("read hdr png info");
    let info = reader.info();
    assert_eq!(info.bit_depth, png::BitDepth::Sixteen);
    assert_eq!(info.color_type, png::ColorType::Rgba);
    let cicp = info.coding_independent_code_points.expect("cICP");
    assert_eq!(cicp.color_primaries, 9);
    assert_eq!(cicp.transfer_function, 16);
    assert_eq!(cicp.matrix_coefficients, 0);
    assert!(cicp.is_video_full_range_image);
    let mdcv = info.mastering_display_color_volume.expect("mDCV");
    assert_eq!(mdcv.max_luminance, 10_000_000);
    assert_eq!(mdcv.min_luminance, 50);
    // Exact PNG 3 BT.2020 chromaticities (clamped <= 50_000; Stored as ScaledFloat * 100_000).
    assert_eq!(mdcv.chromaticities.red.0.into_scaled(), 70_800);
    assert_eq!(mdcv.chromaticities.red.1.into_scaled(), 29_200);
    assert_eq!(mdcv.chromaticities.green.0.into_scaled(), 17_000);
    assert_eq!(mdcv.chromaticities.green.1.into_scaled(), 79_700);
    assert_eq!(mdcv.chromaticities.blue.0.into_scaled(), 13_100);
    assert_eq!(mdcv.chromaticities.blue.1.into_scaled(), 4_600);
    assert_eq!(mdcv.chromaticities.white.0.into_scaled(), 31_270);
    assert_eq!(mdcv.chromaticities.white.1.into_scaled(), 32_900);

    // Exact MaxFALL = mean(max(R, G, B)) = (1 * 1000 + 1999 * 203) / 2000 = 203.3985 cd/m².
    let clli = info.content_light_level.expect("cLLI");
    assert_eq!(clli.max_content_light_level, 10_000_000);
    let expected_fall = ((1000.0_f64 + 1999.0 * 203.0) / 2000.0 * 10_000.0).round() as u32;
    assert!(
        clli.max_frame_average_light_level.abs_diff(expected_fall) <= 500,
        "expected MaxFALL ~{expected_fall}, got {}",
        clli.max_frame_average_light_level
    );

    // Single-pixel 1000-nit outlier must NOT dim SDR pixels.
    let sdr_bytes = std::fs::read(&sdr_path).expect("read sdr png");
    let sdr_img = image::load_from_memory(&sdr_bytes)
        .expect("decode sdr png")
        .to_rgba8();
    let red_px = sdr_img.get_pixel(1, 0);
    assert!(
        red_px[0] >= 254,
        "expected SDR red >= 254 despite 1-pixel spike, got {red_px:?}"
    );
}

#[test]
fn hdr_png_near_black_round_trip_sustained_mixed_hdr_unpremul_and_stem_collision() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Near-black inverse-matched round-trip for Gamma22 and SrgbPiecewise (10, 20, 30, 255).
    for eotf in [SdrEotfMode::Gamma22, SdrEotfMode::SrgbPiecewise] {
        let codes = [10_u8, 20, 30, 255];
        let mut f16 = Vec::with_capacity(codes.len() * 4);
        for &c in &codes {
            let nits = f32_to_f16(decode_sdr_eotf_scalar(f32::from(c) / 255.0, eotf) * 203.0);
            f16.extend_from_slice(&[nits, nits, nits, f32_to_f16(1.0)]);
        }
        let frame = CaptureReadbackF16Result {
            width: codes.len() as u32,
            height: 1,
            rgba_f16: f16,
        };
        let path = dir.path().join(format!("nb-{eotf:?}.png"));
        let _ = encode_hdr_screenshot_pair(
            path.clone(),
            &frame,
            None,
            HdrScreenshotParams {
                mode: ScreenshotColorMode::SdrOnly,
                sdr_white_nits: 203.0,
                sdr_oetf: eotf,
                display_peak_nits: 1000.0,
                display_min_nits: 0.0,
            },
            false,
        )
        .expect("near black encode");
        let img = image::open(&path).expect("decode").to_rgba8();
        for (x, &exp) in codes.iter().enumerate() {
            let got = img.get_pixel(x as u32, 0)[0];
            assert!(got.abs_diff(exp) <= 1, "{eotf:?} code {exp}: got {got}");
        }
    }

    // 2. Sustained mixed HDR (half 1000 nits, half 203 nits) -> 203 nits tone-maps to ~229/255.
    let mut mixed = Vec::with_capacity(100 * 4);
    for i in 0..100 {
        let v = f32_to_f16(if i < 50 { 1000.0 } else { 203.0 });
        mixed.extend_from_slice(&[v, v, v, f32_to_f16(1.0)]);
    }
    let mixed_path = dir.path().join("mixed.png");
    let _ = encode_hdr_screenshot_pair(
        mixed_path.clone(),
        &CaptureReadbackF16Result {
            width: 100,
            height: 1,
            rgba_f16: mixed,
        },
        None,
        HdrScreenshotParams {
            mode: ScreenshotColorMode::SdrOnly,
            sdr_white_nits: 203.0,
            sdr_oetf: SdrEotfMode::Gamma22,
            display_peak_nits: 1000.0,
            display_min_nits: 0.0,
        },
        false,
    )
    .expect("mixed encode");
    let mixed_img = image::open(&mixed_path).expect("decode").to_rgba8();
    let sdr_px = mixed_img.get_pixel(60, 0)[0];
    assert!(
        sdr_px.abs_diff(229) <= 6,
        "expected sustained mixed HDR SDR white ~229/255, got {sdr_px}"
    );

    // 3. Translucent premultiplied f16 un-premultiplies cleanly before PQ/SDR encode.
    let half_a = f32_to_f16(0.5);
    let premul_white = f32_to_f16(101.5);
    let tr_path = dir.path().join("translucent-hdr.png");
    let encoded = encode_hdr_screenshot_pair(
        tr_path.clone(),
        &CaptureReadbackF16Result {
            width: 1,
            height: 1,
            rgba_f16: vec![premul_white, premul_white, premul_white, half_a],
        },
        None,
        HdrScreenshotParams {
            mode: ScreenshotColorMode::Both,
            sdr_white_nits: 203.0,
            sdr_oetf: SdrEotfMode::Gamma22,
            display_peak_nits: 1000.0,
            display_min_nits: 0.0,
        },
        false,
    )
    .expect("translucent encode");
    // 4. Stem ending in `-hdr` never collides with `hdr_path`.
    let hdr_p = encoded.hdr_path.expect("hdr path");
    assert_ne!(tr_path, hdr_p, "SDR and HDR paths must never collide");
    assert!(hdr_p.file_name().and_then(|s| s.to_str()) == Some("translucent-hdr-hdr.png"));
    let sdr_tr = image::open(&tr_path).expect("decode tr sdr").to_rgba8();
    assert!(sdr_tr.get_pixel(0, 0)[0] >= 253);
    assert!(sdr_tr.get_pixel(0, 0)[3].abs_diff(128) <= 2);

    let hdr_bytes = std::fs::read(&hdr_p).expect("read tr hdr");
    let mut dec = png::Decoder::new(Cursor::new(&hdr_bytes))
        .read_info()
        .expect("hdr info");
    let mut buf = vec![0_u8; dec.output_buffer_size().expect("buf size")];
    let _ = dec.next_frame(&mut buf).expect("decode hdr frame");
    let r16 = u16::from_be_bytes([buf[0], buf[1]]);
    let exp_r16 = (linear_to_pq(203.0 / 10_000.0) * 65_535.0).round() as u16;
    assert!(
        r16.abs_diff(exp_r16) <= 128,
        "expected un-premultiplied PQ ~{exp_r16}, got {r16}"
    );
}

#[test]
fn hdr_png_modes_sdr_only_and_hdr_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    let frame = CaptureReadbackF16Result {
        width: 2,
        height: 2,
        rgba_f16: [
            f32_to_f16(203.0),
            f32_to_f16(203.0),
            f32_to_f16(203.0),
            f32_to_f16(1.0),
        ]
        .repeat(4),
    };
    let sdr_only = encode_hdr_screenshot_pair(
        dir.path().join("only_sdr.png"),
        &frame,
        None,
        HdrScreenshotParams {
            mode: ScreenshotColorMode::SdrOnly,
            sdr_white_nits: 203.0,
            sdr_oetf: SdrEotfMode::Gamma22,
            display_peak_nits: 1000.0,
            display_min_nits: 0.0,
        },
        true,
    )
    .expect("sdr only");
    assert!(sdr_only.hdr_path.is_none());
    assert!(sdr_only.clipboard_png.is_some());
    assert!(sdr_only.path.exists());

    let hdr_only_target = dir.path().join("only_hdr.png");
    let hdr_only = encode_hdr_screenshot_pair(
        hdr_only_target.clone(),
        &frame,
        None,
        HdrScreenshotParams {
            mode: ScreenshotColorMode::HdrOnly,
            sdr_white_nits: 203.0,
            sdr_oetf: SdrEotfMode::Gamma22,
            display_peak_nits: 1000.0,
            display_min_nits: 0.0,
        },
        true,
    )
    .expect("hdr only");
    assert_eq!(hdr_only.path, hdr_companion_path(&hdr_only_target));
    assert!(hdr_only.hdr_path.is_none());
    assert!(hdr_only.clipboard_png.is_none());
    assert!(hdr_only.path.exists());
    assert!(!hdr_only_target.exists());
}

#[test]
fn hdr10_metadata_uses_rgb_primary_order_and_d65_white_point() {
    let meta = build_hdr10_metadata(1000.0, 0.005, 400.0);
    assert_eq!(meta.display_peak_nits, 1000.0);
    assert_eq!(meta.display_min_nits, 0.005);
    assert_eq!(meta.max_fall_nits, 400.0);
    assert_eq!(
        meta.primaries,
        [
            [
                kylver_core::hdr::BT2020_PRIMARIES.red.x,
                kylver_core::hdr::BT2020_PRIMARIES.red.y,
            ],
            [
                kylver_core::hdr::BT2020_PRIMARIES.green.x,
                kylver_core::hdr::BT2020_PRIMARIES.green.y,
            ],
            [
                kylver_core::hdr::BT2020_PRIMARIES.blue.x,
                kylver_core::hdr::BT2020_PRIMARIES.blue.y,
            ],
        ]
    );
    assert_eq!(
        meta.white_point,
        [kylver_core::hdr::D65_WHITE.x, kylver_core::hdr::D65_WHITE.y]
    );
}

#[test]
fn hdr10_encoder_plan_ladder_and_hw_failure_fallback() {
    let vaapi_probe = RecorderProbeResult {
        sdr_encoder: "h264_vaapi".to_owned(),
        sdr_backend: "vaapi".to_owned(),
        sdr_zero_copy: true,
        sdr_ring_format: RecordingRingFormat::Nv12,
        hdr10_encoder: Some("hevc_vaapi".to_owned()),
        hdr10_backend: Some("vaapi".to_owned()),
        hdr10_zero_copy: true,
        hdr10_ring_format: Some(RecordingRingFormat::P010),
        vulkan_video_supported: false,
        vaapi_supported: true,
        libav_available: true,
        fallback_notice: None,
    };
    let vaapi_plan =
        select_encoder_plan(&ProbeState::Ready(vaapi_probe.clone()), true, false, false);
    assert_eq!(vaapi_plan.encoder, "hevc_vaapi");
    assert_eq!(vaapi_plan.ring_format, RecordingRingFormat::P010);

    let hw_failed_plan = select_encoder_plan(&ProbeState::Ready(vaapi_probe), true, false, true);
    assert_eq!(hw_failed_plan.encoder, "libx265");
    assert_eq!(
        hw_failed_plan.ring_format,
        RecordingRingFormat::MemFdXbgr2101010
    );

    let sw_probe = RecorderProbeResult {
        sdr_encoder: "libx264".to_owned(),
        sdr_backend: "software".to_owned(),
        sdr_zero_copy: false,
        sdr_ring_format: RecordingRingFormat::MemFdAbgr8888,
        hdr10_encoder: Some("libx265".to_owned()),
        hdr10_backend: Some("software".to_owned()),
        hdr10_zero_copy: false,
        hdr10_ring_format: Some(RecordingRingFormat::MemFdXbgr2101010),
        vulkan_video_supported: false,
        vaapi_supported: false,
        libav_available: true,
        fallback_notice: None,
    };
    let sw_plan = select_encoder_plan(&ProbeState::Ready(sw_probe), true, false, false);
    assert_eq!(sw_plan.encoder, "libx265");
    assert_eq!(sw_plan.ring_format, RecordingRingFormat::MemFdXbgr2101010);

    let no_hdr10_probe = RecorderProbeResult {
        sdr_encoder: "libx264".to_owned(),
        sdr_backend: "software".to_owned(),
        sdr_zero_copy: false,
        sdr_ring_format: RecordingRingFormat::MemFdAbgr8888,
        hdr10_encoder: None,
        hdr10_backend: None,
        hdr10_zero_copy: false,
        hdr10_ring_format: None,
        vulkan_video_supported: false,
        vaapi_supported: false,
        libav_available: true,
        fallback_notice: None,
    };
    let fallback_plan = select_encoder_plan(&ProbeState::Ready(no_hdr10_probe), true, false, false);
    assert_eq!(fallback_plan.encoder, "libx264");
    assert!(!fallback_plan.is_hdr10);
    assert_eq!(
        fallback_plan.ring_format,
        RecordingRingFormat::MemFdAbgr8888
    );
}

#[test]
fn active_recording_copies_verbatim_4bpp_rgb10a2_and_finalizes_on_hdr_off() {
    let (_display, mut state) = init_capture_test_state();
    let out_id = state.core.focused_output();
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }
    let mut mgr = CaptureManager::new();
    let now = std::time::Instant::now();
    mgr.active_recording = Some(ActiveRecording {
        session_id: 7,
        target_output_id: out_id,
        target: CaptureTarget::FullScreen,
        only_window: None,
        region: [0, 0, 2, 2],
        width: 2,
        height: 2,
        audio: CaptureAudioMode::None,
        fps: 60,
        include_cursor: false,
        is_hdr10: true,
        display_peak_nits: 1000.0,
        display_min_nits: 0.0,
        max_fall_nits: 400.0,
        output_path: std::path::PathBuf::from("/tmp/hdr10.mp4"),
        encoder: "headless-mock".to_owned(),
        started_at: now,
        started_at_unix_ms: 0,
        next_frame_at: now,
        frame_interval: std::time::Duration::from_millis(16),
        frames_written: 0,
        awaiting_ready: false,
        pending_attach_format: None,
        ring: RecordingRingState::headless(),
        client: None,
    });
    let raw_bytes = [0x52_u8; 2 * 2 * 4];
    let mut dst = [0_u8; 2 * 2 * 4];
    let sdr_frame = MappedCaptureFrame {
        generation: 1,
        width: 2,
        height: 2,
        padded_bytes_per_row: 8,
        pixel_format: CapturePixelFormat::Rgba8Opaque,
        data: &raw_bytes,
    };
    assert!(copy_mapped_frame_to_slice(&sdr_frame, (2, 2), 8, true, &mut dst).is_err());

    let hdr_frame = MappedCaptureFrame {
        pixel_format: CapturePixelFormat::Rgb10a2Raw,
        ..sdr_frame
    };
    copy_mapped_frame_to_slice(&hdr_frame, (2, 2), 8, true, &mut dst).expect("4bpp copy");
    assert_eq!(dst, raw_bytes);

    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = false;
    }
    let stopped = mgr.finalize_hdr10_if_output_turned_sdr_for_test(&mut state);
    assert!(stopped);
    assert!(mgr.active_recording.is_none());
    let events = mgr.poll_completions();
    assert!(
        events.iter().any(
            |e| matches!(e, CaptureEventPayload::Error { message } if message.contains("HDR"))
        )
    );
    assert_eq!(out_id, OutputId(out_id.0));
}

#[test]
fn screencopy_dmabuf_fourcc_validation_rejects_hdr_on_sdr_and_xr30_ar30() {
    let (_display, mut state) = init_capture_test_state();
    state.set_capture_dmabuf_formats(vec![
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_ARGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_ABGR16161616F,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        CaptureDmabufFormat {
            fourcc: DRM_FORMAT_XBGR16161616F,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
    ]);
    // SDR allows 8-bit, rejects all HDR FourCCs.
    assert!(is_screencopy_dmabuf_fourcc_allowed(
        &state,
        DRM_FORMAT_ARGB8888,
        DRM_FORMAT_MOD_LINEAR,
        false
    ));
    assert!(!is_screencopy_dmabuf_fourcc_allowed(
        &state,
        DRM_FORMAT_XBGR2101010,
        DRM_FORMAT_MOD_LINEAR,
        false
    ));
    assert!(!is_screencopy_dmabuf_fourcc_allowed(
        &state,
        DRM_FORMAT_ABGR16161616F,
        DRM_FORMAT_MOD_LINEAR,
        false
    ));
    // HDR allows advertised HDR FourCCs.
    assert!(is_screencopy_dmabuf_fourcc_allowed(
        &state,
        DRM_FORMAT_XBGR2101010,
        DRM_FORMAT_MOD_LINEAR,
        true
    ));
    assert!(is_screencopy_dmabuf_fourcc_allowed(
        &state,
        DRM_FORMAT_XBGR16161616F,
        DRM_FORMAT_MOD_LINEAR,
        true
    ));
    // XR30 / AR30 rejected unconditionally even on HDR outputs.
    assert!(!is_screencopy_dmabuf_fourcc_allowed(
        &state,
        DRM_FORMAT_XRGB2101010,
        DRM_FORMAT_MOD_LINEAR,
        true
    ));
    assert!(!is_screencopy_dmabuf_fourcc_allowed(
        &state,
        DRM_FORMAT_ARGB2101010,
        DRM_FORMAT_MOD_LINEAR,
        true
    ));
    // Ensure helper type stays used.
    let _ = AsyncCaptureCompletion::Error {
        message: String::new(),
    };
}
