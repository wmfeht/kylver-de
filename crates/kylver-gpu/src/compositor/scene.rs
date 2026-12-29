// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::fmt;

use kylver_core::{Rect, WindowId, WindowPose};
use rune::render::Instance;
use rune::text::Atlas;

use super::hdr_uniforms::QuadColorUniforms;
use crate::backdrop_blur::{BackdropBlurPipeline, BackdropCacheKey};
use crate::client_import::{
    ClientBufferId, DmabufImportCache, ShmTextureCache, SinglePixelTextureCache,
};
use crate::direct_scanout::OutputTransform;
use crate::format_table::ClientFormatInfo;
use crate::panel_host::{MemfdPanelHost, PanelId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SceneQuadFlags {
    pub force_opaque: bool,
    pub swap_rb: bool,
    pub straight_alpha: bool,
    pub screen_space_uv: bool,
}

impl SceneQuadFlags {
    #[must_use]
    pub const fn from_client_format(info: ClientFormatInfo) -> Self {
        Self {
            force_opaque: info.is_opaque,
            swap_rb: info.swaps_red_blue(),
            straight_alpha: false,
            screen_space_uv: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundedClipRect {
    pub rect: Rect,
    pub corner_radius_px: f32,
}

impl RoundedClipRect {
    #[must_use]
    pub const fn new(rect: Rect, corner_radius_px: f32) -> Self {
        Self {
            rect,
            corner_radius_px,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneQuad {
    pub pose: WindowPose,
    pub corner_radius_px: f32,
    pub clip_rect: Option<RoundedClipRect>,
    pub uv_rect: Rect,
    pub opacity_override: Option<f32>,
    pub flags: SceneQuadFlags,
    pub color_uniforms: Option<QuadColorUniforms>,
    pub icc_digest: Option<[u8; 32]>,
}

impl SceneQuad {
    #[must_use]
    pub const fn new(pose: WindowPose) -> Self {
        Self {
            pose,
            corner_radius_px: 0.0,
            clip_rect: None,
            uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            opacity_override: None,
            flags: SceneQuadFlags {
                force_opaque: false,
                swap_rb: false,
                straight_alpha: false,
                screen_space_uv: false,
            },
            color_uniforms: None,
            icc_digest: None,
        }
    }

    #[must_use]
    pub fn effective_opacity(&self) -> f32 {
        super::draws::clamp_opacity(self.opacity_override.unwrap_or(self.pose.opacity))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SceneTextureKey {
    ClientBuffer(ClientBufferId),
    ShmBuffer(ClientBufferId),
    SinglePixel([u8; 4]),
    ShellPanel(PanelId),
    ExternalView(u64),
    CachedBackdrop(BackdropCacheKey),
}

#[derive(Clone)]
pub struct SsdDrawItem<'a> {
    pub window_id: WindowId,
    pub pose: WindowPose,
    pub instances: &'a [Instance],
    pub content_revision: Option<u64>,
    pub color_uniforms: Option<QuadColorUniforms>,
}

impl fmt::Debug for SsdDrawItem<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SsdDrawItem")
            .field("window_id", &self.window_id)
            .field("pose", &self.pose)
            .field("instance_count", &self.instances.len())
            .field("content_revision", &self.content_revision)
            .field("has_color_uniforms", &self.color_uniforms.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BrushedMetalKind {
    BorderRing,
    SsdPlate,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BrushedMetalDrawItem {
    pub kind: BrushedMetalKind,
    pub pose: WindowPose,
    pub radii: [f32; 4],
    pub widths: [f32; 4],
    pub base_color: [f32; 4],
    pub accent_color: [f32; 4],
    pub opacity: f32,
    pub intensity: f32,
    pub is_light: bool,
    pub focused: bool,
    pub env_texture: Option<SceneTextureKey>,
    pub env_is_linear_bt2020: bool,
    pub env_is_srgb_tex: bool,
    pub clip_rect: Option<RoundedClipRect>,
    pub sdr_white_nits: f32,
    pub hdr_peak_nits: f32,
}

#[derive(Debug, Clone)]
pub enum SceneItem<'a> {
    SolidRect {
        pose: WindowPose,
        corner_radius_px: f32,
        color: [f32; 4],
        clip_rect: Option<RoundedClipRect>,
        color_uniforms: Option<QuadColorUniforms>,
    },
    TexturedQuad {
        texture: SceneTextureKey,
        quad: SceneQuad,
    },
    SsdOverlay(SsdDrawItem<'a>),
    BrushedMetal(BrushedMetalDrawItem),
    PhysicalTexturedQuad {
        texture: SceneTextureKey,
        phys_rect: [u32; 4],
        color_uniforms: Option<QuadColorUniforms>,
    },
    SetScreenClip(Option<Rect>),
}

#[derive(Debug, Clone, Copy)]
pub struct SceneFrame<'a> {
    pub output_width: u32,
    pub output_height: u32,
    pub logical_size: [f32; 2],
    pub output_scale: f32,
    pub output_transform: OutputTransform,
    pub color_matrix: Option<[f32; 9]>,
    pub clear_color: [f32; 4],
    pub hdr_chrome: Option<QuadColorUniforms>,
    pub items: &'a [SceneItem<'a>],
}

impl Default for SceneFrame<'_> {
    fn default() -> Self {
        Self {
            output_width: 0,
            output_height: 0,
            logical_size: [0.0, 0.0],
            output_scale: 1.0,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            hdr_chrome: None,
            items: &[],
        }
    }
}

impl<'a> SceneFrame<'a> {
    #[must_use]
    pub const fn new(
        output_width: u32,
        output_height: u32,
        clear_color: [f32; 4],
        items: &'a [SceneItem<'a>],
    ) -> Self {
        Self {
            output_width,
            output_height,
            logical_size: [output_width as f32, output_height as f32],
            output_scale: 1.0,
            output_transform: OutputTransform::Normal,
            color_matrix: None,
            clear_color,
            hdr_chrome: None,
            items,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneLoadOp {
    Clear,
    Load,
}

#[derive(Clone, Copy)]
pub struct ExternalTextureRef<'a> {
    pub view: &'a wgpu::TextureView,
    pub generation: u64,
}

impl fmt::Debug for ExternalTextureRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalTextureRef")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
pub struct SceneResources<'a> {
    pub dmabufs: Option<&'a DmabufImportCache>,
    pub shm: Option<&'a ShmTextureCache>,
    pub single_pixel: Option<&'a SinglePixelTextureCache>,
    pub panels: Option<&'a MemfdPanelHost>,
    pub external_views: &'a [(u64, ExternalTextureRef<'a>)],
    pub backdrop_blur: Option<&'a BackdropBlurPipeline>,
    pub ssd_atlas: Option<&'a mut Atlas>,
}

impl fmt::Debug for SceneResources<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneResources")
            .field("has_dmabufs", &self.dmabufs.is_some())
            .field("has_shm", &self.shm.is_some())
            .field("has_single_pixel", &self.single_pixel.is_some())
            .field("has_panels", &self.panels.is_some())
            .field("external_view_count", &self.external_views.len())
            .field("has_backdrop_blur", &self.backdrop_blur.is_some())
            .field("has_ssd_atlas", &self.ssd_atlas.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SceneCompositorStats {
    pub draws_last_frame: usize,
    pub render_passes_last_frame: usize,
    pub bind_groups_created_last_frame: usize,
    pub uniform_slab_grows_last_frame: usize,
    pub ssd_renders_last_frame: usize,
    pub color_matrix_passes_last_frame: usize,
    pub partial_passes_last_frame: usize,
    pub scissor_rects_last_frame: usize,
    pub cached_bind_groups: usize,
    pub uniform_slab_capacity: usize,
}
