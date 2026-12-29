// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::f32::consts::FRAC_PI_2;

use kylver_core::{Anchor, Rect, WindowId, WindowPose};
use kylver_protocol::shm_ring::{
    FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader, ShmRingWriter,
};
use rune::text::ATLAS_SIZE;
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};

use super::{
    ExternalTextureRef, SceneCompositor, SceneFrame, SceneItem, SceneLoadOp, SceneQuad,
    SceneResources, SceneTextureKey, SsdDrawItem, readback_texture_rgba,
};
use crate::client_import::{ClientBufferId, ShmTextureCache};
use crate::device::VulkanHostContext;
use crate::format_table::ShmPixelFormat;
use crate::panel_host::{MemfdPanelHost, PanelId, PanelTargetMode};

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

fn create_rgba_texture(
    ctx: &VulkanHostContext,
    width: u32,
    height: u32,
    pixels: &[u8],
) -> (wgpu::TextureView, wgpu::Texture) {
    let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-test-rgba-tex"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (view, texture)
}

mod brushed_metal;
mod clipping;
mod damage;
mod hdr;
mod hdr_colorimetry;
mod hdr_coverage;
mod hdr_icc;
mod hdr_output_lut;
mod hdr_paths;
mod output;
mod panels;
mod scaled_pose;
mod ssd;
mod textures;
mod uniforms;

fn render_target(
    ctx: &VulkanHostContext,
    label: &str,
    (width, height): (u32, u32),
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn solid(rect: Rect, color: [f32; 4]) -> SceneItem<'static> {
    SceneItem::SolidRect {
        pose: WindowPose {
            rect,
            ..WindowPose::default()
        },
        corner_radius_px: 0.0,
        color,
        clip_rect: None,
        color_uniforms: None,
    }
}

fn unscaled<'a>(
    (output_width, output_height): (u32, u32),
    clear_color: [f32; 4],
    items: &'a [SceneItem<'a>],
) -> SceneFrame<'a> {
    SceneFrame {
        output_width,
        output_height,
        clear_color,
        items,
        ..SceneFrame::default()
    }
}

fn external(id: u64, view: &wgpu::TextureView) -> (u64, ExternalTextureRef<'_>) {
    (
        id,
        ExternalTextureRef {
            view,
            generation: 1,
        },
    )
}

fn count_white_glyph_pixels(
    rgba: &[u8],
    stride_w: u32,
    columns: std::ops::Range<u32>,
    rows: std::ops::Range<u32>,
) -> usize {
    let mut count = 0;
    for y in rows {
        for x in columns.clone() {
            let p = pixel_at(rgba, stride_w, x, y);
            if p[..3].iter().all(|&c| c > 180) && p[3] == 255 {
                count += 1;
            }
        }
    }
    count
}
