// SPDX-License-Identifier: MIT

use std::io::Cursor;

use image::{ImageFormat, Rgb, RgbImage};
use kylver_core::hdr::{DEFAULT_SDR_WHITE_NITS, PQ_MAX_NITS, linear_to_pq};
use kylver_gpu::f16_to_f32;
use kylver_tokens::{NormalizedRect, WallpaperFit};

use crate::color_management::{SurfacePrimaries, SurfaceTransferFunction};
use crate::wallpaper_hdr::{
    DecodedSource, HdrFitSpec, HdrImage, HdrSpanFitSpec, decode_exr, decode_source_wallpaper,
    fit_hdr_to_output, fit_span_hdr_to_output, try_decode_hdr_png,
};

struct Png16Spec<'a> {
    width: u32,
    height: u32,
    transfer: u8,
    primaries: u8,
    pixels: &'a [[u16; 4]],
    mdcv_max_nits: Option<u32>,
    clli_nits: Option<(u32, u32)>,
}

fn encode_cicp_png16(spec: Png16Spec<'_>) -> Vec<u8> {
    let mut raw = Vec::with_capacity(spec.pixels.len() * 8);
    for px in spec.pixels {
        for ch in px {
            raw.extend_from_slice(&ch.to_be_bytes());
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, spec.width, spec.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Sixteen);
        let mut writer = encoder.write_header().expect("png header");
        writer
            .write_chunk(png::chunk::cICP, &[spec.primaries, spec.transfer, 0, 1])
            .expect("write cICP");
        if let Some(max_lum) = spec.mdcv_max_nits {
            let mut mdcv = [0u8; 24];
            mdcv[16..20].copy_from_slice(&(max_lum * 10_000).to_be_bytes());
            mdcv[20..24].copy_from_slice(&50u32.to_be_bytes());
            writer.write_chunk(png::chunk::mDCV, &mdcv).expect("mDCV");
        }
        if let Some((max_cll, max_fall)) = spec.clli_nits {
            let mut clli = [0u8; 8];
            clli[0..4].copy_from_slice(&(max_cll * 10_000).to_be_bytes());
            clli[4..8].copy_from_slice(&(max_fall * 10_000).to_be_bytes());
            writer.write_chunk(png::chunk::cLLI, &clli).expect("cLLI");
        }
        writer.write_image_data(&raw).expect("png pixels");
    }
    out
}

fn encode_jpeg(img: &RgbImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    img.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Jpeg)
        .expect("encode jpeg");
    bytes
}

fn synthesize_ultrahdr_jpeg(base_rgb: [u8; 3], gain_gray: u8, max_log2: f32) -> Vec<u8> {
    let base_img = RgbImage::from_pixel(4, 4, Rgb(base_rgb));
    let gain_img = RgbImage::from_pixel(2, 2, Rgb([gain_gray, gain_gray, gain_gray]));
    let base_jpg = encode_jpeg(&base_img);
    let gain_jpg = encode_jpeg(&gain_img);

    let xmp = format!(
        "http://ns.adobe.com/xap/1.0/\0<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" hdrgm:Version=\"1.0\" hdrgm:GainMapMin=\"0.0\" hdrgm:GainMapMax=\"{max_log2}\" hdrgm:Gamma=\"1.0\" hdrgm:OffsetSDR=\"0.0\" hdrgm:OffsetHDR=\"0.0\"/></rdf:RDF></x:xmpmeta>"
    );
    let app1_len = (xmp.len() + 2) as u16;
    let mut app1 = vec![0xff, 0xe1];
    app1.extend_from_slice(&app1_len.to_be_bytes());
    app1.extend_from_slice(xmp.as_bytes());

    // MPF APP2 with big-endian TIFF header + IFD (1 entry: 0xb002) + 2 MP entries (32B).
    let mut mpf_payload = Vec::new();
    mpf_payload.extend_from_slice(b"MPF\0");
    mpf_payload.extend_from_slice(b"MM\x00\x2a");
    mpf_payload.extend_from_slice(&8u32.to_be_bytes()); // IFD offset
    mpf_payload.extend_from_slice(&1u16.to_be_bytes()); // 1 entry
    mpf_payload.extend_from_slice(&0xb002u16.to_be_bytes()); // MP Entry tag
    mpf_payload.extend_from_slice(&7u16.to_be_bytes()); // UNDEFINED
    mpf_payload.extend_from_slice(&32u32.to_be_bytes()); // 2 entries * 16B
    mpf_payload.extend_from_slice(&26u32.to_be_bytes()); // entries start at TIFF+26
    mpf_payload.extend_from_slice(&0u32.to_be_bytes()); // next IFD = 0
    // Entry 0 (primary image placeholder).
    mpf_payload.extend_from_slice(&[0u8; 16]);
    // Entry 1 (secondary gain map image): offset filled once lengths are known.
    let entry1_offset_pos = mpf_payload.len() + 8;
    mpf_payload.extend_from_slice(&0u32.to_be_bytes());
    mpf_payload.extend_from_slice(&(gain_jpg.len() as u32).to_be_bytes());
    mpf_payload.extend_from_slice(&0u32.to_be_bytes()); // placeholder rel offset
    mpf_payload.extend_from_slice(&0u32.to_be_bytes());

    let app2_len = (mpf_payload.len() + 2) as u16;
    let app2_header_bytes = 4 + mpf_payload.len();
    let tiff_base_in_file = 2 + app1.len() + 4 + 4;
    let gain_abs_offset = 2 + app1.len() + app2_header_bytes + (base_jpg.len() - 2);
    let rel_offset = (gain_abs_offset - tiff_base_in_file) as u32;
    mpf_payload[entry1_offset_pos..entry1_offset_pos + 4]
        .copy_from_slice(&rel_offset.to_be_bytes());

    let mut out = Vec::new();
    out.extend_from_slice(&base_jpg[0..2]); // SOI
    out.extend_from_slice(&app1);
    out.push(0xff);
    out.push(0xe2);
    out.extend_from_slice(&app2_len.to_be_bytes());
    out.extend_from_slice(&mpf_payload);
    out.extend_from_slice(&base_jpg[2..]);
    out.extend_from_slice(&gain_jpg);
    out
}

#[test]
fn decodes_16bit_cicp_pq_png_preserving_linear_nits_and_metadata() {
    let pq_1000 = (linear_to_pq(1000.0 / PQ_MAX_NITS) * 65_535.0).round() as u16;
    let pq_203 = (linear_to_pq(203.0 / PQ_MAX_NITS) * 65_535.0).round() as u16;
    let png_bytes = encode_cicp_png16(Png16Spec {
        width: 2,
        height: 1,
        transfer: 16,
        primaries: 9,
        pixels: &[[pq_1000, 0, 0, 65_535], [pq_203, pq_203, pq_203, 65_535]],
        mdcv_max_nits: Some(1000),
        clli_nits: Some((1000, 400)),
    });
    let hdr = try_decode_hdr_png(&png_bytes, None)
        .expect("decode pq png")
        .expect("must detect HDR");
    assert_eq!((hdr.width, hdr.height), (2, 1));
    assert_eq!(hdr.color_desc.transfer, SurfaceTransferFunction::ExtLinear);
    assert_eq!(hdr.color_desc.primaries, SurfacePrimaries::Bt2020);
    assert_eq!(hdr.color_desc.max_cll_nits, Some(1000));
    assert!((hdr.color_desc.target_max_lum_nits - 1000.0).abs() < 1.0);
    let r0 = f16_to_f32(hdr.pixels[0]);
    let g0 = f16_to_f32(hdr.pixels[1]);
    let r1 = f16_to_f32(hdr.pixels[4]);
    assert!((r0 - 1000.0).abs() < 2.0, "expected ~1000 nits, got {r0}");
    assert!(g0 < 0.01, "BT.2020 pure red must stay unclipped, g={g0}");
    assert!((r1 - 203.0).abs() < 1.0, "expected ~203 nits, got {r1}");
}

#[test]
fn decodes_16bit_cicp_hlg_png_preserving_hlg_transfer() {
    let png_bytes = encode_cicp_png16(Png16Spec {
        width: 1,
        height: 1,
        transfer: 18,
        primaries: 9,
        pixels: &[[32_768, 16_384, 49_152, 65_535]],
        mdcv_max_nits: Some(1000),
        clli_nits: None,
    });
    let hdr = try_decode_hdr_png(&png_bytes, None)
        .expect("decode hlg png")
        .expect("must detect HLG");
    assert_eq!(hdr.color_desc.transfer, SurfaceTransferFunction::Hlg);
    assert_eq!(hdr.color_desc.primaries, SurfacePrimaries::Bt2020);
    assert!((f16_to_f32(hdr.pixels[0]) - 0.5).abs() < 0.01);
}

#[test]
fn decodes_openexr_linear_half_with_white_luminance_and_sanitizes_bad_values() {
    use exr::prelude::*;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("hdr.exr");
    let img_data = [
        (4.0_f32, 1.0_f32, 1.0_f32, 1.0_f32),
        (f32::NAN, -2.0, 0.0, 1.0),
    ];
    let mut layer = Layer::new(
        (2, 1),
        LayerAttributes::named("main"),
        Encoding::UNCOMPRESSED,
        AnyChannels::sort(SmallVec::from_iter([
            AnyChannel::new("R", FlatSamples::F32(vec![img_data[0].0, img_data[1].0])),
            AnyChannel::new("G", FlatSamples::F32(vec![img_data[0].1, img_data[1].1])),
            AnyChannel::new("B", FlatSamples::F32(vec![img_data[0].2, img_data[1].2])),
            AnyChannel::new("A", FlatSamples::F32(vec![img_data[0].3, img_data[1].3])),
        ])),
    );
    layer.attributes.white_luminance = Some(200.0);
    let doc = Image::from_layer(layer);
    doc.write().to_file(&path).expect("write exr");

    let decoded = decode_exr(&path).expect("decode exr");
    assert_eq!((decoded.width, decoded.height), (2, 1));
    assert_eq!(
        decoded.color_desc.transfer,
        SurfaceTransferFunction::ExtLinear
    );
    let r0 = f16_to_f32(decoded.pixels[0]);
    assert!(
        r0 > 400.0,
        "expected white_luminance-scaled highlight, got {r0}"
    );
    assert_eq!(f16_to_f32(decoded.pixels[4]), 0.0, "NaN must sanitize to 0");
    assert_eq!(
        f16_to_f32(decoded.pixels[5]),
        0.0,
        "negative must clamp to 0"
    );
}

#[test]
fn decode_exr_skips_leading_non_rgb_layer_and_uses_selected_layer_metadata() {
    use exr::prelude::*;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("multilayer.exr");

    let mut depth_layer = Layer::new(
        (4, 4),
        LayerAttributes::named("depth"),
        Encoding::UNCOMPRESSED,
        AnyChannels::sort(SmallVec::from_iter([AnyChannel::new(
            "Z",
            FlatSamples::F32(vec![1.0; 16]),
        )])),
    );
    depth_layer.attributes.white_luminance = Some(10.0);

    let mut color_layer = Layer::new(
        (2, 1),
        LayerAttributes::named("beauty"),
        Encoding::UNCOMPRESSED,
        AnyChannels::sort(SmallVec::from_iter([
            AnyChannel::new("R", FlatSamples::F32(vec![2.0, 0.5])),
            AnyChannel::new("G", FlatSamples::F32(vec![2.0, 0.5])),
            AnyChannel::new("B", FlatSamples::F32(vec![2.0, 0.5])),
        ])),
    );
    color_layer.attributes.white_luminance = Some(250.0);

    let doc = Image::empty(ImageAttributes::with_size((4, 4)))
        .with_layer(depth_layer)
        .with_layer(color_layer);
    doc.write().to_file(&path).expect("write multilayer exr");

    let decoded = decode_exr(&path).expect("decode multilayer exr");
    assert_eq!((decoded.width, decoded.height), (2, 1));
    assert_eq!(decoded.pixels.len(), 2 * 4);
    assert!((f16_to_f32(decoded.pixels[0]) - 500.0).abs() < 2.0);
    assert!((f16_to_f32(decoded.pixels[3]) - 1.0).abs() < 0.01);
    assert!((f16_to_f32(decoded.pixels[4]) - 125.0).abs() < 1.0);
    assert!((f16_to_f32(decoded.pixels[7]) - 1.0).abs() < 0.01);
    assert_eq!(decoded.color_desc.max_cll_nits, Some(500));
}

#[test]
fn decode_exr_rejects_file_without_readable_rgb_layer() {
    use exr::prelude::*;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("depth_only.exr");
    let layer = Layer::new(
        (2, 2),
        LayerAttributes::named("depth"),
        Encoding::UNCOMPRESSED,
        AnyChannels::sort(SmallVec::from_iter([AnyChannel::new(
            "Z",
            FlatSamples::F32(vec![1.0; 4]),
        )])),
    );
    Image::from_layer(layer)
        .write()
        .to_file(&path)
        .expect("write depth exr");

    let err = decode_exr(&path).expect_err("depth-only EXR must fail");
    assert!(
        err.contains("no readable RGB layer"),
        "unexpected error: {err}"
    );
}

#[test]
fn decodes_ultrahdr_jpeg_with_xmp_and_mpf_gain_map() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("ultra.jpg");
    let bytes = synthesize_ultrahdr_jpeg([255, 255, 255], 255, 2.0);
    std::fs::write(&path, &bytes).expect("write ultra.jpg");

    let DecodedSource::Hdr(hdr) = decode_source_wallpaper(&path).expect("decode ultrahdr") else {
        panic!("expected DecodedSource::Hdr for Ultra HDR JPEG");
    };
    assert_eq!((hdr.width, hdr.height), (4, 4));
    assert_eq!(hdr.color_desc.transfer, SurfaceTransferFunction::ExtLinear);
    let r0 = f16_to_f32(hdr.pixels[0]);
    let expected = DEFAULT_SDR_WHITE_NITS * 4.0;
    assert!(
        (r0 - expected).abs() < 25.0,
        "expected ~{expected} nits from 2-stop gain map, got {r0}"
    );
}

#[test]
fn decodes_10bit_hdr_avif_when_avifdec_and_avifenc_available() {
    let has_tools = std::process::Command::new("avifenc")
        .arg("--version")
        .output()
        .is_ok()
        && std::process::Command::new("avifdec")
            .arg("--version")
            .output()
            .is_ok();
    if !has_tools {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let png_path = dir.path().join("in.png");
    let avif_path = dir.path().join("hdr.avif");
    let pq_1000 = (linear_to_pq(1000.0 / PQ_MAX_NITS) * 65_535.0).round() as u16;
    let png_bytes = encode_cicp_png16(Png16Spec {
        width: 8,
        height: 8,
        transfer: 16,
        primaries: 9,
        pixels: &vec![[pq_1000, pq_1000, pq_1000, 65_535]; 64],
        mdcv_max_nits: Some(1000),
        clli_nits: Some((1000, 1000)),
    });
    std::fs::write(&png_path, png_bytes).expect("write in.png");
    let status = std::process::Command::new("avifenc")
        .args(["-d", "10", "--cicp", "9/16/0", "--lossless"])
        .arg(&png_path)
        .arg(&avif_path)
        .status()
        .expect("run avifenc");
    assert!(status.success());

    let DecodedSource::Hdr(hdr) = decode_source_wallpaper(&avif_path).expect("decode avif") else {
        panic!("expected DecodedSource::Hdr for 10-bit PQ AVIF");
    };
    assert_eq!((hdr.width, hdr.height), (8, 8));
    let r = f16_to_f32(hdr.pixels[0]);
    assert!(
        (r - 1000.0).abs() < 40.0,
        "expected ~1000 nits from 10-bit PQ AVIF, got {r}"
    );
}

#[test]
fn hdr_resize_averages_in_linear_light() {
    use kylver_core::hdr::f32_to_f16_bits;
    let hi = f32_to_f16_bits(4000.0);
    let lo = f32_to_f16_bits(0.0);
    let one = f32_to_f16_bits(1.0);
    let src = HdrImage {
        width: 2,
        height: 2,
        pixels: vec![
            hi, hi, hi, one, lo, lo, lo, one, lo, lo, lo, one, lo, lo, lo, one,
        ],
        color_desc: crate::wallpaper_hdr::linear_bt2020_hdr_desc(4000.0, 4000.0, 0.0),
    };
    let down = fit_hdr_to_output(
        &src,
        HdrFitSpec {
            fit: WallpaperFit::Stretch,
            out_size: (1, 1),
            bg_rgba: [0, 0, 0, 255],
        },
    );
    let avg_r = f16_to_f32(down[0]);
    assert!(
        (avg_r - 1000.0).abs() < 5.0,
        "linear downsample of 4000/0/0/0 must yield 1000 nits, got {avg_r}"
    );
}

#[test]
fn hdr_fit_and_span_modes_cover_all_outputs() {
    use kylver_core::hdr::f32_to_f16_bits;
    let hi = f32_to_f16_bits(4000.0);
    let lo = f32_to_f16_bits(0.0);
    let one = f32_to_f16_bits(1.0);
    let wide = HdrImage {
        width: 4,
        height: 2,
        pixels: vec![
            hi, lo, lo, one, hi, lo, lo, one, lo, lo, hi, one, lo, lo, hi, one, hi, lo, lo, one,
            hi, lo, lo, one, lo, lo, hi, one, lo, lo, hi, one,
        ],
        color_desc: crate::wallpaper_hdr::linear_bt2020_hdr_desc(4000.0, 4000.0, 0.0),
    };
    for fit in [
        WallpaperFit::Cover,
        WallpaperFit::Contain,
        WallpaperFit::Stretch,
        WallpaperFit::Center,
    ] {
        let out = fit_hdr_to_output(
            &wide,
            HdrFitSpec {
                fit,
                out_size: (4, 4),
                bg_rgba: [0, 0, 0, 255],
            },
        );
        assert_eq!(out.len(), 4 * 4 * 4);
    }
    let left = fit_span_hdr_to_output(
        &wide,
        HdrSpanFitSpec {
            output_crop: NormalizedRect::new(0.0, 0.0, 0.5, 1.0),
            bbox_size: (4.0, 2.0),
            fit: WallpaperFit::Cover,
            out_size: (2, 2),
            bg_rgba: [0, 0, 0, 255],
        },
    );
    let right = fit_span_hdr_to_output(
        &wide,
        HdrSpanFitSpec {
            output_crop: NormalizedRect::new(0.5, 0.0, 0.5, 1.0),
            bbox_size: (4.0, 2.0),
            fit: WallpaperFit::Cover,
            out_size: (2, 2),
            bg_rgba: [0, 0, 0, 255],
        },
    );
    assert!(f16_to_f32(left[0]) > 3000.0);
    assert!(f16_to_f32(right[2]) > 3000.0);
}

fn cicp_chunk_bytes(primaries: u8, transfer: u8) -> Vec<u8> {
    let mut dummy = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut dummy, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("dummy header");
        writer
            .write_chunk(png::chunk::cICP, &[primaries, transfer, 0, 1])
            .expect("cICP");
        writer.write_image_data(&[0, 0, 0]).expect("dummy pixel");
    }
    let mut pos = 8;
    while pos + 8 <= dummy.len() {
        let len = u32::from_be_bytes(dummy[pos..pos + 4].try_into().expect("len")) as usize;
        let end = pos + 12 + len;
        if &dummy[pos + 4..pos + 8] == b"cICP" {
            return dummy[pos..end].to_vec();
        }
        pos = end;
    }
    panic!("cICP chunk missing");
}

#[test]
fn decodes_indexed_and_trns_cicp_pq_pngs_using_expanded_frame_layout() {
    let pq_1000 = (linear_to_pq(1000.0 / PQ_MAX_NITS) * 255.0).round() as u8;
    let mut indexed_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut indexed_bytes, 2, 1);
        encoder.set_color(png::ColorType::Indexed);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_palette(vec![pq_1000, 0, 0, 0, 0, pq_1000]);
        encoder.set_trns(vec![255, 128]);
        let mut writer = encoder.write_header().expect("indexed header");
        writer.write_image_data(&[0, 1]).expect("indexed pixels");
    }
    let cicp = cicp_chunk_bytes(9, 16);
    indexed_bytes.splice(33..33, cicp);
    let idx_hdr = try_decode_hdr_png(&indexed_bytes, None)
        .expect("decode indexed pq png")
        .expect("must detect HDR");
    assert_eq!((idx_hdr.width, idx_hdr.height), (2, 1));
    assert!(f16_to_f32(idx_hdr.pixels[0]) > 900.0);
    assert!((f16_to_f32(idx_hdr.pixels[3]) - 1.0).abs() < 0.01);
    assert!(f16_to_f32(idx_hdr.pixels[6]) > 900.0);
    assert!((f16_to_f32(idx_hdr.pixels[7]) - (128.0 / 255.0)).abs() < 0.01);

    let mut trns_rgb_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut trns_rgb_bytes, 2, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_trns(vec![0, 0, 0, 0, 0, 0]);
        let mut writer = encoder.write_header().expect("rgb trns header");
        writer
            .write_chunk(png::chunk::cICP, &[9, 16, 0, 1])
            .expect("cICP");
        writer
            .write_image_data(&[0, 0, 0, pq_1000, 0, 0])
            .expect("rgb trns pixels");
    }
    let trns_hdr = try_decode_hdr_png(&trns_rgb_bytes, None)
        .expect("decode rgb tRNS pq png")
        .expect("must detect HDR");
    assert_eq!(f16_to_f32(trns_hdr.pixels[3]), 0.0);
    assert!(f16_to_f32(trns_hdr.pixels[4]) > 900.0);
    assert!((f16_to_f32(trns_hdr.pixels[7]) - 1.0).abs() < 0.01);
}

#[test]
fn hlg_letterbox_fill_uses_diffuse_white_and_respects_source_primaries() {
    use kylver_core::hdr::f32_to_f16_bits;
    let src = HdrImage {
        width: 2,
        height: 1,
        pixels: vec![f32_to_f16_bits(0.0); 8],
        color_desc: crate::color_management::SurfaceColorDescription {
            transfer: SurfaceTransferFunction::Hlg,
            primaries: SurfacePrimaries::Rec709,
            ..crate::color_management::SurfaceColorDescription::default()
        },
    };
    let white_bg = fit_hdr_to_output(
        &src,
        HdrFitSpec {
            fit: WallpaperFit::Contain,
            out_size: (4, 4),
            bg_rgba: [255, 255, 255, 255],
        },
    );
    let wr = f16_to_f32(white_bg[0]);
    assert!(
        (wr - 0.75).abs() < 0.02,
        "HLG diffuse white fill must be ~0.75, got {wr}"
    );

    let red_bg = fit_hdr_to_output(
        &src,
        HdrFitSpec {
            fit: WallpaperFit::Contain,
            out_size: (4, 4),
            bg_rgba: [255, 0, 0, 255],
        },
    );
    assert!(f16_to_f32(red_bg[0]) > 0.4);
    assert!(
        f16_to_f32(red_bg[1]) < 0.01,
        "Rec.709 HLG fill must keep pure red without BT.2020 shift, got g={}",
        f16_to_f32(red_bg[1])
    );
}

#[test]
fn classify_avifdec_status_treats_timeout_127_as_missing_tool() {
    use std::os::unix::process::ExitStatusExt;
    let path = std::path::Path::new("sample.avif");
    let st_127 = std::process::ExitStatus::from_raw(127 << 8);
    let st_1 = std::process::ExitStatus::from_raw(1 << 8);
    assert_eq!(
        crate::wallpaper_hdr::classify_avifdec_status(Ok(st_127), true, path),
        Ok(false)
    );
    assert!(crate::wallpaper_hdr::classify_avifdec_status(Ok(st_127), false, path).is_err());
    assert!(crate::wallpaper_hdr::classify_avifdec_status(Ok(st_1), true, path).is_err());
}
