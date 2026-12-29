// SPDX-License-Identifier: MIT

use crate::wgpu;
use bytemuck::{Pod, Zeroable};

use super::draws::{QuadUniforms, clamp_opacity};
use super::geometry::{PassGeometry, drawable_rect};
use super::hdr_uniforms::HdrQuadUniforms;
use super::{BrushedMetalDrawItem, BrushedMetalKind};

pub const BRUSHED_METAL_WGSL: &str = include_str!("../shaders/brushed_metal.wgsl");

const FLAG_PLATE_MODE: u32 = 1;
const FLAG_HAS_ENV: u32 = 2;
const FLAG_ENV_LINEAR_BT2020: u32 = 4;
const FLAG_ENV_IS_SRGB_TEX: u32 = 8;
const FLAG_OUTPUT_HDR: u32 = 16;
const FLAG_TARGET_SRGB: u32 = 32;
const FLAG_IS_LIGHT: u32 = 64;
const FLAG_FOCUSED: u32 = 128;
const FLAG_CLIP_RECT: u32 = 256;
const FLAG_EDGE_AA: u32 = 512;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(super) struct BrushedMetalUniforms {
    clip_row0: [f32; 4],
    clip_row1: [f32; 4],
    clip_row2: [f32; 4],
    rect_size: [f32; 2],
    opacity: f32,
    output_scale: f32,
    radii: [f32; 4],
    widths: [f32; 4],
    base_color: [f32; 4],
    accent_color: [f32; 4],
    screen_meta: [f32; 4],
    metal_params: [f32; 4],
    clip_rect: [f32; 4],
    flags: u32,
    transform_code: u32,
    clip_corner_radius: f32,
    _pad0: u32,
    _pad1: [f32; 4],
    _pad2: [f32; 4],
    _pad3: [f32; 4],
    _pad4: [f32; 4],
}

const _: () = {
    assert!(size_of::<BrushedMetalUniforms>() == size_of::<HdrQuadUniforms>());
    assert!(size_of::<BrushedMetalUniforms>() == 256);
    assert!(size_of::<BrushedMetalUniforms>().is_multiple_of(16));
};

impl BrushedMetalUniforms {
    pub(super) fn from_item(
        item: &BrushedMetalDrawItem,
        geometry: &PassGeometry,
        target_format: wgpu::TextureFormat,
        has_env: bool,
    ) -> Option<Self> {
        let base = QuadUniforms::logical_basis(&item.pose, &geometry.basis)?;
        let mut flags = 0_u32;
        if item.kind == BrushedMetalKind::SsdPlate {
            flags |= FLAG_PLATE_MODE;
        }
        if has_env {
            flags |= FLAG_HAS_ENV;
            if item.env_is_linear_bt2020 {
                flags |= FLAG_ENV_LINEAR_BT2020;
            }
            if item.env_is_srgb_tex {
                flags |= FLAG_ENV_IS_SRGB_TEX;
            }
        }
        if target_format == wgpu::TextureFormat::Rgba16Float {
            flags |= FLAG_OUTPUT_HDR;
        } else if target_format.is_srgb() {
            flags |= FLAG_TARGET_SRGB;
        }
        if item.is_light {
            flags |= FLAG_IS_LIGHT;
        }
        if item.focused {
            flags |= FLAG_FOCUSED;
        }
        if base.edge_aa {
            flags |= FLAG_EDGE_AA;
        }

        let mut clip_rect = [0.0; 4];
        let mut clip_corner_radius = 0.0;
        if let Some(clip) = item.clip_rect {
            if !drawable_rect(&clip.rect) {
                return None;
            }
            flags |= FLAG_CLIP_RECT;
            clip_rect = [
                clip.rect.x - item.pose.rect.x,
                clip.rect.y - item.pose.rect.y,
                clip.rect.width,
                clip.rect.height,
            ];
            clip_corner_radius = if clip.corner_radius_px.is_finite() {
                clip.corner_radius_px.max(0.0)
            } else {
                0.0
            };
        }

        let sdr_white = if item.sdr_white_nits.is_finite() && item.sdr_white_nits > 0.0 {
            item.sdr_white_nits.max(80.0)
        } else {
            203.0
        };
        let hdr_peak = if item.hdr_peak_nits.is_finite() && item.hdr_peak_nits > 0.0 {
            item.hdr_peak_nits.max(sdr_white)
        } else {
            sdr_white
        };
        let intensity = if item.intensity.is_finite() {
            item.intensity.clamp(0.0, 2.5)
        } else {
            1.0
        };
        let opacity = clamp_opacity(item.opacity) * clamp_opacity(item.pose.opacity);

        Some(Self {
            clip_row0: base.clip_row0,
            clip_row1: base.clip_row1,
            clip_row2: base.clip_row2,
            rect_size: [item.pose.rect.width, item.pose.rect.height],
            opacity,
            output_scale: geometry.basis.effective_output_scale,
            radii: item.radii.map(sanitize_finite),
            widths: item.widths.map(|w| sanitize_finite(w).max(0.0)),
            base_color: item.base_color.map(clamp_unit),
            accent_color: item.accent_color.map(clamp_unit),
            screen_meta: [
                1.0 / (geometry.size.width.max(1) as f32),
                1.0 / (geometry.size.height.max(1) as f32),
                sdr_white,
                hdr_peak,
            ],
            metal_params: [intensity, 0.0, 1.0, 0.0],
            clip_rect,
            flags,
            transform_code: super::draws::output_transform_code(geometry.transform),
            clip_corner_radius,
            _pad0: 0,
            _pad1: [0.0; 4],
            _pad2: [0.0; 4],
            _pad3: [0.0; 4],
            _pad4: [0.0; 4],
        })
    }
}

fn sanitize_finite(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn clamp_unit(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}
