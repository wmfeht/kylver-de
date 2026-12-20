//! Unit tests for dual HDR10/SDR PNG encoding, HDR10 ffmpeg unpacking, and screencopy HDR gating.

use std::io::Cursor;

use kylver_gpu::{
    CaptureDmabufFormat, CaptureReadbackF16Result, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888,
};
use kylver_tokens::hdr::{ScreenshotColorMode, SdrEotfMode};

use super::super::{
    hdr_png::{HdrScreenshotParams, encode_hdr_screenshot_pair, hdr_companion_path},
    wgpu_readback::video::unpack_rgb10a2_to_rgba64le,
};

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

#[test]
fn hdr_png_dual_encode_emits_cicp_mdcv_clli_and_is_outlier_immune() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sdr_path = dir.path().join("shot.png");

    // 100x20 = 2000 pixels: 1999 pixels at 203 nits SDR white + 1 pixel at 1000 nits (0.05%).
    let (w, h) = (100_u32, 20_u32);
    let mut f16 = Vec::with_capacity((w * h * 4) as usize);
    let sdr_w = f32_to_f16(203.0);
    let spike = f32_to_f16(1000.0);
    let one = f32_to_f16(1.0);
    for i in 0..(w * h) {
        let v = if i == 0 { spike } else { sdr_w };
        f16.extend_from_slice(&[v, v, v, one]);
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

    // Decode HDR PNG 3 chunks.
    let hdr_bytes = std::fs::read(&hdr_path).expect("read hdr png");
    let decoder = png::Decoder::new(Cursor::new(&hdr_bytes));
    let reader = decoder.read_info().expect("read hdr png info");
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
    let clli = info.content_light_level.expect("cLLI");
    assert_eq!(clli.max_content_light_level, 10_000_000);
    assert!(clli.max_frame_average_light_level > 2_000_000);

    // Decode SDR companion PNG: 1-pixel outlier must NOT dim the 1999 SDR white pixels.
    let sdr_bytes = std::fs::read(&sdr_path).expect("read sdr png");
    let sdr_img = image::load_from_memory(&sdr_bytes)
        .expect("decode sdr png")
        .to_rgba8();
    let white_px = sdr_img.get_pixel(1, 0);
    assert!(
        white_px[0] >= 254 && white_px[1] >= 254 && white_px[2] >= 254,
        "expected SDR white >= 254 despite 1-pixel 1000-nit spike, got {white_px:?}"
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
fn hdr10_recording_unpacks_rgb10a2_to_rgba64le_verbatim() {
    let r10 = 594_u32;
    let g10 = 0_u32;
    let b10 = 1023_u32;
    let a2 = 3_u32;
    let word = r10 | (g10 << 10) | (b10 << 20) | (a2 << 30);
    let out = unpack_rgb10a2_to_rgba64le(&word.to_le_bytes());
    assert_eq!(out.len(), 8);
    assert_eq!(
        u16::from_le_bytes([out[0], out[1]]),
        ((594 << 6) | (594 >> 4)) as u16
    );
    assert_eq!(u16::from_le_bytes([out[2], out[3]]), 0);
    assert_eq!(u16::from_le_bytes([out[4], out[5]]), 65_535);
    assert_eq!(u16::from_le_bytes([out[6], out[7]]), 65_535);
}

#[test]
fn hdr_capture_fourcc_policy_gating() {
    let formats = [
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
    ];
    let sdr_allowed: Vec<u32> = formats
        .iter()
        .filter(|f| matches!(f.fourcc, DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888))
        .map(|f| f.fourcc)
        .collect();
    let hdr_allowed: Vec<u32> = formats
        .iter()
        .filter(|f| {
            matches!(f.fourcc, DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888)
                || kylver_gpu::is_hdr_capture_dmabuf_fourcc(f.fourcc)
        })
        .map(|f| f.fourcc)
        .collect();
    assert_eq!(sdr_allowed, vec![DRM_FORMAT_ARGB8888, DRM_FORMAT_XRGB8888]);
    assert_eq!(
        hdr_allowed,
        vec![
            DRM_FORMAT_ARGB8888,
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_XBGR2101010,
            DRM_FORMAT_ABGR16161616F,
        ]
    );
}
