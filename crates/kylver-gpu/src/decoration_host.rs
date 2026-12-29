// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::collections::{HashMap, HashSet};

use kylver_core::{PLASMA_EFFECT_MARK_BASE, WindowId};
use rune::render::{Instance, OFFSCREEN_FORMAT, Renderer};
use rune::text::Atlas;
use tracing::{debug, info};

use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{PanelRenderOutput, PanelRenderTarget};
use crate::error::GpuError;
use crate::gradient_ring::{GradientRingDraw, GradientRingPipeline};
use crate::panel_host::PanelTargetMode;
use crate::plasma_border::{PlasmaBorderDraw, PlasmaBorderPipeline, PlasmaPrepare};

mod atlas;
mod cache;

use atlas::LocalAtlasSync;
use cache::{Draw, SurfaceKey, WindowSurfaceKey};

const MAX_PATCH_CACHE_ENTRIES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecorationSurfaceId {
    NineSlicePatch(u64),
    WindowNineSlice { window_id: WindowId, pass_tag: u8 },
    WindowFullFrame { window_id: WindowId, pass_tag: u8 },
    WindowLabel { window_id: WindowId },
    TabIndicator { window_id: WindowId },
    OverviewFilterBar,
    OverviewEmptyState,
    OverviewTargetStrip,
    OverviewSectionHeader(u64),
    OverviewCardFrame(u64),
    OverviewGhostCard(u64),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BorderOverlayEffects<'a> {
    pub gradients: &'a [GradientRingDraw],
    pub plasma: &'a [PlasmaBorderDraw],
}

pub struct WindowFullFrameDraw<'a> {
    pub window_id: WindowId,
    pub pass_tag: u8,
    pub cache_key: u64,
    pub size: (u32, u32),
    pub instances: &'a [Instance],
    pub effects: BorderOverlayEffects<'a>,
}

pub struct OverviewTextSurface<'a> {
    pub cache_key: u64,
    pub size: (u32, u32),
    pub instances: &'a [Instance],
    pub atlas: &'a Atlas,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecorationDrawOutput {
    pub surface_id: DecorationSurfaceId,
    pub target_generation: u64,
    pub rendered: bool,
    pub content_width: u32,
    pub content_height: u32,
    pub target_width: u32,
    pub target_height: u32,
}

enum DecorationBackingTarget {
    Legacy(PanelRenderTarget),
    InternalTexture {
        // Keep `view` before `_texture` so views drop before their parent texture.
        view: wgpu::TextureView,
        _texture: wgpu::Texture,
        width: u32,
        height: u32,
    },
}

impl DecorationBackingTarget {
    fn new(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        mode: PanelTargetMode,
    ) -> Result<Self, GpuError> {
        match mode {
            PanelTargetMode::DmabufOrPixels => Ok(Self::Legacy(PanelRenderTarget::new(
                ctx, width, height, true,
            )?)),
            PanelTargetMode::OffscreenPixels => Ok(Self::Legacy(PanelRenderTarget::new(
                ctx, width, height, false,
            )?)),
            PanelTargetMode::InternalTexture => {
                if width == 0 || height == 0 {
                    return Err(GpuError::InvalidDimensions { width, height });
                }
                let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
                    label: Some("kylver-decoration-internal-tex"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: OFFSCREEN_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                Ok(Self::InternalTexture {
                    view,
                    _texture: texture,
                    width,
                    height,
                })
            }
        }
    }

    const fn width(&self) -> u32 {
        match self {
            Self::Legacy(target) => target.width(),
            Self::InternalTexture { width, .. } => *width,
        }
    }

    const fn height(&self) -> u32 {
        match self {
            Self::Legacy(target) => target.height(),
            Self::InternalTexture { height, .. } => *height,
        }
    }

    const fn render_view(&self) -> &wgpu::TextureView {
        match self {
            Self::Legacy(target) => target.view(),
            Self::InternalTexture { view, .. } => view,
        }
    }

    const fn sampleable_view(&self) -> Option<&wgpu::TextureView> {
        match self {
            Self::InternalTexture { view, .. } => Some(view),
            Self::Legacy(PanelRenderTarget::Dmabuf(target)) => Some(target.view()),
            Self::Legacy(PanelRenderTarget::Offscreen(_)) => None,
        }
    }

    const fn is_dmabuf(&self) -> bool {
        match self {
            Self::Legacy(target) => target.is_dmabuf(),
            Self::InternalTexture { .. } => false,
        }
    }
}

struct CachedPatch {
    target: DecorationBackingTarget,
    target_generation: u64,
    output: Option<PanelRenderOutput>,
    has_rendered: bool,
    width: u32,
    height: u32,
    last_used_tick: u64,
}

struct BucketedSurface {
    target: DecorationBackingTarget,
    target_generation: u64,
    output: Option<PanelRenderOutput>,
    has_rendered: bool,
    last_cache_key: Option<u64>,
    content_width: u32,
    content_height: u32,
    target_width: u32,
    target_height: u32,
}

fn create_decoration_renderer(device: &wgpu::Device) -> Result<Renderer, GpuError> {
    let mut renderer =
        Renderer::try_new(device, OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?;
    // Disable Rune's default 8-bit ±3/255 TPDF dithering so stretched 9-slice shadow spans stay
    // uniform and monotonic (compositor output dithering applies only to HDR PQ and calibrated SDR).
    renderer.set_dither(false);
    Ok(renderer)
}

pub struct DecorationRenderHost {
    renderer: Renderer,
    glyph_sync: LocalAtlasSync,
    gradient_pipeline: GradientRingPipeline,
    plasma_pipeline: PlasmaBorderPipeline,
    target_mode: PanelTargetMode,
    patches: HashMap<u64, CachedPatch>,
    window_surfaces: HashMap<WindowSurfaceKey, BucketedSurface>,
    next_generation: u64,
    tick: u64,
    render_count: u64,
    batch_encoder: Option<wgpu::CommandEncoder>,
    batch_submit_guards: Vec<rune::render::ExternalSubmitGuard>,
}

impl std::fmt::Debug for DecorationRenderHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecorationRenderHost")
            .field("target_mode", &self.target_mode)
            .field("patch_count", &self.patches.len())
            .field("window_surface_count", &self.window_surfaces.len())
            .field("render_count", &self.render_count)
            .finish_non_exhaustive()
    }
}

impl DecorationRenderHost {
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Self::with_target_mode(ctx, PanelTargetMode::DmabufOrPixels)
    }

    pub fn new_offscreen(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Self::with_target_mode(ctx, PanelTargetMode::OffscreenPixels)
    }

    pub fn new_internal_texture(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Self::with_target_mode(ctx, PanelTargetMode::InternalTexture)
    }

    pub fn with_dmabuf_preference(
        ctx: &VulkanHostContext,
        prefer_dmabuf: bool,
    ) -> Result<Self, GpuError> {
        let mode = if prefer_dmabuf {
            PanelTargetMode::DmabufOrPixels
        } else {
            PanelTargetMode::OffscreenPixels
        };
        Self::with_target_mode(ctx, mode)
    }

    pub fn with_target_mode(
        ctx: &VulkanHostContext,
        target_mode: PanelTargetMode,
    ) -> Result<Self, GpuError> {
        let renderer = create_decoration_renderer(ctx.device())?;
        let gradient_pipeline = GradientRingPipeline::new(ctx.device())?;
        Ok(Self {
            renderer,
            glyph_sync: LocalAtlasSync::new(),
            gradient_pipeline,
            plasma_pipeline: PlasmaBorderPipeline::new(),
            target_mode,
            patches: HashMap::new(),
            window_surfaces: HashMap::new(),
            next_generation: 1,
            tick: 0,
            render_count: 0,
            batch_encoder: None,
            batch_submit_guards: Vec::new(),
        })
    }

    pub fn install_batch_encoder(&mut self, encoder: wgpu::CommandEncoder) {
        self.batch_submit_guards.clear();
        self.batch_encoder = Some(encoder);
    }

    pub fn take_batch_encoder(&mut self) -> Option<wgpu::CommandEncoder> {
        self.batch_encoder.take()
    }

    pub fn take_batch_submit_guards(&mut self) -> Vec<rune::render::ExternalSubmitGuard> {
        std::mem::take(&mut self.batch_submit_guards)
    }

    #[must_use]
    pub const fn target_mode(&self) -> PanelTargetMode {
        self.target_mode
    }

    #[must_use]
    pub const fn prefers_dmabuf(&self) -> bool {
        matches!(self.target_mode, PanelTargetMode::DmabufOrPixels)
    }

    #[must_use]
    pub const fn render_count(&self) -> u64 {
        self.render_count
    }

    #[must_use]
    pub fn patch_cache_len(&self) -> usize {
        self.patches.len()
    }

    #[must_use]
    pub fn window_surface_count(&self) -> usize {
        self.window_surfaces.len()
    }

    pub fn begin_frame(&mut self) {
        self.tick = self.tick.saturating_add(1);
        self.gradient_pipeline.begin_frame();
    }

    pub fn clear(&mut self) {
        self.patches.clear();
        self.window_surfaces.clear();
    }

    pub fn discard_unsubmitted_batch(&mut self) {
        self.batch_encoder = None;
        self.batch_submit_guards.clear();
        self.gradient_pipeline.begin_frame();
        self.clear();
        self.glyph_sync.invalidate();
        self.plasma_pipeline.reset();
    }

    pub fn prune_windows(&mut self, live: &HashSet<WindowId>) -> Vec<DecorationSurfaceId> {
        let mut removed = Vec::new();
        self.window_surfaces.retain(|&key, _| {
            let Some(window_id) = key.window_id() else {
                return true;
            };
            if live.contains(&window_id) {
                true
            } else {
                removed.push(key.to_surface_id());
                false
            }
        });
        removed
    }

    pub fn clear_overview_huds(&mut self) -> Vec<DecorationSurfaceId> {
        let mut removed = Vec::new();
        for key in [
            WindowSurfaceKey::OverviewFilterBar,
            WindowSurfaceKey::OverviewEmptyState,
            WindowSurfaceKey::OverviewTargetStrip,
        ] {
            if self.window_surfaces.remove(&key).is_some() {
                removed.push(key.to_surface_id());
            }
        }
        self.window_surfaces.retain(|&key, _| match key {
            WindowSurfaceKey::OverviewSectionHeader(_)
            | WindowSurfaceKey::OverviewCardFrame(_)
            | WindowSurfaceKey::OverviewGhostCard(_) => {
                removed.push(key.to_surface_id());
                false
            }
            _ => true,
        });
        removed
    }

    pub fn prune_overview_surfaces(
        &mut self,
        keep_headers: &HashSet<u64>,
        keep_cards: &HashSet<u64>,
        keep_ghosts: &HashSet<u64>,
    ) -> Vec<DecorationSurfaceId> {
        let mut removed = Vec::new();
        self.window_surfaces.retain(|&key, _| match key {
            WindowSurfaceKey::OverviewSectionHeader(k) => {
                if keep_headers.contains(&k) {
                    true
                } else {
                    removed.push(key.to_surface_id());
                    false
                }
            }
            WindowSurfaceKey::OverviewCardFrame(k) => {
                if keep_cards.contains(&k) {
                    true
                } else {
                    removed.push(key.to_surface_id());
                    false
                }
            }
            WindowSurfaceKey::OverviewGhostCard(k) => {
                if keep_ghosts.contains(&k) {
                    true
                } else {
                    removed.push(key.to_surface_id());
                    false
                }
            }
            _ => true,
        });
        removed
    }

    #[must_use]
    pub fn output(&self, id: DecorationSurfaceId) -> Option<&PanelRenderOutput> {
        match SurfaceKey::from(id) {
            SurfaceKey::Patch(key) => self.patches.get(&key)?.output.as_ref(),
            SurfaceKey::Window(key) => self.window_surfaces.get(&key)?.output.as_ref(),
        }
    }

    #[must_use]
    pub fn sampleable_view(&self, id: DecorationSurfaceId) -> Option<&wgpu::TextureView> {
        let target = match SurfaceKey::from(id) {
            SurfaceKey::Patch(key) => &self.patches.get(&key)?.target,
            SurfaceKey::Window(key) => &self.window_surfaces.get(&key)?.target,
        };
        target.sampleable_view()
    }

    pub fn ensure_nine_slice_patch(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
    ) -> Result<(DecorationDrawOutput, Vec<DecorationSurfaceId>), GpuError> {
        self.ensure_patch(
            cache_key,
            &Draw::shapes(ctx, (width, height), instances, gradient_effects),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors explicit VulkanHostContext + window/pass/geometry/instance inputs"
    )]
    pub fn render_window_nine_slice(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        pass_tag: u8,
        cache_key: u64,
        patch_width: u32,
        patch_height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw::shapes(
            ctx,
            (patch_width, patch_height),
            instances,
            gradient_effects,
        );
        self.render_bucket(
            WindowSurfaceKey::NineSlice {
                window_id,
                pass_tag,
            },
            cache_key,
            &draw,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors explicit VulkanHostContext + window/pass/geometry/instance inputs"
    )]
    pub fn render_window_full_frame(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        pass_tag: u8,
        cache_key: u64,
        content_width: u32,
        content_height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
    ) -> Result<DecorationDrawOutput, GpuError> {
        self.render_window_full_frame_with_effects(
            ctx,
            WindowFullFrameDraw {
                window_id,
                pass_tag,
                cache_key,
                size: (content_width, content_height),
                instances,
                effects: BorderOverlayEffects {
                    gradients: gradient_effects,
                    plasma: &[],
                },
            },
        )
    }

    pub fn render_window_full_frame_with_effects(
        &mut self,
        ctx: &VulkanHostContext,
        frame: WindowFullFrameDraw<'_>,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw::with_effects(ctx, frame.size, frame.instances, frame.effects);
        self.render_bucket(
            WindowSurfaceKey::FullFrame {
                window_id: frame.window_id,
                pass_tag: frame.pass_tag,
            },
            frame.cache_key,
            &draw,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "explicit VulkanHostContext + window/cache/geometry/instance/atlas inputs"
    )]
    pub fn render_window_label(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        cache_key: u64,
        content_width: u32,
        content_height: u32,
        instances: &[Instance],
        glyph_atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw::text(ctx, (content_width, content_height), instances, glyph_atlas);
        self.render_bucket(WindowSurfaceKey::Label { window_id }, cache_key, &draw)
    }

    pub fn render_tab_indicator(
        &mut self,
        ctx: &VulkanHostContext,
        window_id: WindowId,
        cache_key: u64,
        content_width: u32,
        content_height: u32,
        instances: &[Instance],
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw::shapes(ctx, (content_width, content_height), instances, &[]);
        self.render_bucket(
            WindowSurfaceKey::TabIndicator { window_id },
            cache_key,
            &draw,
        )
    }

    pub fn render_overview_filter_bar(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(WindowSurfaceKey::OverviewFilterBar, cache_key, &draw)
    }

    pub fn render_overview_empty_state(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(WindowSurfaceKey::OverviewEmptyState, cache_key, &draw)
    }

    pub fn render_overview_target_strip(
        &mut self,
        ctx: &VulkanHostContext,
        draw: OverviewTextSurface<'_>,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let payload = Draw::text(ctx, draw.size, draw.instances, draw.atlas);
        self.render_bucket(
            WindowSurfaceKey::OverviewTargetStrip,
            draw.cache_key,
            &payload,
        )
    }

    pub fn render_overview_section_header(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(
            WindowSurfaceKey::OverviewSectionHeader(cache_key),
            cache_key,
            &draw,
        )
    }

    pub fn render_overview_card_frame(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(
            WindowSurfaceKey::OverviewCardFrame(cache_key),
            cache_key,
            &draw,
        )
    }

    pub fn render_overview_ghost_card(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        atlas: &Atlas,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw::text(ctx, (width, height), instances, atlas);
        self.render_bucket(
            WindowSurfaceKey::OverviewGhostCard(cache_key),
            cache_key,
            &draw,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "explicit VulkanHostContext + surface/cache/geometry/instance/atlas inputs"
    )]
    pub fn render_window_surface_with_atlas(
        &mut self,
        ctx: &VulkanHostContext,
        surface_id: DecorationSurfaceId,
        cache_key: u64,
        content_width: u32,
        content_height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
        glyph_atlas: Option<&Atlas>,
    ) -> Result<DecorationDrawOutput, GpuError> {
        let draw = Draw {
            ctx,
            width: content_width,
            height: content_height,
            instances,
            gradient_effects,
            plasma_effects: &[],
            glyph_atlas,
        };
        match SurfaceKey::from(surface_id) {
            SurfaceKey::Patch(key) => self.ensure_patch(key, &draw).map(|(meta, _)| meta),
            SurfaceKey::Window(key) => self.render_bucket(key, cache_key, &draw),
        }
    }

    pub fn handle_gpu_reset(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        info!(
            patches = self.patches.len(),
            window_surfaces = self.window_surfaces.len(),
            "rebuilding DecorationRenderHost after GPU_LOST"
        );
        let next_renderer = create_decoration_renderer(ctx.device())?;
        let next_gradient_pipeline = GradientRingPipeline::new(ctx.device())?;
        self.clear();
        self.renderer = next_renderer;
        self.gradient_pipeline = next_gradient_pipeline;
        self.plasma_pipeline.reset();
        self.glyph_sync.invalidate();
        Ok(())
    }

    pub fn switch_to_offscreen(&mut self) {
        self.target_mode = PanelTargetMode::OffscreenPixels;
        self.clear();
    }

    fn alloc_generation(&mut self) -> u64 {
        let g = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        g
    }

    fn make_patch_space(&mut self) -> Vec<DecorationSurfaceId> {
        let mut evicted = Vec::new();
        while self.patches.len() >= MAX_PATCH_CACHE_ENTRIES {
            let Some(&oldest_key) = self
                .patches
                .iter()
                .min_by_key(|(_, entry)| entry.last_used_tick)
                .map(|(k, _)| k)
            else {
                break;
            };
            self.patches.remove(&oldest_key);
            evicted.push(DecorationSurfaceId::NineSlicePatch(oldest_key));
        }
        evicted
    }

    fn ensure_patch(
        &mut self,
        cache_key: u64,
        draw: &Draw<'_>,
    ) -> Result<(DecorationDrawOutput, Vec<DecorationSurfaceId>), GpuError> {
        draw.validate()?;
        let Draw {
            ctx,
            width,
            height,
            instances,
            ..
        } = *draw;
        if let Some(cached) = self.patches.get_mut(&cache_key).filter(|p| p.matches(draw)) {
            cached.last_used_tick = self.tick;
            return Ok((
                draw.patch_metadata(cache_key, cached.target_generation, false),
                Vec::new(),
            ));
        }

        let evicted = self.make_patch_space();
        let target = DecorationBackingTarget::new(ctx, width, height, self.target_mode)?;
        let generation = self.alloc_generation();
        let output = self.draw_into_target(&target, draw, true)?;

        self.patches.insert(
            cache_key,
            CachedPatch {
                target,
                target_generation: generation,
                output,
                has_rendered: true,
                width,
                height,
                last_used_tick: self.tick,
            },
        );
        self.render_count = self.render_count.saturating_add(1);

        debug!(
            cache_key = format_args!("{cache_key:#018x}"),
            width,
            height,
            instances = instances.len(),
            "rendered cached 9-slice Rune decoration patch"
        );

        Ok((draw.patch_metadata(cache_key, generation, true), evicted))
    }

    fn render_bucket(
        &mut self,
        key: WindowSurfaceKey,
        cache_key: u64,
        draw: &Draw<'_>,
    ) -> Result<DecorationDrawOutput, GpuError> {
        draw.validate()?;
        let desired = key.target_size(draw);
        if let Some(existing) = self
            .window_surfaces
            .get(&key)
            .filter(|s| !s.needs_resize(draw, desired))
        {
            if existing.matches(cache_key, draw) {
                return Ok(existing.metadata(key, false));
            }
            return self.redraw_bucket(key, cache_key, draw);
        }

        let (desired_w, desired_h) = desired;
        let Draw {
            ctx,
            width: content_width,
            height: content_height,
            ..
        } = *draw;
        let target = DecorationBackingTarget::new(ctx, desired_w, desired_h, self.target_mode)?;
        let generation = self.alloc_generation();
        let output = self.draw_into_target(&target, draw, true)?;
        let surface = BucketedSurface {
            target,
            target_generation: generation,
            output,
            has_rendered: true,
            last_cache_key: Some(cache_key),
            content_width,
            content_height,
            target_width: desired_w,
            target_height: desired_h,
        };
        let meta = surface.metadata(key, true);
        self.window_surfaces.insert(key, surface);
        self.render_count = self.render_count.saturating_add(1);
        Ok(meta)
    }

    fn redraw_bucket(
        &mut self,
        key: WindowSurfaceKey,
        cache_key: u64,
        draw: &Draw<'_>,
    ) -> Result<DecorationDrawOutput, GpuError> {
        // Reuse existing bucketed target in place (zero VkImage allocation / zero FD dup on
        // DMA-BUF or InternalTexture targets!).
        let Some(mut existing) = self.window_surfaces.remove(&key) else {
            unreachable!("checked existing entry above");
        };
        let export_fresh = !existing.target.is_dmabuf() || existing.output.is_none();
        let draw_res = self.draw_into_target(&existing.target, draw, export_fresh);
        match draw_res {
            Ok(maybe_out) => {
                if let Some(out) = maybe_out {
                    existing.output = Some(out);
                }
                existing.has_rendered = true;
                existing.last_cache_key = Some(cache_key);
                existing.content_width = draw.width;
                existing.content_height = draw.height;
                let meta = existing.metadata(key, true);
                self.window_surfaces.insert(key, existing);
                self.render_count = self.render_count.saturating_add(1);
                Ok(meta)
            }
            Err(err) => {
                self.window_surfaces.insert(key, existing);
                Err(err)
            }
        }
    }
    fn prepare_and_encode_into(
        &mut self,
        target: &DecorationBackingTarget,
        draw: &Draw<'_>,
        encoder: &mut wgpu::CommandEncoder,
    ) {
        let viewport = (target.width(), target.height());
        let gradient_base =
            self.gradient_pipeline
                .upload(draw.ctx, viewport, draw.gradient_effects);
        let _ranges = self.renderer.prepare_lists(
            draw.ctx.device(),
            draw.ctx.queue(),
            self.glyph_sync.atlas_mut(),
            &[draw.instances],
            viewport,
        );
        self.encode_decoration_draw((target, gradient_base), draw, encoder);
    }

    fn draw_into_target(
        &mut self,
        target: &DecorationBackingTarget,
        draw: &Draw<'_>,
        export_output: bool,
    ) -> Result<Option<PanelRenderOutput>, GpuError> {
        if let Some(atlas) = draw.glyph_atlas {
            self.glyph_sync.sync_from(atlas);
        }

        if matches!(target, DecorationBackingTarget::InternalTexture { .. })
            && let Some(mut shared_encoder) = self.batch_encoder.take()
        {
            self.prepare_and_encode_into(target, draw, &mut shared_encoder);
            let guard = self.renderer.prepare_external_submit(&mut shared_encoder);
            self.batch_submit_guards.push(guard);
            self.batch_encoder = Some(shared_encoder);
            return Ok(None);
        }

        if self.batch_encoder.is_none() {
            self.gradient_pipeline.begin_frame();
        }
        let mut encoder =
            draw.ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-ssd-decoration-pass"),
                });
        self.prepare_and_encode_into(target, draw, &mut encoder);
        self.submit_standalone_target((target, export_output), draw.ctx, encoder)
    }

    fn submit_standalone_target(
        &self,
        target_and_export: (&DecorationBackingTarget, bool),
        ctx: &VulkanHostContext,
        mut encoder: wgpu::CommandEncoder,
    ) -> Result<Option<PanelRenderOutput>, GpuError> {
        let (target, export_output) = target_and_export;
        let queue = ctx.queue();
        match target {
            DecorationBackingTarget::Legacy(legacy) => {
                legacy.encode_post_draw(&mut encoder);
                let submission = self.renderer.submit(queue, encoder);
                if !export_output && legacy.is_dmabuf() {
                    legacy.wait_for_submission(ctx, submission)?;
                    Ok(None)
                } else {
                    legacy.finish_output(ctx, submission).map(Some)
                }
            }
            DecorationBackingTarget::InternalTexture { .. } => {
                let _submission = self.renderer.submit(queue, encoder);
                Ok(None)
            }
        }
    }

    fn encode_decoration_draw(
        &mut self,
        target_and_base: (&DecorationBackingTarget, usize),
        draw: &Draw<'_>,
        encoder: &mut wgpu::CommandEncoder,
    ) {
        let (target, gradient_base) = target_and_base;
        let clear = [0.0_f32, 0.0, 0.0, 0.0];
        if draw.gradient_effects.is_empty() && draw.plasma_effects.is_empty() {
            self.renderer.draw(encoder, target.render_view(), clear);
            return;
        }
        if draw.plasma_effects.is_empty() {
            self.plasma_pipeline.clear();
        } else {
            let viewport = (target.width(), target.height());
            self.plasma_pipeline.prepare(PlasmaPrepare {
                ctx: draw.ctx,
                encoder,
                viewport,
                effects: draw.plasma_effects,
            });
        }
        let gradient_pipeline = &self.gradient_pipeline;
        let plasma_pipeline = &self.plasma_pipeline;
        let mut hook = |pass: &mut wgpu::RenderPass<'_>, site: &rune::render::EffectSite<'_>| {
            if let Some(slot) = site.mark.checked_sub(PLASMA_EFFECT_MARK_BASE) {
                plasma_pipeline.draw_slot(pass, slot as usize);
            } else {
                gradient_pipeline.draw_slot(pass, gradient_base.saturating_add(site.mark as usize));
            }
        };
        self.renderer
            .draw_with(encoder, target.render_view(), clear, &mut hook);
    }
}

#[cfg(test)]
mod tests;
