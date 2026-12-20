// SPDX-License-Identifier: MIT

//! Tests for HDR capture DMA-BUF formats, pairwise `CaptureColorTransform`, `read_region_f16_sync`,
//! verbatim `CapturePixelFormat::Rgb10a2Raw`, and `encode_blit_to_texture`.

use super::super::{
    AsyncCaptureReadback, CaptureBlitStrategy, CaptureColorTransform, CaptureCropRect,
    CapturePixelFormat, DmabufCaptureBlitter, HdrCaptureTonemapParams,
    capture_dmabuf_formats_from_modifiers, is_hdr_capture_dmabuf_fourcc,
    is_supported_capture_dmabuf_fourcc, select_capture_blit_plan,
};
use super::capture_context;
use crate::compositor::f16_to_f32;
use crate::device::DrmFormatModifier;
use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR};
use crate::error::GpuError;
use crate::format_table::{
    DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB2101010,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB2101010,
    fourcc_to_client_format,
};
use kylver_core::hdr::{decode_sdr_eotf_scalar, linear_to_pq};
use kylver_tokens::hdr::SdrEotfMode;

fn f32_to_f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = (bits >> 16) & 0x8000;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x007f_ffff;
    if exp >= 31 {
        return (sign | 0x7c00) as u16;
    }
    if exp <= 0 {
        return sign as u16;
    }
    (sign | ((exp as u32) << 10) | (mant >> 13)) as u16
}

fn upload_f16_texture(
    ctx: &crate::VulkanHostContext,
    (w, h): (u32, u32),
    pixels: &[[f32; 4]],
) -> wgpu::Texture {
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-capture-src-f16"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let mut raw = Vec::with_capacity(pixels.len() * 8);
    for px in pixels {
        for &c in px {
            raw.extend_from_slice(&f32_to_f16_bits(c).to_le_bytes());
        }
    }
    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &raw,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(w * 8),
            rows_per_image: Some(h),
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    tex
}

#[test]
fn hdr_capture_formats_order_and_pairwise_transform_matrix() {
    let probed: Vec<DrmFormatModifier> = [
        DRM_FORMAT_XBGR16161616F,
        DRM_FORMAT_ABGR16161616F,
        DRM_FORMAT_ABGR2101010,
        DRM_FORMAT_XBGR2101010,
        DRM_FORMAT_ARGB2101010,
        DRM_FORMAT_XRGB2101010,
        DRM_FORMAT_ARGB8888,
    ]
    .into_iter()
    .map(|fourcc| DrmFormatModifier {
        fourcc,
        modifier: DRM_FORMAT_MOD_LINEAR,
        sampleable: true,
        renderable: true,
    })
    .collect();
    let advertised: Vec<u32> = capture_dmabuf_formats_from_modifiers(&probed, true)
        .into_iter()
        .map(|f| f.fourcc)
        .collect();
    assert_eq!(
        advertised,
        vec![
            DRM_FORMAT_ARGB8888,
            DRM_FORMAT_XBGR2101010,
            DRM_FORMAT_ABGR2101010,
            DRM_FORMAT_ABGR16161616F,
            DRM_FORMAT_XBGR16161616F,
        ],
        "SDR must appear first and XR30/AR30 must be strictly excluded"
    );
    assert!(is_hdr_capture_dmabuf_fourcc(DRM_FORMAT_XBGR2101010));
    assert!(!is_supported_capture_dmabuf_fourcc(DRM_FORMAT_XRGB2101010));
    assert!(!is_supported_capture_dmabuf_fourcc(DRM_FORMAT_ARGB2101010));

    let usages = wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING;
    let ab4h = fourcc_to_client_format(DRM_FORMAT_ABGR16161616F).expect("AB4H");
    let xb4h = fourcc_to_client_format(DRM_FORMAT_XBGR16161616F).expect("XB4H");
    let xb30 = fourcc_to_client_format(DRM_FORMAT_XBGR2101010).expect("XB30");
    let ab8 = fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("AB24");

    let p_ab4h =
        select_capture_blit_plan(wgpu::TextureFormat::Rgba16Float, usages, ab4h, true, true)
            .expect("f16 -> AB4H");
    assert_eq!(p_ab4h.strategy, CaptureBlitStrategy::DirectCopy);
    assert_eq!(p_ab4h.color_transform, CaptureColorTransform::PassThrough);

    let p_xb4h =
        select_capture_blit_plan(wgpu::TextureFormat::Rgba16Float, usages, xb4h, true, true)
            .expect("f16 -> XB4H");
    assert_eq!(p_xb4h.strategy, CaptureBlitStrategy::ShaderBlit);
    assert_eq!(p_xb4h.color_transform, CaptureColorTransform::PassThrough);
    assert!(p_xb4h.force_opaque);

    let p_xb30 =
        select_capture_blit_plan(wgpu::TextureFormat::Rgba16Float, usages, xb30, true, true)
            .expect("f16 -> XB30");
    assert_eq!(p_xb30.color_transform, CaptureColorTransform::HdrToPq10);
    assert_eq!(p_xb30.strategy, CaptureBlitStrategy::ShaderBlit);

    let p_sdr = select_capture_blit_plan(wgpu::TextureFormat::Rgba16Float, usages, ab8, true, true)
        .expect("f16 -> AB24");
    assert_eq!(
        p_sdr.color_transform,
        CaptureColorTransform::HdrToSdrTonemap
    );

    // 8-bit -> HDR must be rejected.
    assert!(matches!(
        select_capture_blit_plan(wgpu::TextureFormat::Rgba8Unorm, usages, xb30, true, true),
        Err(GpuError::DmabufImport(_))
    ));
    assert!(matches!(
        select_capture_blit_plan(wgpu::TextureFormat::Rgba8Unorm, usages, ab4h, true, true),
        Err(GpuError::DmabufImport(_))
    ));
    // 8-bit from_wgpu_format must never return Rgb10a2Raw.
    assert!(CapturePixelFormat::from_wgpu_format(wgpu::TextureFormat::Rgb10a2Unorm).is_err());
    assert_eq!(
        CapturePixelFormat::from_wgpu_hdr10_format(wgpu::TextureFormat::Rgb10a2Unorm)
            .expect("hdr10 format"),
        CapturePixelFormat::Rgb10a2Raw
    );
}

#[test]
fn read_region_f16_sync_and_hdr_capture_blit_tonemap_and_raw_pq10_round_trip() {
    let ctx = capture_context();
    let mut readback = AsyncCaptureReadback::new();
    let mut blitter = DmabufCaptureBlitter::new();
    let codes = [10_u8, 20, 30, 255];
    let eotf = SdrEotfMode::Gamma22;
    let white = 203.0_f32;
    let mut pixels = Vec::with_capacity(19 * 4);
    for row in 0..4 {
        for col in 0..19 {
            let c = codes[(col + row) % codes.len()];
            let nits = decode_sdr_eotf_scalar(f32::from(c) / 255.0, eotf) * white;
            pixels.push([nits, nits, nits, 1.0]);
        }
    }
    let src = upload_f16_texture(&ctx, (19, 4), &pixels);
    let crop = CaptureCropRect::new(2, 1, 17, 2); // unaligned 17 * 8 = 136 bytes
    let f16 = readback
        .read_region_f16_sync(&ctx, &src, wgpu::TextureFormat::Rgba16Float, (19, 4), crop)
        .expect("f16 sync readback");
    assert_eq!((f16.width, f16.height), (17, 2));
    assert_eq!(f16.rgba_f16.len(), 17 * 2 * 4);
    let got_nits = f16_to_f32(f16.rgba_f16[0]);
    let exp_nits = pixels[19 + 2][0];
    assert!(
        (got_nits - exp_nits).abs() < 0.5,
        "f16 crop origin mismatch: got {got_nits}, expected {exp_nits}"
    );

    // Non-blocking encode_blit_to_texture into both AB24 (HdrToSdrTonemap) and XB30 (HdrToPq10)
    // inside ONE CommandEncoder without clobbering uniforms!
    let dst_sdr = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-cap-sdr"),
        size: wgpu::Extent3d {
            width: 17,
            height: 2,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let dst_pq = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-cap-pq"),
        size: wgpu::Extent3d {
            width: 17,
            height: 2,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgb10a2Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let ab8 = fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("AB24");
    let xb30 = fourcc_to_client_format(DRM_FORMAT_XBGR2101010).expect("XB30");
    let params = HdrCaptureTonemapParams::from_eotf(white, white, eotf);
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-cap-dual-enc"),
        });
    let _ = blitter
        .encode_blit_to_texture(
            &ctx,
            &mut enc,
            &src,
            wgpu::TextureFormat::Rgba16Float,
            (19, 4),
            crop,
            &dst_sdr,
            ab8,
            Some(params),
        )
        .expect("encode HdrToSdrTonemap");
    let _ = blitter
        .encode_blit_to_texture(
            &ctx,
            &mut enc,
            &src,
            wgpu::TextureFormat::Rgba16Float,
            (19, 4),
            crop,
            &dst_pq,
            xb30,
            Some(params),
        )
        .expect("encode HdrToPq10");
    let t_sdr = readback
        .encode_copy(
            &ctx,
            &mut enc,
            &dst_sdr,
            wgpu::TextureFormat::Rgba8Unorm,
            (17, 2),
            CaptureCropRect::full(17, 2),
        )
        .expect("copy sdr");
    let t_pq = readback
        .encode_copy_raw_pq10(
            &ctx,
            &mut enc,
            &dst_pq,
            wgpu::TextureFormat::Rgb10a2Unorm,
            (17, 2),
            CaptureCropRect::full(17, 2),
        )
        .expect("copy raw pq10");
    let sub = ctx.queue().submit([enc.finish()]);
    readback.begin_map(t_sdr);
    readback.begin_map(t_pq);
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        })
        .expect("wait");
    let res_sdr = readback
        .try_poll_ready(&ctx)
        .expect("poll sdr")
        .expect("ready");
    let res_pq = readback
        .try_poll_ready(&ctx)
        .expect("poll pq")
        .expect("ready");
    assert_eq!(res_sdr.pixel_format, CapturePixelFormat::Rgba8Opaque);
    assert_eq!(res_pq.pixel_format, CapturePixelFormat::Rgb10a2Raw);

    for col in 0..17 {
        let exp = codes[(col + 3) % codes.len()];
        let got = res_sdr.rgba[col * 4];
        assert!(
            got.abs_diff(exp) <= 1,
            "HdrToSdrTonemap col {col}: expected {exp}, got {got}"
        );
        // Verify verbatim 10-bit PQ word preserves the upper 6 bits of Blue (byte 3 != 255).
        let word = u32::from_le_bytes(res_pq.rgba[col * 4..col * 4 + 4].try_into().expect("4B"));
        let b10 = (word >> 20) & 0x3ff;
        let exp_pq =
            (linear_to_pq(decode_sdr_eotf_scalar(f32::from(exp) / 255.0, eotf) * white / 10_000.0)
                * 1023.0)
                .round() as u32;
        assert!(
            b10.abs_diff(exp_pq) <= 2,
            "Rgb10a2Raw col {col}: blue 10-bit expected {exp_pq}, got {b10} (word={word:#010x})"
        );
        assert_eq!(word >> 30, 3, "XB30 alpha must be 2-bit opaque 3");
    }
}

#[test]
fn hdr_capture_blit_srgb_piecewise_and_xb4h_opaque_alpha() {
    let ctx = capture_context();
    let mut readback = AsyncCaptureReadback::new();
    let mut blitter = DmabufCaptureBlitter::new();
    let codes = [10_u8, 20, 30, 255];
    let white = 203.0_f32;
    let eotf = SdrEotfMode::SrgbPiecewise;
    let srgb_pixels: Vec<[f32; 4]> = codes
        .iter()
        .map(|&c| {
            let nits = decode_sdr_eotf_scalar(f32::from(c) / 255.0, eotf) * white;
            [nits, nits, nits, 1.0]
        })
        .collect();
    let src_srgb = upload_f16_texture(&ctx, (4, 1), &srgb_pixels);
    let dst_sdr = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-cap-srgb-pw"),
        size: wgpu::Extent3d {
            width: 4,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let ab8 = fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("AB24");
    let _plan = blitter
        .blit_to_texture(
            &ctx,
            &src_srgb,
            wgpu::TextureFormat::Rgba16Float,
            (4, 1),
            CaptureCropRect::full(4, 1),
            &dst_sdr,
            ab8,
            Some(HdrCaptureTonemapParams::from_eotf(white, white, eotf)),
        )
        .expect("SrgbPiecewise HdrToSdrTonemap");
    let out_sdr = readback
        .read_region_sync(
            &ctx,
            &dst_sdr,
            wgpu::TextureFormat::Rgba8Unorm,
            (4, 1),
            CaptureCropRect::full(4, 1),
        )
        .expect("readback sdr");
    for (i, &exp) in codes.iter().enumerate() {
        let got = out_sdr.rgba[i * 4];
        assert!(
            got.abs_diff(exp) <= 1,
            "HdrToSdrTonemap SrgbPiecewise idx {i}: expected {exp}, got {got}"
        );
    }

    // GPU XB4H opaque ShaderBlit must force alpha = 1.0 even when source alpha = 0.25.
    let src_alpha = upload_f16_texture(&ctx, (4, 2), &[[100.0, 200.0, 300.0, 0.25]; 8]);
    let dst_xb4h = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("hdr-cap-xb4h"),
        size: wgpu::Extent3d {
            width: 4,
            height: 2,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let xb4h = fourcc_to_client_format(DRM_FORMAT_XBGR16161616F).expect("XB4H");
    let plan_xb4h = blitter
        .blit_to_texture(
            &ctx,
            &src_alpha,
            wgpu::TextureFormat::Rgba16Float,
            (4, 2),
            CaptureCropRect::full(4, 2),
            &dst_xb4h,
            xb4h,
            None,
        )
        .expect("XB4H ShaderBlit");
    assert_eq!(plan_xb4h.strategy, CaptureBlitStrategy::ShaderBlit);
    assert!(plan_xb4h.force_opaque);
    let out_xb4h = readback
        .read_region_f16_sync(
            &ctx,
            &dst_xb4h,
            wgpu::TextureFormat::Rgba16Float,
            (4, 2),
            CaptureCropRect::full(4, 2),
        )
        .expect("readback xb4h");
    assert!(
        (f16_to_f32(out_xb4h.rgba_f16[0]) - 100.0).abs() < 0.5
            && (f16_to_f32(out_xb4h.rgba_f16[3]) - 1.0).abs() < 1e-3,
        "XB4H ShaderBlit must force alpha = 1.0 and preserve RGB"
    );
}
