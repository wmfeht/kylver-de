// SPDX-License-Identifier: MIT

use std::io::Cursor;

use kylver_gpu::{CapturePixelFormat, CaptureReadbackF16Result, CaptureReadbackResult};
use kylver_tokens::hdr::{ScreenshotColorMode, SdrEotfMode};

use super::super::hdr_png::{HdrScreenshotParams, encode_hdr_screenshot_pair, encode_rgba8_png};

fn sdr_only_params(sdr_oetf: SdrEotfMode) -> HdrScreenshotParams {
    HdrScreenshotParams {
        mode: ScreenshotColorMode::SdrOnly,
        sdr_white_nits: 203.0,
        sdr_oetf,
        display_peak_nits: 1000.0,
        display_min_nits: 0.0,
    }
}

fn solid_f16_frame() -> CaptureReadbackF16Result {
    CaptureReadbackF16Result {
        width: 2,
        height: 2,
        rgba_f16: vec![0x3c00_u16; 16],
    }
}

fn read_png_color_tags(bytes: &[u8]) -> (Option<png::SrgbRenderingIntent>, Option<u32>) {
    let dec = png::Decoder::new(Cursor::new(bytes))
        .read_info()
        .expect("read png info");
    (
        dec.info().srgb,
        dec.info().gama_chunk.map(png::ScaledFloat::into_scaled),
    )
}

#[test]
fn sdr_png_color_metadata_tags_oetf_variants() {
    let dir = tempfile::tempdir().expect("tempdir");
    let frame = solid_f16_frame();
    let cases = [
        (
            "meta_srgb.png",
            SdrEotfMode::SrgbPiecewise,
            Some(png::SrgbRenderingIntent::Perceptual),
            None,
        ),
        ("meta_g22.png", SdrEotfMode::Gamma22, None, Some(45_455)),
        ("meta_g24.png", SdrEotfMode::Gamma24, None, Some(41_667)),
        (
            "meta_bt1886.png",
            SdrEotfMode::Bt1886 {
                min_lum: 0.2,
                max_lum: 100.0,
            },
            None,
            Some(41_667),
        ),
        (
            "meta_custom.png",
            SdrEotfMode::Custom { gamma: 2.0 },
            None,
            Some(50_000),
        ),
        (
            "meta_custom_nan.png",
            SdrEotfMode::Custom { gamma: f32::NAN },
            None,
            Some(45_455),
        ),
    ];

    for (name, oetf, exp_srgb, exp_gamma) in cases {
        let path = dir.path().join(name);
        let _ =
            encode_hdr_screenshot_pair(path.clone(), &frame, None, sdr_only_params(oetf), false)
                .expect("encode sdr metadata");
        let bytes = std::fs::read(&path).expect("read png");
        assert_eq!(read_png_color_tags(&bytes), (exp_srgb, exp_gamma), "{name}");
    }
}

#[test]
fn sdr_bypass_and_raw_encode_emit_srgb_metadata_and_reject_bad_len() {
    let dir = tempfile::tempdir().expect("tempdir");
    let frame = solid_f16_frame();
    let bypass_path = dir.path().join("meta_bypass.png");
    let bypass = CaptureReadbackResult {
        width: 2,
        height: 2,
        rgba: vec![255; 16],
        pixel_format: CapturePixelFormat::Rgba8Opaque,
    };
    let _ = encode_hdr_screenshot_pair(
        bypass_path.clone(),
        &frame,
        Some(bypass),
        sdr_only_params(SdrEotfMode::Gamma22),
        false,
    )
    .expect("encode bypass");
    let bypass_bytes = std::fs::read(&bypass_path).expect("read bypass");
    assert_eq!(
        read_png_color_tags(&bypass_bytes),
        (Some(png::SrgbRenderingIntent::Perceptual), None)
    );

    let raw_png = encode_rgba8_png(vec![128; 16], 2, 2).expect("raw encode");
    assert_eq!(
        read_png_color_tags(&raw_png),
        (Some(png::SrgbRenderingIntent::Perceptual), None)
    );
    assert!(encode_rgba8_png(vec![0; 4], 2, 2).is_err());
}
