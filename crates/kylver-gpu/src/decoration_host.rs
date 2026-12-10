//! In-compositor GPU host for Rune window decorations (`DecorationRenderHost`), sharing the
//! single [`VulkanHostContext`] owned by [`crate::MemfdPanelHost`].
//!
//! Supports two allocation tiers on top of [`PanelRenderTarget`] (zero-copy Vulkan DMA-BUF export
//! with transparent `Offscreen` RGBA8 fallback):
//! 1. **LRU 9-Slice Patch Cache**: renders tiny canonical patches once per content hash and shares
//!    them across all windows with identical visual state (0 GPU work during 120 Hz spring
//!    resizes/drags).
//! 2. **128px-Bucketed Per-Window Targets**: renders aspect-dependent angled/conic/dashed borders
//!    into quantized targets so live resizes reuse the same `VkImage` / DMA-BUF FD without
//!    allocation churn.

use std::collections::{HashMap, HashSet};

use kylver_core::WindowId;
use rune::render::{Instance, OFFSCREEN_FORMAT, Renderer};
use rune::text::Atlas;
use tracing::{debug, info};

use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{PanelRenderOutput, PanelRenderTarget};
use crate::error::GpuError;
use crate::gradient_ring::{GradientRingDraw, GradientRingPipeline};

/// Maximum number of cached 9-slice canonical decoration patches retained in VRAM.
const MAX_PATCH_CACHE_ENTRIES: usize = 64;
/// Quantization bucket size (in pixels) for full-frame per-window decoration targets.
const BUCKET_STEP_PX: u32 = 128;

/// Unique key identifying a GPU backing surface managed by [`DecorationRenderHost`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecorationSurfaceId {
    /// Shared canonical 9-slice patch identified by its 64-bit content hash.
    NineSlicePatch(u64),
    /// Per-window full-frame surface (`pass_tag`: `0` = underlay, `1` = overlay).
    WindowFullFrame {
        /// Owning compositor window ID.
        window_id: WindowId,
        /// Pass discriminator (`0` = underlay, `1` = overlay).
        pass_tag: u8,
    },
}

/// Metadata returned after syncing a single decoration pass onto the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecorationDrawOutput {
    /// Surface key to look up the [`PanelRenderOutput`] via [`DecorationRenderHost::output`].
    pub surface_id: DecorationSurfaceId,
    /// Monotonic generation counter advancing only when the underlying GPU allocation changes
    /// (enabling cached `EGLImage` / `GlesTexture` reuse in `GlesRenderer`).
    pub target_generation: u64,
    /// `true` if GPU rendering actually executed on this call; `false` on a cache hit.
    pub rendered: bool,
    /// Valid painted content width in pixels (`<= target_width`).
    pub content_width: u32,
    /// Valid painted content height in pixels (`<= target_height`).
    pub content_height: u32,
    /// Underlying allocated target width in pixels.
    pub target_width: u32,
    /// Underlying allocated target height in pixels.
    pub target_height: u32,
}

struct CachedPatch {
    _target: PanelRenderTarget,
    target_generation: u64,
    output: Option<PanelRenderOutput>,
    width: u32,
    height: u32,
    last_used_tick: u64,
}

struct BucketedSurface {
    target: PanelRenderTarget,
    target_generation: u64,
    output: Option<PanelRenderOutput>,
    last_cache_key: Option<u64>,
    content_width: u32,
    content_height: u32,
    target_width: u32,
    target_height: u32,
}

/// Shared Rune GPU renderer and surface cache for in-compositor window decorations.
pub struct DecorationRenderHost {
    renderer: Renderer,
    empty_atlas: Atlas,
    gradient_pipeline: GradientRingPipeline,
    prefer_dmabuf: bool,
    patches: HashMap<u64, CachedPatch>,
    window_surfaces: HashMap<(WindowId, u8), BucketedSurface>,
    next_generation: u64,
    tick: u64,
    render_count: u64,
}

impl std::fmt::Debug for DecorationRenderHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecorationRenderHost")
            .field("prefer_dmabuf", &self.prefer_dmabuf)
            .field("patch_count", &self.patches.len())
            .field("window_surface_count", &self.window_surfaces.len())
            .field("render_count", &self.render_count)
            .finish_non_exhaustive()
    }
}

impl DecorationRenderHost {
    /// Creates a decoration host bound to the shared [`VulkanHostContext`], preferring zero-copy
    /// Vulkan DMA-BUF export when supported.
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if initializing Rune's renderer or the gradient-ring
    /// pipeline fails.
    pub fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Self::with_dmabuf_preference(ctx, true)
    }

    /// Creates a decoration host that always uses `Offscreen` RGBA8 pixel readback targets
    /// (useful for headless tests and software renderers).
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if renderer initialization fails.
    pub fn new_offscreen(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        Self::with_dmabuf_preference(ctx, false)
    }

    /// Creates a decoration host with explicit DMA-BUF vs. `Offscreen` target preference.
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if renderer initialization fails.
    pub fn with_dmabuf_preference(
        ctx: &VulkanHostContext,
        prefer_dmabuf: bool,
    ) -> Result<Self, GpuError> {
        let renderer =
            Renderer::try_new(ctx.device(), OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?;
        let gradient_pipeline = GradientRingPipeline::new(ctx.device())?;
        Ok(Self {
            renderer,
            empty_atlas: Atlas::new(),
            gradient_pipeline,
            prefer_dmabuf,
            patches: HashMap::new(),
            window_surfaces: HashMap::new(),
            next_generation: 1,
            tick: 0,
            render_count: 0,
        })
    }

    /// Returns whether newly allocated decoration targets prefer zero-copy DMA-BUF export.
    #[must_use]
    pub const fn prefers_dmabuf(&self) -> bool {
        self.prefer_dmabuf
    }

    /// Returns the total number of GPU decoration draws executed so far (for diagnostics/tests).
    #[must_use]
    pub const fn render_count(&self) -> u64 {
        self.render_count
    }

    /// Returns the number of currently cached 9-slice patches.
    #[must_use]
    pub fn patch_cache_len(&self) -> usize {
        self.patches.len()
    }

    /// Advances the internal LRU clock once per compositor frame.
    pub fn begin_frame(&mut self) {
        self.tick = self.tick.saturating_add(1);
    }

    /// Drops full-frame targets belonging to closed windows and returns their removed keys.
    pub fn prune_windows(&mut self, live: &HashSet<WindowId>) -> Vec<DecorationSurfaceId> {
        let mut removed = Vec::new();
        self.window_surfaces.retain(|&(win_id, pass_tag), _| {
            if live.contains(&win_id) {
                true
            } else {
                removed.push(DecorationSurfaceId::WindowFullFrame {
                    window_id: win_id,
                    pass_tag,
                });
                false
            }
        });
        removed
    }

    /// Looks up the latest rendered [`PanelRenderOutput`] for `id`.
    #[must_use]
    pub fn output(&self, id: DecorationSurfaceId) -> Option<&PanelRenderOutput> {
        match id {
            DecorationSurfaceId::NineSlicePatch(key) => {
                self.patches.get(&key).and_then(|p| p.output.as_ref())
            }
            DecorationSurfaceId::WindowFullFrame {
                window_id,
                pass_tag,
            } => self
                .window_surfaces
                .get(&(window_id, pass_tag))
                .and_then(|s| s.output.as_ref()),
        }
    }

    /// Ensures a canonical 9-slice patch for `cache_key` exists on the GPU, rendering it only on
    /// cache miss (performing zero GPU work on cache hit).
    ///
    /// Returns `(output_meta, evicted_patch_keys)` so callers can drop stale GLES textures.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
    pub fn ensure_nine_slice_patch(
        &mut self,
        ctx: &VulkanHostContext,
        cache_key: u64,
        width: u32,
        height: u32,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
    ) -> Result<(DecorationDrawOutput, Vec<DecorationSurfaceId>), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }

        if let Some(cached) = self.patches.get_mut(&cache_key)
            && cached.width == width
            && cached.height == height
            && cached.output.is_some()
        {
            cached.last_used_tick = self.tick;
            return Ok((
                DecorationDrawOutput {
                    surface_id: DecorationSurfaceId::NineSlicePatch(cache_key),
                    target_generation: cached.target_generation,
                    rendered: false,
                    content_width: width,
                    content_height: height,
                    target_width: width,
                    target_height: height,
                },
                Vec::new(),
            ));
        }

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

        let target = PanelRenderTarget::new(ctx, width, height, self.prefer_dmabuf)?;
        let generation = self.alloc_generation();
        let output = self.draw_into_target(ctx, &target, instances, gradient_effects, true)?;
        let rendered_output = output.expect("initial draw always produces PanelRenderOutput");

        self.patches.insert(
            cache_key,
            CachedPatch {
                _target: target,
                target_generation: generation,
                output: Some(rendered_output),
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

        Ok((
            DecorationDrawOutput {
                surface_id: DecorationSurfaceId::NineSlicePatch(cache_key),
                target_generation: generation,
                rendered: true,
                content_width: width,
                content_height: height,
                target_width: width,
                target_height: height,
            },
            evicted,
        ))
    }

    /// Renders a per-window full-frame decoration pass into a 128px-bucketed GPU target, skipping
    /// GPU work whenever `cache_key` matches the previously rendered frame.
    ///
    /// # Errors
    /// Returns [`GpuError`] on device loss, invalid dimensions, or DMA-BUF export/poll failure.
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
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        if content_width == 0 || content_height == 0 {
            return Err(GpuError::InvalidDimensions {
                width: content_width,
                height: content_height,
            });
        }

        let key = (window_id, pass_tag);
        let surface_id = DecorationSurfaceId::WindowFullFrame {
            window_id,
            pass_tag,
        };
        let desired_w = bucket_dim(content_width);
        let desired_h = bucket_dim(content_height);

        let needs_alloc = match self.window_surfaces.get(&key) {
            None => true,
            Some(existing) => {
                existing.target_width < content_width
                    || existing.target_height < content_height
                    || existing.target_width > desired_w.saturating_mul(2)
                    || existing.target_height > desired_h.saturating_mul(2)
            }
        };

        if !needs_alloc
            && let Some(existing) = self.window_surfaces.get(&key)
            && existing.last_cache_key == Some(cache_key)
            && existing.content_width == content_width
            && existing.content_height == content_height
            && existing.output.is_some()
        {
            return Ok(DecorationDrawOutput {
                surface_id,
                target_generation: existing.target_generation,
                rendered: false,
                content_width,
                content_height,
                target_width: existing.target_width,
                target_height: existing.target_height,
            });
        }

        if needs_alloc {
            let target = PanelRenderTarget::new(ctx, desired_w, desired_h, self.prefer_dmabuf)?;
            let generation = self.alloc_generation();
            let output = self
                .draw_into_target(ctx, &target, instances, gradient_effects, true)?
                .expect("fresh bucketed target always produces PanelRenderOutput");
            self.window_surfaces.insert(
                key,
                BucketedSurface {
                    target,
                    target_generation: generation,
                    output: Some(output),
                    last_cache_key: Some(cache_key),
                    content_width,
                    content_height,
                    target_width: desired_w,
                    target_height: desired_h,
                },
            );
            self.render_count = self.render_count.saturating_add(1);
            return Ok(DecorationDrawOutput {
                surface_id,
                target_generation: generation,
                rendered: true,
                content_width,
                content_height,
                target_width: desired_w,
                target_height: desired_h,
            });
        }

        // Reuse existing bucketed target in place (zero VkImage allocation / zero FD dup on
        // DMA-BUF targets!).
        let Some(mut existing) = self.window_surfaces.remove(&key) else {
            unreachable!("checked existing entry above");
        };
        let export_fresh = !existing.target.is_dmabuf() || existing.output.is_none();
        let draw_res = self.draw_into_target(
            ctx,
            &existing.target,
            instances,
            gradient_effects,
            export_fresh,
        );
        match draw_res {
            Ok(maybe_out) => {
                if let Some(out) = maybe_out {
                    existing.output = Some(out);
                }
                existing.last_cache_key = Some(cache_key);
                existing.content_width = content_width;
                existing.content_height = content_height;
                let meta = DecorationDrawOutput {
                    surface_id,
                    target_generation: existing.target_generation,
                    rendered: true,
                    content_width,
                    content_height,
                    target_width: existing.target_width,
                    target_height: existing.target_height,
                };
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

    /// Rebuilds the internal Rune renderer and gradient-ring pipeline on a freshly recovered
    /// [`VulkanHostContext`] and drops all cached targets cleanly (`GPU_LOST` recovery).
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if rebuilding the renderer or pipeline fails.
    pub fn handle_gpu_reset(&mut self, ctx: &VulkanHostContext) -> Result<(), GpuError> {
        info!(
            patches = self.patches.len(),
            window_surfaces = self.window_surfaces.len(),
            "rebuilding DecorationRenderHost after GPU_LOST"
        );
        self.renderer =
            Renderer::try_new(ctx.device(), OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?;
        self.gradient_pipeline = GradientRingPipeline::new(ctx.device())?;
        self.patches.clear();
        self.window_surfaces.clear();
        Ok(())
    }

    /// Switches future allocations to `Offscreen` RGBA8 pixel readback targets and clears cached
    /// DMA-BUF surfaces (used when `GlesRenderer::import_dmabuf` rejects exported targets).
    pub fn switch_to_offscreen(&mut self) {
        self.prefer_dmabuf = false;
        self.patches.clear();
        self.window_surfaces.clear();
    }

    fn alloc_generation(&mut self) -> u64 {
        let g = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        g
    }

    fn draw_into_target(
        &mut self,
        ctx: &VulkanHostContext,
        target: &PanelRenderTarget,
        instances: &[Instance],
        gradient_effects: &[GradientRingDraw],
        export_output: bool,
    ) -> Result<Option<PanelRenderOutput>, GpuError> {
        let device = ctx.device();
        let queue = ctx.queue();
        let viewport = (target.width(), target.height());

        if !gradient_effects.is_empty() {
            self.gradient_pipeline
                .upload(queue, viewport, gradient_effects);
        }

        let _ranges = self.renderer.prepare_lists(
            device,
            queue,
            &mut self.empty_atlas,
            &[instances],
            viewport,
        );

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-ssd-decoration-pass"),
        });

        let clear = [0.0_f32, 0.0, 0.0, 0.0];
        if gradient_effects.is_empty() {
            self.renderer.draw(&mut encoder, target.view(), clear);
        } else {
            let pipeline = &self.gradient_pipeline;
            let mut hook = |pass: &mut wgpu::RenderPass<'_>,
                            site: &rune::render::EffectSite<'_>| {
                pipeline.draw_slot(pass, site.mark as usize);
            };
            self.renderer
                .draw_with(&mut encoder, target.view(), clear, &mut hook);
        }

        target.encode_post_draw(&mut encoder);
        let submission = self.renderer.submit(queue, encoder);

        if !export_output && target.is_dmabuf() {
            target.wait_for_submission(ctx, submission)?;
            Ok(None)
        } else {
            let output = target.finish_output(ctx, submission)?;
            Ok(Some(output))
        }
    }
}

const fn bucket_dim(dim: u32) -> u32 {
    let d = if dim == 0 { 1 } else { dim };
    d.div_ceil(BUCKET_STEP_PX) * BUCKET_STEP_PX
}
