// SPDX-License-Identifier: MIT

//! Stateful pixel tests: reuse the same blitter across format and GPU reset transitions.
use super::super::{CaptureBlitPlan, CaptureBlitStrategy, DmabufCaptureBlitter};
use super::pixels::{self, read_raw_texture_bytes};
use super::{CaptureCropRect, VulkanHostContext};
use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888};
use crate::format_table::{ClientFormatInfo, DRM_FORMAT_XRGB8888, fourcc_to_client_format};

pub(super) struct RgbaBlits<'a> {
    ctx: &'a VulkanHostContext,
    size: (u32, u32),
    expected: pixels::CropPixels,
    blitter: DmabufCaptureBlitter,
    src: wgpu::Texture,
    bytes: Vec<u8>,
}

impl<'a> RgbaBlits<'a> {
    pub(super) fn new(ctx: &'a VulkanHostContext, size: (u32, u32), crop: CaptureCropRect) -> Self {
        let expected = pixels::CropPixels {
            crop,
            src_w: size.0,
        };
        let (src, bytes) = pixels::rgba_pattern(ctx, size);
        let blitter = DmabufCaptureBlitter::new();
        Self {
            ctx,
            size,
            expected,
            blitter,
            src,
            bytes,
        }
    }

    fn blit(
        &mut self,
        dst: &wgpu::Texture,
        format: ClientFormatInfo,
    ) -> Result<CaptureBlitPlan, crate::error::GpuError> {
        self.blitter.blit_to_texture(
            self.ctx,
            &self.src,
            wgpu::TextureFormat::Rgba8Unorm,
            self.size,
            self.expected.crop,
            dst,
            format,
            None,
        )
    }

    fn blit_new(
        &mut self,
        label: &str,
        format: wgpu::TextureFormat,
        fourcc: u32,
    ) -> (wgpu::Texture, CaptureBlitPlan) {
        let texture = pixels::destination(self.ctx, self.expected.crop, label, format);
        let info = fourcc_to_client_format(fourcc).expect("8-bit destination format");
        let plan = self.blit(&texture, info).expect("blit to new destination");
        (texture, plan)
    }

    pub(super) fn check_copy_and_swizzle(&mut self) -> (wgpu::Texture, wgpu::Texture) {
        let crop = self.expected.crop;
        // 1. DirectCopy path: Rgba8Unorm -> ABGR8888 (Rgba8Unorm, non-opaque).
        let (dst_abgr, plan_direct) = self.blit_new(
            "capture-blit-dst-abgr",
            wgpu::TextureFormat::Rgba8Unorm,
            DRM_FORMAT_ABGR8888,
        );
        assert_eq!(plan_direct.strategy, CaptureBlitStrategy::DirectCopy);

        // Read raw bytes (without forcing alpha) to verify exact byte copy.
        let direct_raw = read_raw_texture_bytes(self.ctx, &dst_abgr, crop);
        self.expected
            .compare(&self.bytes, &direct_raw)
            .assert_direct_copy();

        // 2. ShaderBlit path: Rgba8Unorm -> XRGB8888 (Bgra8Unorm + force_opaque).
        let (dst_xrgb, plan_xrgb) = self.blit_new(
            "capture-blit-dst-xrgb",
            wgpu::TextureFormat::Bgra8Unorm,
            DRM_FORMAT_XRGB8888,
        );
        assert_eq!(plan_xrgb.strategy, CaptureBlitStrategy::ShaderBlit);
        assert!(plan_xrgb.force_opaque);

        let xrgb_raw = read_raw_texture_bytes(self.ctx, &dst_xrgb, crop);
        self.expected
            .compare(&self.bytes, &xrgb_raw)
            .assert_opaque_swizzle();

        (dst_abgr, dst_xrgb)
    }

    pub(super) fn check_alpha_after_reset(&mut self, dst_xrgb: &wgpu::Texture) {
        let crop = self.expected.crop;
        // 3. Reset pipelines on GPU_LOST and verify ARGB8888 preserves alpha = 64.
        self.blitter.reset_for_gpu_lost();
        let argb_info = fourcc_to_client_format(DRM_FORMAT_ARGB8888).expect("AR24");
        let plan_argb = self
            .blit(dst_xrgb, argb_info)
            .expect("ShaderBlit ARGB8888 after reset");
        assert_eq!(plan_argb.strategy, CaptureBlitStrategy::ShaderBlit);
        assert!(!plan_argb.force_opaque);

        let argb_raw = read_raw_texture_bytes(self.ctx, dst_xrgb, crop);
        self.expected
            .compare(&self.bytes, &argb_raw)
            .assert_preserved_alpha();
    }
}

pub(super) fn check_srgb_ramps(ctx: &VulkanHostContext, size: (u32, u32), crop: CaptureCropRect) {
    let expected = pixels::CropPixels {
        crop,
        src_w: size.0,
    };
    let (rgba_srgb_bytes, bgra_srgb_bytes) = pixels::srgb_ramps(size);
    let (src_bgra_srgb, src_rgba_srgb) =
        pixels::srgb_sources(ctx, size, &bgra_srgb_bytes, &rgba_srgb_bytes);

    let dst_bgra = pixels::destination(
        ctx,
        crop,
        "capture-blit-dst-bgra8-unorm-srgb-test",
        wgpu::TextureFormat::Bgra8Unorm,
    );

    let mut blitter = DmabufCaptureBlitter::new();
    let mut blit = |src: &wgpu::Texture, src_format, dst_format| {
        let plan = blitter
            .blit_to_texture(
                ctx, src, src_format, size, crop, &dst_bgra, dst_format, None,
            )
            .expect("sRGB ShaderBlit");
        assert_eq!(plan.strategy, CaptureBlitStrategy::ShaderBlit);
        assert!(plan.encode_srgb);
        plan
    };

    // 1. Bgra8UnormSrgb -> XRGB8888 (Bgra8Unorm + encode_srgb + force_opaque).
    let xrgb_info = fourcc_to_client_format(DRM_FORMAT_XRGB8888).expect("XR24");
    let plan_bgra = blit(
        &src_bgra_srgb,
        wgpu::TextureFormat::Bgra8UnormSrgb,
        xrgb_info,
    );
    assert!(plan_bgra.force_opaque);

    let out_bgra = read_raw_texture_bytes(ctx, &dst_bgra, crop);
    expected
        .compare(&bgra_srgb_bytes, &out_bgra)
        .assert_opaque_srgb();

    // 2. Rgba8UnormSrgb -> ARGB8888 (Bgra8Unorm + encode_srgb + preserves alpha = 96).
    let argb_info = fourcc_to_client_format(DRM_FORMAT_ARGB8888).expect("AR24");
    let plan_rgba = blit(
        &src_rgba_srgb,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        argb_info,
    );
    assert!(!plan_rgba.force_opaque);

    let out_rgba = read_raw_texture_bytes(ctx, &dst_bgra, crop);
    expected
        .compare(&rgba_srgb_bytes, &out_rgba)
        .assert_preserved_srgb();
}
