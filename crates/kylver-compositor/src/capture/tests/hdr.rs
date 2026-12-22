// SPDX-License-Identifier: MIT

//! Unit tests for dual HDR10/SDR PNG encoding, HDR10 `x2bgr10le` ffmpeg recording, mid-recording
//! HDR-off finalization, and `zwlr_screencopy` HDR FourCC validation.

use std::{io::Cursor, path::Path};

use kylver_core::{OutputId, Size, hdr::decode_sdr_eotf_scalar, hdr::linear_to_pq};
use kylver_gpu::{
    CaptureDmabufFormat, CapturePixelFormat, CaptureReadbackF16Result, CaptureReadbackResult,
    DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888, DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010,
};
use kylver_protocol::ipc::{CaptureAudioMode, CaptureEventPayload, CaptureTarget};
use kylver_tokens::hdr::{ScreenshotColorMode, SdrEotfMode};
use smithay::reexports::wayland_server::Display;

use super::super::{
    ActiveRecording, AsyncCaptureCompletion, CaptureManager,
    hdr_png::{
        HdrScreenshotParams, encode_hdr_screenshot_pair, encode_rgba8_png, hdr_companion_path,
    },
    recording::ffmpeg::{FfmpegArgsSpec, build_ffmpeg_args, select_hdr10_encoder_from_list},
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
        let _ =
            encode_hdr_screenshot_pair(path.clone(), &frame, None, sdr_only_params(eotf), false)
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
        sdr_only_params(SdrEotfMode::Gamma22),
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

fn sdr_only_params(sdr_oetf: SdrEotfMode) -> HdrScreenshotParams {
    HdrScreenshotParams {
        mode: ScreenshotColorMode::SdrOnly,
        sdr_white_nits: 203.0,
        sdr_oetf,
        display_peak_nits: 1000.0,
        display_min_nits: 0.0,
    }
}

fn assert_sdr_png_color_tags(dir: &Path, frame: &CaptureReadbackF16Result) {
    let read_tags = |bytes: &[u8]| {
        let dec = png::Decoder::new(Cursor::new(bytes))
            .read_info()
            .expect("read info");
        (
            dec.info().srgb,
            dec.info().gama_chunk.map(png::ScaledFloat::into_scaled),
        )
    };
    for (name, oetf, exp_srgb, exp_gamma) in [
        (
            "meta_srgb.png",
            SdrEotfMode::SrgbPiecewise,
            Some(png::SrgbRenderingIntent::Perceptual),
            None,
        ),
        ("meta_g22.png", SdrEotfMode::Gamma22, None, Some(45_455)),
        ("meta_g24.png", SdrEotfMode::Gamma24, None, Some(41_667)),
        (
            "meta_custom.png",
            SdrEotfMode::Custom { gamma: 2.0 },
            None,
            Some(50_000),
        ),
    ] {
        let p = dir.join(name);
        let _ = encode_hdr_screenshot_pair(p.clone(), frame, None, sdr_only_params(oetf), false)
            .expect("encode sdr metadata");
        assert_eq!(
            read_tags(&std::fs::read(&p).expect("read png")),
            (exp_srgb, exp_gamma),
            "{name}"
        );
    }
    let bp = dir.join("meta_bypass.png");
    let bypass = CaptureReadbackResult {
        width: 2,
        height: 2,
        rgba: vec![255; 16],
        pixel_format: CapturePixelFormat::Rgba8Opaque,
    };
    let _ = encode_hdr_screenshot_pair(
        bp.clone(),
        frame,
        Some(bypass),
        sdr_only_params(SdrEotfMode::Gamma22),
        false,
    )
    .expect("encode bypass");
    assert_eq!(
        read_tags(&std::fs::read(&bp).expect("read bypass")).0,
        Some(png::SrgbRenderingIntent::Perceptual)
    );
    let raw_png = encode_rgba8_png(vec![128; 16], 2, 2).expect("raw encode");
    assert_eq!(
        read_tags(&raw_png).0,
        Some(png::SrgbRenderingIntent::Perceptual)
    );
    assert!(encode_rgba8_png(vec![0; 4], 2, 2).is_err());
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
        sdr_only_params(SdrEotfMode::Gamma22),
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
    assert_sdr_png_color_tags(dir.path(), &frame);
}

#[test]
fn ffmpeg_args_build_sdr_bt709_and_hdr10_x2bgr10le_ladder() {
    let out = Path::new("/tmp/test.mp4");
    for enc in ["h264_nvenc", "h264_vaapi", "libx264"] {
        let args = build_ffmpeg_args(
            &FfmpegArgsSpec {
                width: 1920,
                height: 1080,
                fps: 60,
                audio: CaptureAudioMode::None,
                is_hdr10: false,
                encoder: enc,
                display_peak_nits: 1000.0,
                display_min_nits: 0.0,
                max_fall_nits: 400.0,
                output_path: out,
            },
            None,
        );
        assert!(args.windows(2).any(|w| w == ["-pixel_format", "rgba"]));
        assert!(args.iter().any(|a| a.contains("out_color_matrix=bt709")));
        assert!(args.windows(2).any(|w| w == ["-color_primaries", "bt709"]));
        assert!(args.windows(2).any(|w| w == ["-color_trc", "iec61966-2-1"]));
        if enc == "h264_vaapi" {
            assert!(args.iter().any(|a| a.contains("format=nv12,hwupload")));
        }
    }

    for enc in [
        "hevc_nvenc",
        "hevc_vaapi",
        "av1_nvenc",
        "av1_vaapi",
        "libx265",
    ] {
        let args = build_ffmpeg_args(
            &FfmpegArgsSpec {
                width: 1920,
                height: 1080,
                fps: 60,
                audio: CaptureAudioMode::None,
                is_hdr10: true,
                encoder: enc,
                display_peak_nits: 1000.0,
                display_min_nits: 0.005,
                max_fall_nits: 400.0,
                output_path: out,
            },
            None,
        );
        assert!(
            args.windows(2).any(|w| w == ["-pixel_format", "x2bgr10le"]),
            "{enc} must accept verbatim 4-bpp x2bgr10le"
        );
        assert!(args.iter().any(|a| a.contains("out_color_matrix=bt2020")));
        assert!(args.windows(2).any(|w| w == ["-color_primaries", "bt2020"]));
        assert!(args.windows(2).any(|w| w == ["-color_trc", "smpte2084"]));
        assert!(args.windows(2).any(|w| w == ["-colorspace", "bt2020nc"]));
        if enc.ends_with("vaapi") {
            assert!(args.iter().any(|a| a.contains("format=p010,hwupload")));
        }
        if enc == "libx265" {
            let params = args
                .iter()
                .find(|a| a.contains("master-display="))
                .expect("x265 master-display");
            assert!(params.contains("hdr-opt=1:repeat-headers=1"));
            assert!(params.contains("max-cll=1000,400"));
            assert!(params.contains("G(8500,39850)B(6550,2300)R(35400,14600)"));
        }
    }

    assert_eq!(
        select_hdr10_encoder_from_list("hevc_nvenc av1_nvenc libx265", true, true),
        Some("hevc_nvenc")
    );
    assert_eq!(
        select_hdr10_encoder_from_list("hevc_vaapi av1_vaapi libx265", false, true),
        Some("hevc_vaapi")
    );
    assert_eq!(
        select_hdr10_encoder_from_list("av1_nvenc libx265", true, false),
        Some("av1_nvenc")
    );
    assert_eq!(
        select_hdr10_encoder_from_list("av1_vaapi libx265", false, true),
        Some("av1_vaapi")
    );
    assert_eq!(
        select_hdr10_encoder_from_list("libx265", false, false),
        Some("libx265")
    );
    assert_eq!(select_hdr10_encoder_from_list("libx264", true, true), None);
}

#[test]
fn active_recording_forwards_verbatim_4bpp_rgb10a2_and_finalizes_on_hdr_off() {
    let (_display, mut state) = init_capture_test_state();
    let out_id = state.core.focused_output();
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }
    let mut mgr = CaptureManager::new();
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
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
        frames_written: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        alive: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        frame_tx: Some(tx),
        worker: None,
    });
    let raw_bytes = vec![0x52_u8; 2 * 2 * 4];
    let rec = mgr.active_recording.as_ref().expect("active");
    // Drops 8-bit SDR payload in HDR10 session.
    rec.send_readback(
        Some(7),
        CaptureReadbackResult {
            width: 2,
            height: 2,
            rgba: raw_bytes.clone(),
            pixel_format: CapturePixelFormat::Rgba8Opaque,
        },
    );
    assert!(rx.try_recv().is_err());
    // Forwards verbatim 4-bpp Rgb10a2Raw bytes untouched.
    rec.send_readback(
        Some(7),
        CaptureReadbackResult {
            width: 2,
            height: 2,
            rgba: raw_bytes.clone(),
            pixel_format: CapturePixelFormat::Rgb10a2Raw,
        },
    );
    assert_eq!(rx.try_recv().expect("4bpp payload"), raw_bytes);

    // Mid-recording HDR turned OFF cleanly stops the HDR10 recording and queues notice.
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
