//! Scissor-clipped frosted-glass backdrop blur, rounded-SDF glass composite, and analytical
//! rounded-rectangle drop shadows (`BackdropBlurPipeline`).
//!
//! Implements PoC optimization P1 #2: each visible frosted-glass panel restricts its 2-pass
//! separable Gaussian blur (`scene_source -> scratch_a -> scratch_b`) via `set_scissor_rect` to
//! `rect + halo_px`, touching only ~2% of screen pixels for a floating panel on a 4K display, and
//! executes zero blur passes with zero ping-pong texture allocations whenever `blur_px == 0`.
//!
//! All passes are encoded directly into the caller's `&mut wgpu::CommandEncoder` (zero extra
//! `queue.submit` calls). This module is 100% safe Rust (zero `unsafe`).

use std::collections::HashMap;
use std::fmt;
use std::mem::size_of;

use bytemuck::{Pod, Zeroable};
use kylver_core::Rect;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_tokens::{Rgba, SurfaceEffectsTokens, TransparencyTokens};

use crate::device::VulkanHostContext;
use crate::error::GpuError;

/// Maximum Gaussian blur radius in output pixels supported by [`BackdropBlurPipeline`].
pub const MAX_BLUR_RADIUS_PX: u32 = 64;

/// Maximum analytical drop-shadow blur radius in output pixels supported by
/// [`BackdropBlurPipeline`].
pub const MAX_SHADOW_RADIUS_PX: f32 = 128.0;

/// Number of pre-allocated dynamic uniform slots in the shared uniform ring buffer.
///
/// Each blurred+shadowed region consumes up to 4 slots (horizontal blur, vertical blur, shadow,
/// composite), so 512 slots comfortably cover 128 simultaneous frosted panels in a single frame
/// without per-frame buffer allocation.
const UNIFORM_RING_SLOTS: u32 = 512;

/// WGSL source for separable Gaussian blur, rounded-SDF composite, and analytical drop shadow.
const BLUR_SHADER_WGSL: &str = include_str!("shaders/blur.wgsl");

/// Descriptor for a single frosted-glass backdrop blur and/or drop-shadow region in output pixel
/// coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BackdropBlurRegion {
    /// Logical or physical panel bounds in output pixel coordinates.
    pub rect: Rect,
    /// Rounded-rectangle corner radius in output pixels (`0.0` for square corners).
    pub corner_radius_px: f32,
    /// Separable Gaussian blur radius in output pixels (`0` disables backdrop blur completely).
    pub blur_px: u32,
    /// Panel opacity in `0..=255` (`0` skips backdrop & shadow; `255` is full strength).
    pub opacity_u8: u8,
    /// Subtle frosted-glass straight RGBA tint `[r, g, b, a]` (typically derived from
    /// [`TransparencyTokens`] and theme surface color).
    pub tint_rgba: [f32; 4],
    /// Analytical drop-shadow blur radius in output pixels (`0.0` disables drop shadow).
    pub shadow_radius_px: f32,
    /// Drop-shadow `[dx, dy]` offset in output pixels relative to [`Self::rect`].
    pub shadow_offset: [f32; 2],
    /// Drop-shadow straight RGBA color `[r, g, b, a]` (derived from [`SurfaceEffectsTokens`]).
    pub shadow_color: [f32; 4],
}

impl Default for BackdropBlurRegion {
    fn default() -> Self {
        Self {
            rect: Rect::default(),
            corner_radius_px: 0.0,
            blur_px: 0,
            opacity_u8: u8::MAX,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        }
    }
}

impl BackdropBlurRegion {
    /// Builds a [`BackdropBlurRegion`] from panel glass metadata and semantic theme tokens.
    ///
    /// When `transparency.frosted_glass` is `false`, `blur_px` is forced to `0` so zero blur
    /// passes execute.
    #[must_use]
    pub fn from_tokens(
        rect: Rect,
        corner_radius_px: f32,
        glass: PanelGlassSpec,
        transparency: &TransparencyTokens,
        effects: &SurfaceEffectsTokens,
        tint: Rgba,
        shadow_color: Rgba,
    ) -> Self {
        let blur_px = if transparency.frosted_glass {
            glass.blur_px.min(MAX_BLUR_RADIUS_PX)
        } else {
            0
        };
        let shadow_radius_px = if effects.shadow_blur.is_finite() {
            effects.shadow_blur.clamp(0.0, MAX_SHADOW_RADIUS_PX)
        } else {
            0.0
        };
        let shadow_offset_y = if effects.shadow_offset_y.is_finite() {
            effects.shadow_offset_y
        } else {
            0.0
        };
        Self {
            rect,
            corner_radius_px: if corner_radius_px.is_finite() {
                corner_radius_px.max(0.0)
            } else {
                0.0
            },
            blur_px,
            opacity_u8: glass.opacity_u8,
            tint_rgba: [tint.r, tint.g, tint.b, tint.a],
            shadow_radius_px,
            shadow_offset: [0.0, shadow_offset_y],
            shadow_color: [
                shadow_color.r,
                shadow_color.g,
                shadow_color.b,
                shadow_color.a,
            ],
        }
    }
}

/// Telemetry and pixel-coverage statistics returned by [`BackdropBlurPipeline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlurPassStats {
    /// Number of separable Gaussian blur passes executed (`2` per active blurred region; `0` when
    /// `blur_px == 0`).
    pub blur_passes_executed: usize,
    /// Number of analytical drop-shadow passes executed.
    pub shadow_passes_executed: usize,
    /// Total scissor-clipped blur region pixels touched (`scissor_w * scissor_h` summed across
    /// active blurred regions).
    pub total_blur_pixels: u64,
    /// Total output framebuffer pixels (`output_w * output_h`).
    pub output_pixels: u64,
}

impl BlurPassStats {
    /// Returns the fraction of output pixels covered by scissor-clipped blur passes in `[0.0, ∞)`.
    #[must_use]
    pub fn blur_coverage_ratio(&self) -> f64 {
        if self.output_pixels == 0 {
            0.0
        } else {
            (self.total_blur_pixels as f64) / (self.output_pixels as f64)
        }
    }

    /// Accumulates counts from `other` into `self` (keeping `self.output_pixels` or adopting
    /// `other.output_pixels` if `self.output_pixels == 0`).
    pub fn accumulate(&mut self, other: Self) {
        self.blur_passes_executed = self
            .blur_passes_executed
            .saturating_add(other.blur_passes_executed);
        self.shadow_passes_executed = self
            .shadow_passes_executed
            .saturating_add(other.shadow_passes_executed);
        self.total_blur_pixels = self
            .total_blur_pixels
            .saturating_add(other.total_blur_pixels);
        if self.output_pixels == 0 {
            self.output_pixels = other.output_pixels;
        }
    }
}

/// Computes the output-clamped scissor rectangle `[x, y, width, height]` covering `region`
/// expanded by `halo_px` on all four sides.
///
/// Returns `None` if the output dimensions are zero, if `region` has non-finite or non-positive
/// dimensions, or if the expanded rectangle does not intersect `[0..output_w, 0..output_h]`.
#[must_use]
pub fn compute_scissor_rect(
    region: Rect,
    halo_px: u32,
    output_w: u32,
    output_h: u32,
) -> Option<[u32; 4]> {
    if output_w == 0 || output_h == 0 {
        return None;
    }
    if !region.x.is_finite()
        || !region.y.is_finite()
        || !region.width.is_finite()
        || !region.height.is_finite()
        || region.width <= 0.0
        || region.height <= 0.0
    {
        return None;
    }

    let halo = f64::from(halo_px);
    let out_w = f64::from(output_w);
    let out_h = f64::from(output_h);

    let min_x = (f64::from(region.x) - halo).floor().clamp(0.0, out_w);
    let min_y = (f64::from(region.y) - halo).floor().clamp(0.0, out_h);
    let max_x = (f64::from(region.x) + f64::from(region.width) + halo)
        .ceil()
        .clamp(0.0, out_w);
    let max_y = (f64::from(region.y) + f64::from(region.height) + halo)
        .ceil()
        .clamp(0.0, out_h);

    let x0 = min_x as u32;
    let y0 = min_y as u32;
    let x1 = max_x as u32;
    let y1 = max_y as u32;

    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    Some([x0, y0, x1 - x0, y1 - y0])
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct BlurUniforms {
    rect: [f32; 4],
    output_and_style: [f32; 4],
    blur_params: [f32; 4],
    uv_bounds: [f32; 4],
    tint_rgba: [f32; 4],
    shadow_params: [f32; 4],
    shadow_color: [f32; 4],
}

const _: () = {
    assert!(size_of::<BlurUniforms>() == 112);
};

struct FormatPipelines {
    blur_pipeline: wgpu::RenderPipeline,
    composite_pipeline: wgpu::RenderPipeline,
    shadow_pipeline: wgpu::RenderPipeline,
}

struct SharedResources {
    shader: wgpu::ShaderModule,
    sampler: wgpu::Sampler,
    texture_bgl: wgpu::BindGroupLayout,
    textured_pipeline_layout: wgpu::PipelineLayout,
    shadow_pipeline_layout: wgpu::PipelineLayout,
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    uniform_stride: u32,
    uniform_slot_count: u32,
    next_uniform_slot: u32,
    pipelines: HashMap<wgpu::TextureFormat, FormatPipelines>,
}

impl SharedResources {
    fn new(ctx: &VulkanHostContext) -> Self {
        let device = ctx.device();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-backdrop-blur-wgsl"),
            source: wgpu::ShaderSource::Wgsl(BLUR_SHADER_WGSL.into()),
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kylver-backdrop-blur-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let uniform_size =
            u64::try_from(size_of::<BlurUniforms>()).expect("BlurUniforms size fits in u64");
        let min_binding_size = wgpu::BufferSize::new(uniform_size);

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-backdrop-blur-uniform-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size,
                },
                count: None,
            }],
        });

        let texture_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-backdrop-blur-texture-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let textured_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("kylver-backdrop-blur-textured-layout"),
                bind_group_layouts: &[Some(&uniform_bgl), Some(&texture_bgl)],
                immediate_size: 0,
            });

        let shadow_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("kylver-backdrop-blur-shadow-layout"),
                bind_group_layouts: &[Some(&uniform_bgl)],
                immediate_size: 0,
            });

        let alignment = device.limits().min_uniform_buffer_offset_alignment.max(64);
        let raw_size = u32::try_from(size_of::<BlurUniforms>()).expect("uniform size fits u32");
        let uniform_stride = raw_size.div_ceil(alignment) * alignment;
        let buffer_bytes = u64::from(uniform_stride) * u64::from(UNIFORM_RING_SLOTS);

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-backdrop-blur-uniform-ring"),
            size: buffer_bytes,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-backdrop-blur-uniform-bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buffer,
                    offset: 0,
                    size: min_binding_size,
                }),
            }],
        });

        Self {
            shader,
            sampler,
            texture_bgl,
            textured_pipeline_layout,
            shadow_pipeline_layout,
            uniform_buffer,
            uniform_bind_group,
            uniform_stride,
            uniform_slot_count: UNIFORM_RING_SLOTS,
            next_uniform_slot: 0,
            pipelines: HashMap::new(),
        }
    }

    fn ensure_format_pipelines(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if self.pipelines.contains_key(&format) {
            return;
        }

        let blur_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-backdrop-blur-separable"),
            layout: Some(&self.textured_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_fullscreen"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_blur"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let composite_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-backdrop-blur-composite"),
            layout: Some(&self.textured_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_fullscreen"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_composite"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-backdrop-blur-shadow"),
            layout: Some(&self.shadow_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_fullscreen"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
                entry_point: Some("fs_shadow"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        self.pipelines.insert(
            format,
            FormatPipelines {
                blur_pipeline,
                composite_pipeline,
                shadow_pipeline,
            },
        );
    }

    fn write_uniform(&mut self, queue: &wgpu::Queue, uniforms: &BlurUniforms) -> u32 {
        let slot = self.next_uniform_slot;
        self.next_uniform_slot = (self.next_uniform_slot + 1) % self.uniform_slot_count;
        let offset = slot * self.uniform_stride;
        queue.write_buffer(
            &self.uniform_buffer,
            u64::from(offset),
            bytemuck::bytes_of(uniforms),
        );
        offset
    }

    fn create_texture_bind_group(
        &self,
        device: &wgpu::Device,
        view: &wgpu::TextureView,
        label: &'static str,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }
}

struct ScratchTargets {
    // Declare bind groups and views before their backing textures so dependent resources drop first.
    bind_group_a: wgpu::BindGroup,
    bind_group_b: wgpu::BindGroup,
    view_a: wgpu::TextureView,
    view_b: wgpu::TextureView,
    _tex_a: wgpu::Texture,
    _tex_b: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl ScratchTargets {
    fn new(
        device: &wgpu::Device,
        shared: &SharedResources,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Self {
        let desc_a = wgpu::TextureDescriptor {
            label: Some("kylver-backdrop-blur-scratch-a"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let desc_b = wgpu::TextureDescriptor {
            label: Some("kylver-backdrop-blur-scratch-b"),
            ..desc_a
        };

        let tex_a = device.create_texture(&desc_a);
        let tex_b = device.create_texture(&desc_b);
        let view_a = tex_a.create_view(&wgpu::TextureViewDescriptor::default());
        let view_b = tex_b.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group_a =
            shared.create_texture_bind_group(device, &view_a, "kylver-backdrop-blur-scratch-a-bg");
        let bind_group_b =
            shared.create_texture_bind_group(device, &view_b, "kylver-backdrop-blur-scratch-b-bg");

        Self {
            bind_group_a,
            bind_group_b,
            view_a,
            view_b,
            _tex_a: tex_a,
            _tex_b: tex_b,
            width,
            height,
            format,
        }
    }

    fn matches(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> bool {
        self.width == width && self.height == height && self.format == format
    }
}

/// Lazily initialized, scissor-clipped frosted-glass backdrop blur and drop-shadow pipeline.
///
/// Owns per-output ping-pong scratch textures (allocated only on first `blur_px > 0` draw) and
/// per-format compiled WGSL render pipelines. Call [`Self::invalidate`] on `GPU_LOST` or output
/// teardown.
pub struct BackdropBlurPipeline {
    scratch: Option<ScratchTargets>,
    shared: Option<SharedResources>,
    scratch_allocation_count: u64,
}

impl fmt::Debug for BackdropBlurPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackdropBlurPipeline")
            .field("has_shared_resources", &self.shared.is_some())
            .field("has_scratch_textures", &self.scratch.is_some())
            .field("scratch_dimensions", &self.scratch_dimensions())
            .field("scratch_allocation_count", &self.scratch_allocation_count)
            .finish()
    }
}

impl Default for BackdropBlurPipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl BackdropBlurPipeline {
    /// Creates an idle [`BackdropBlurPipeline`] with zero GPU allocations until first use.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            scratch: None,
            shared: None,
            scratch_allocation_count: 0,
        }
    }

    /// Returns `true` if ping-pong scratch textures are currently allocated.
    #[must_use]
    pub const fn has_scratch_textures(&self) -> bool {
        self.scratch.is_some()
    }

    /// Returns the dimensions of the currently allocated ping-pong scratch textures, if any.
    #[must_use]
    pub fn scratch_dimensions(&self) -> Option<(u32, u32)> {
        self.scratch.as_ref().map(|s| (s.width, s.height))
    }

    /// Returns the total number of ping-pong scratch texture pair allocations performed.
    #[must_use]
    pub const fn scratch_allocation_count(&self) -> u64 {
        self.scratch_allocation_count
    }

    /// Drops all cached ping-pong scratch textures, bind groups, uniform buffers, and compiled
    /// pipelines (required on `GPU_LOST` recovery or output teardown).
    pub fn invalidate(&mut self) {
        self.scratch = None;
        self.shared = None;
    }

    /// Encodes scissor-clipped frosted-glass backdrop blur and/or soft drop shadow for `region`
    /// directly into the caller's `encoder` (zero extra `queue.submit` calls).
    ///
    /// - Executes `0` blur passes and allocates `0` scratch textures when `region.blur_px == 0`
    ///   (or `region.opacity_u8 == 0`).
    /// - When `region.blur_px > 0`, encodes:
    ///   1. Horizontal separable Gaussian blur (`scene_source_view` → `scratch_a`), scissor-clipped
    ///      to `region.rect + halo_px`.
    ///   2. Vertical separable Gaussian blur (`scratch_a` → `scratch_b`), scissor-clipped to
    ///      `region.rect + 1px`.
    ///   3. Analytical rounded-rect soft drop shadow onto `target_view` (if `shadow_radius_px > 0`
    ///      and `shadow_color[3] > 0`), masked strictly outside `region.rect` and scissor-clipped
    ///      to `rect + shadow_offset + 3 * shadow_radius_px`.
    ///   4. Rounded-SDF frosted-glass composite (`scratch_b` → `target_view`) with 1px analytical
    ///      AA and `tint_rgba` blending.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `output_size.0 == 0 || output_size.1 == 0`.
    #[expect(
        clippy::too_many_arguments,
        reason = "matches single-pass CommandEncoder backdrop blur contract threading context, encoder, views, format, size, and region"
    )]
    pub fn encode_region_backdrop(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        scene_source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        region: &BackdropBlurRegion,
    ) -> Result<BlurPassStats, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        let (out_w, out_h) = output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        let mut stats = BlurPassStats {
            blur_passes_executed: 0,
            shadow_passes_executed: 0,
            total_blur_pixels: 0,
            output_pixels: u64::from(out_w) * u64::from(out_h),
        };

        if region.opacity_u8 == 0 {
            return Ok(stats);
        }

        let panel_visible = compute_scissor_rect(region.rect, 0, out_w, out_h).is_some();
        let wants_blur = region.blur_px > 0 && panel_visible;

        let shadow_scissor = compute_shadow_scissor(region, out_w, out_h);
        let wants_shadow = shadow_scissor.is_some();

        if !wants_blur && !wants_shadow {
            return Ok(stats);
        }

        let shared = self.shared.get_or_insert_with(|| SharedResources::new(ctx));
        shared.ensure_format_pipelines(ctx.device(), target_format);

        let opacity = f32::from(region.opacity_u8) / 255.0;
        let corner_radius = if region.corner_radius_px.is_finite() {
            region.corner_radius_px.max(0.0)
        } else {
            0.0
        };
        let shadow_offset = [
            if region.shadow_offset[0].is_finite() {
                region.shadow_offset[0]
            } else {
                0.0
            },
            if region.shadow_offset[1].is_finite() {
                region.shadow_offset[1]
            } else {
                0.0
            },
        ];
        let shadow_radius = if region.shadow_radius_px.is_finite() {
            region.shadow_radius_px.clamp(0.0, MAX_SHADOW_RADIUS_PX)
        } else {
            0.0
        };

        let base_uniforms = BlurUniforms {
            rect: [
                region.rect.x,
                region.rect.y,
                region.rect.width,
                region.rect.height,
            ],
            output_and_style: [out_w as f32, out_h as f32, corner_radius, opacity],
            blur_params: [0.0, 0.0, 1.0, 1.0],
            uv_bounds: scissor_to_uv_bounds([0, 0, out_w, out_h], out_w, out_h),
            tint_rgba: region.tint_rgba,
            shadow_params: [shadow_offset[0], shadow_offset[1], shadow_radius, 0.0],
            shadow_color: region.shadow_color,
        };

        // 1. Separable 2-pass Gaussian blur into lazily allocated ping-pong scratch textures.
        let mut composite_scissor: Option<[u32; 4]> = None;
        if wants_blur {
            let blur_radius = region.blur_px.min(MAX_BLUR_RADIUS_PX);
            let blur_sigma = (blur_radius as f32 * 0.5).max(0.75);

            if let (Some(scissor_h), Some(scissor_v)) = (
                compute_scissor_rect(region.rect, blur_radius, out_w, out_h),
                compute_scissor_rect(region.rect, 1, out_w, out_h),
            ) {
                let need_scratch = self
                    .scratch
                    .as_ref()
                    .is_none_or(|s| !s.matches(out_w, out_h, target_format));
                if need_scratch {
                    self.scratch = Some(ScratchTargets::new(
                        ctx.device(),
                        shared,
                        out_w,
                        out_h,
                        target_format,
                    ));
                    self.scratch_allocation_count = self.scratch_allocation_count.saturating_add(1);
                }

                let scene_bg = shared.create_texture_bind_group(
                    ctx.device(),
                    scene_source_view,
                    "kylver-backdrop-blur-scene-bg",
                );

                // Horizontal pass: scene_source_view -> scratch_a
                let u_horiz = BlurUniforms {
                    blur_params: [1.0, 0.0, blur_radius as f32, blur_sigma],
                    uv_bounds: scissor_to_uv_bounds([0, 0, out_w, out_h], out_w, out_h),
                    ..base_uniforms
                };
                let offset_h = shared.write_uniform(ctx.queue(), &u_horiz);

                // Vertical pass: scratch_a -> scratch_b (clamped strictly to Pass 1's written scissor!)
                let u_vert = BlurUniforms {
                    blur_params: [0.0, 1.0, blur_radius as f32, blur_sigma],
                    uv_bounds: scissor_to_uv_bounds(scissor_h, out_w, out_h),
                    ..base_uniforms
                };
                let offset_v = shared.write_uniform(ctx.queue(), &u_vert);

                let Some(scratch) = self.scratch.as_ref() else {
                    return Err(GpuError::ShaderCompile(
                        "backdrop blur scratch targets missing after allocation".to_owned(),
                    ));
                };
                let Some(pipes) = shared.pipelines.get(&target_format) else {
                    return Err(GpuError::ShaderCompile(format!(
                        "backdrop blur pipelines missing for format {target_format:?}"
                    )));
                };

                encode_fullscreen_pass(
                    encoder,
                    "kylver-backdrop-blur-h",
                    &scratch.view_a,
                    &pipes.blur_pipeline,
                    &shared.uniform_bind_group,
                    offset_h,
                    Some(&scene_bg),
                    scissor_h,
                );

                encode_fullscreen_pass(
                    encoder,
                    "kylver-backdrop-blur-v",
                    &scratch.view_b,
                    &pipes.blur_pipeline,
                    &shared.uniform_bind_group,
                    offset_v,
                    Some(&scratch.bind_group_a),
                    scissor_v,
                );

                stats.blur_passes_executed = 2;
                stats.total_blur_pixels = u64::from(scissor_h[2]) * u64::from(scissor_h[3]);
                composite_scissor = Some(scissor_v);
            }
        }

        // 2. Analytical soft drop shadow pass onto `target_view` (masked strictly outside panel).
        if let Some(scissor_s) = shadow_scissor {
            let offset_s = shared.write_uniform(ctx.queue(), &base_uniforms);
            let Some(pipes) = shared.pipelines.get(&target_format) else {
                return Err(GpuError::ShaderCompile(format!(
                    "backdrop shadow pipeline missing for format {target_format:?}"
                )));
            };
            encode_fullscreen_pass(
                encoder,
                "kylver-backdrop-drop-shadow",
                target_view,
                &pipes.shadow_pipeline,
                &shared.uniform_bind_group,
                offset_s,
                None,
                scissor_s,
            );
            stats.shadow_passes_executed = 1;
        }

        // 3. Rounded-SDF frosted-glass composite pass (`scratch_b` -> `target_view`).
        if let Some(scissor_c) = composite_scissor {
            let u_comp = BlurUniforms {
                uv_bounds: scissor_to_uv_bounds(scissor_c, out_w, out_h),
                ..base_uniforms
            };
            let offset_c = shared.write_uniform(ctx.queue(), &u_comp);
            let Some(scratch) = self.scratch.as_ref() else {
                return Err(GpuError::ShaderCompile(
                    "backdrop blur scratch targets missing during composite".to_owned(),
                ));
            };
            let Some(pipes) = shared.pipelines.get(&target_format) else {
                return Err(GpuError::ShaderCompile(format!(
                    "backdrop composite pipeline missing for format {target_format:?}"
                )));
            };
            encode_fullscreen_pass(
                encoder,
                "kylver-backdrop-blur-composite",
                target_view,
                &pipes.composite_pipeline,
                &shared.uniform_bind_group,
                offset_c,
                Some(&scratch.bind_group_b),
                scissor_c,
            );
        }

        Ok(stats)
    }

    /// Encodes backdrop blur and/or drop shadows for all `regions` in order into `encoder`,
    /// returning aggregated [`BlurPassStats`].
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] or [`GpuError::InvalidDimensions`] under the same
    /// conditions as [`Self::encode_region_backdrop`].
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors encode_region_backdrop signature for batched single-pass CommandEncoder encoding"
    )]
    pub fn encode_regions_backdrop(
        &mut self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        scene_source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
        target_format: wgpu::TextureFormat,
        output_size: (u32, u32),
        regions: &[BackdropBlurRegion],
    ) -> Result<BlurPassStats, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (out_w, out_h) = output_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        let mut total = BlurPassStats {
            blur_passes_executed: 0,
            shadow_passes_executed: 0,
            total_blur_pixels: 0,
            output_pixels: u64::from(out_w) * u64::from(out_h),
        };
        for region in regions {
            let region_stats = self.encode_region_backdrop(
                ctx,
                encoder,
                scene_source_view,
                target_view,
                target_format,
                output_size,
                region,
            )?;
            total.accumulate(region_stats);
        }
        Ok(total)
    }
}

fn compute_shadow_scissor(
    region: &BackdropBlurRegion,
    output_w: u32,
    output_h: u32,
) -> Option<[u32; 4]> {
    if !region.shadow_radius_px.is_finite()
        || region.shadow_radius_px <= 0.0
        || !region.shadow_color[3].is_finite()
        || region.shadow_color[3] <= 0.0
        || !region.shadow_offset[0].is_finite()
        || !region.shadow_offset[1].is_finite()
    {
        return None;
    }

    let clamped_radius = region.shadow_radius_px.min(MAX_SHADOW_RADIUS_PX);
    let shadow_halo = (3.0 * clamped_radius).ceil() as u32;
    let shadow_rect = Rect::new(
        region.rect.x + region.shadow_offset[0],
        region.rect.y + region.shadow_offset[1],
        region.rect.width,
        region.rect.height,
    );
    compute_scissor_rect(shadow_rect, shadow_halo, output_w, output_h)
}

fn scissor_to_uv_bounds(scissor: [u32; 4], out_w: u32, out_h: u32) -> [f32; 4] {
    let w = out_w as f32;
    let h = out_h as f32;
    let min_x = (scissor[0] as f32 + 0.5) / w;
    let min_y = (scissor[1] as f32 + 0.5) / h;
    let max_x = ((scissor[0] + scissor[2]) as f32 - 0.5).max(scissor[0] as f32 + 0.5) / w;
    let max_y = ((scissor[1] + scissor[3]) as f32 - 0.5).max(scissor[1] as f32 + 0.5) / h;
    [min_x, min_y, max_x, max_y]
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper factoring out scissor-clipped fullscreen render pass encoding"
)]
fn encode_fullscreen_pass(
    encoder: &mut wgpu::CommandEncoder,
    label: &'static str,
    color_view: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    uniform_bind_group: &wgpu::BindGroup,
    uniform_offset: u32,
    texture_bind_group: Option<&wgpu::BindGroup>,
    scissor: [u32; 4],
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color_view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        occlusion_query_set: None,
        timestamp_writes: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_scissor_rect(scissor[0], scissor[1], scissor[2], scissor[3]);
    pass.set_bind_group(0, uniform_bind_group, &[uniform_offset]);
    if let Some(tex_bg) = texture_bind_group {
        pass.set_bind_group(1, tex_bg, &[]);
    }
    pass.draw(0..3, 0..1);
}

#[cfg(test)]
mod tests {
    use kylver_core::Rect;
    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_tokens::{Rgba, SurfaceEffectsTokens, TransparencyTokens};

    use super::{BackdropBlurPipeline, BackdropBlurRegion, BlurPassStats, compute_scissor_rect};
    use crate::capture_readback::{AsyncCaptureReadback, CaptureCropRect};
    use crate::device::VulkanHostContext;
    use crate::error::GpuError;

    fn create_scene_texture(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        rgba_pixels: &[u8],
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-blur-scene"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        ctx.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba_pixels,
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
        (texture, view)
    }

    /// Generates a crisp high-contrast vertical stripe / checkerboard RGBA8 pattern (`0` and `255`).
    fn make_vertical_stripe_rgba(width: u32, height: u32, stripe_width: u32) -> Vec<u8> {
        let mut rgba = vec![0_u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let v = if (x / stripe_width).is_multiple_of(2) {
                    255_u8
                } else {
                    0_u8
                };
                let idx = ((y * width + x) * 4) as usize;
                rgba[idx] = v;
                rgba[idx + 1] = v;
                rgba[idx + 2] = v;
                rgba[idx + 3] = 255;
            }
        }
        rgba
    }

    fn make_solid_rgba(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            rgba.extend_from_slice(&color);
        }
        rgba
    }

    fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y * width + x) * 4) as usize;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    }

    #[test]
    fn compute_scissor_rect_clamps_handles_offscreen_and_degenerate_inputs() {
        // Basic centered rect with halo
        assert_eq!(
            compute_scissor_rect(Rect::new(64.0, 64.0, 128.0, 128.0), 12, 256, 256),
            Some([52, 52, 152, 152])
        );

        // Edge clamping at (0, 0) and (output_w, output_h)
        assert_eq!(
            compute_scissor_rect(Rect::new(4.0, 4.0, 40.0, 30.0), 16, 256, 256),
            Some([0, 0, 60, 50])
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(230.0, 220.0, 50.0, 50.0), 16, 256, 256),
            Some([214, 204, 42, 52])
        );

        // PoC P1 #2: 360x456 Control Center card at 4K touches ~2% of screen pixels
        let scissor_4k = compute_scissor_rect(Rect::new(100.0, 40.0, 360.0, 456.0), 16, 3840, 2160)
            .expect("4K scissor");
        let stats = BlurPassStats {
            blur_passes_executed: 2,
            shadow_passes_executed: 0,
            total_blur_pixels: u64::from(scissor_4k[2]) * u64::from(scissor_4k[3]),
            output_pixels: 3840 * 2160,
        };
        assert!(
            stats.blur_coverage_ratio() < 0.03,
            "4K floating card scissor coverage should stay under 3%, got {:.4}",
            stats.blur_coverage_ratio()
        );

        // Off-screen and degenerate cases return None
        assert_eq!(
            compute_scissor_rect(Rect::new(300.0, 300.0, 40.0, 40.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(-100.0, 0.0, 40.0, 40.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(10.0, 10.0, 0.0, 40.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(10.0, 10.0, 40.0, -5.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(f32::NAN, 10.0, 40.0, 40.0), 12, 256, 256),
            None
        );
        assert_eq!(
            compute_scissor_rect(Rect::new(10.0, 10.0, 40.0, 40.0), 12, 0, 256),
            None
        );
    }

    #[test]
    fn region_from_tokens_respects_frosted_glass_toggle() {
        let rect = Rect::new(10.0, 20.0, 300.0, 200.0);
        let glass = PanelGlassSpec {
            blur_px: 16,
            opacity_u8: 220,
        };
        let mut transparency = TransparencyTokens::dark_default();
        let effects = SurfaceEffectsTokens::dark_default();

        let enabled = BackdropBlurRegion::from_tokens(
            rect,
            12.0,
            glass,
            &transparency,
            &effects,
            Rgba::from_rgba8(20, 24, 32, 80),
            Rgba::from_rgba8(0, 0, 0, 140),
        );
        assert_eq!(enabled.blur_px, 16);
        assert_eq!(enabled.opacity_u8, 220);
        assert!((enabled.shadow_radius_px - effects.shadow_blur).abs() < f32::EPSILON);

        transparency.frosted_glass = false;
        let disabled = BackdropBlurRegion::from_tokens(
            rect,
            12.0,
            glass,
            &transparency,
            &effects,
            Rgba::from_rgba8(20, 24, 32, 80),
            Rgba::from_rgba8(0, 0, 0, 140),
        );
        assert_eq!(disabled.blur_px, 0);
    }

    #[test]
    fn blur_px_zero_executes_zero_passes_and_allocates_zero_scratch_textures() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();
        assert!(!pipeline.has_scratch_textures());
        assert_eq!(pipeline.scratch_allocation_count(), 0);

        let w = 128_u32;
        let h = 128_u32;
        let pixels = make_vertical_stripe_rgba(w, h, 4);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &pixels);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &pixels);

        let region = BackdropBlurRegion {
            rect: Rect::new(32.0, 32.0, 64.0, 64.0),
            corner_radius_px: 12.0,
            blur_px: 0,
            opacity_u8: 255,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-zero-blur"),
            });
        let stats = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut encoder,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("encode zero blur");
        ctx.queue().submit(Some(encoder.finish()));

        assert_eq!(stats.blur_passes_executed, 0);
        assert_eq!(stats.shadow_passes_executed, 0);
        assert_eq!(stats.total_blur_pixels, 0);
        assert_eq!(stats.output_pixels, u64::from(w) * u64::from(h));
        assert!(
            !pipeline.has_scratch_textures(),
            "blur_px == 0 must allocate zero scratch textures"
        );
        assert_eq!(pipeline.scratch_allocation_count(), 0);

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback zero-blur target");
        assert_eq!(
            captured.rgba, pixels,
            "zero-blur pass must leave target pixels untouched"
        );
    }

    #[test]
    fn scissor_clipped_backdrop_blur_blurs_inside_rounded_rect_and_leaves_outside_crisp() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 256_u32;
        let h = 256_u32;
        // 4px alternating pure white (255) and pure black (0) vertical stripes.
        let original = make_vertical_stripe_rgba(w, h, 4);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

        let region = BackdropBlurRegion {
            rect: Rect::new(64.0, 64.0, 128.0, 128.0),
            corner_radius_px: 16.0,
            blur_px: 12,
            opacity_u8: 255,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 0.0,
            shadow_offset: [0.0, 0.0],
            shadow_color: [0.0, 0.0, 0.0, 0.0],
        };

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-backdrop-blur"),
            });
        let stats = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut encoder,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("encode backdrop blur");
        ctx.queue().submit(Some(encoder.finish()));

        assert_eq!(stats.blur_passes_executed, 2);
        assert_eq!(stats.shadow_passes_executed, 0);
        assert_eq!(stats.output_pixels, 256 * 256);
        assert_eq!(stats.total_blur_pixels, 152 * 152);
        assert!(pipeline.has_scratch_textures());
        assert_eq!(pipeline.scratch_dimensions(), Some((w, h)));
        assert_eq!(pipeline.scratch_allocation_count(), 1);

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback blurred target");

        // 1. Every pixel strictly OUTSIDE the bounding rect [64..192, 64..192] must remain 100%
        //    crisp & identical to the original high-contrast stripes (proving scissor clipping &
        //    SDF masking).
        for y in 0..h {
            for x in 0..w {
                if !(64..192).contains(&x) || !(64..192).contains(&y) {
                    assert_eq!(
                        pixel_at(&captured.rgba, w, x, y),
                        pixel_at(&original, w, x, y),
                        "pixel ({x}, {y}) outside panel rect must remain 100% crisp and untouched"
                    );
                }
            }
        }

        // 2. Pixels in the cut-off rounded corner triangles (inside [64..192]^2 bounding box but
        //    outside the 16px rounded corner arc, e.g. (65, 65), (190, 65), (65, 190), (190, 190))
        //    must remain untouched crisp stripes!
        for &(cx, cy) in &[(65, 65), (190, 65), (65, 190), (190, 190)] {
            assert_eq!(
                pixel_at(&captured.rgba, w, cx, cy),
                pixel_at(&original, w, cx, cy),
                "rounded-corner exterior pixel ({cx}, {cy}) must be clipped cleanly by SDF"
            );
        }

        // 3. Pixels strictly INSIDE the panel rect must be measurably blurred into mid-gray
        //    intermediate values (far from pure 0 or pure 255 stripes).
        let mut interior_checked = 0_usize;
        for y in 84..172 {
            for x in 84..172 {
                let px = pixel_at(&captured.rgba, w, x, y);
                assert!(
                    (85..=170).contains(&px[0])
                        && (85..=170).contains(&px[1])
                        && (85..=170).contains(&px[2]),
                    "expected mid-gray blurred pixel inside panel at ({x}, {y}), got {px:?}"
                );
                interior_checked += 1;
            }
        }
        assert!(interior_checked > 5000);

        // 4. Re-encoding another frame at the same output size/format reuses scratch textures with
        //    zero additional allocations.
        let mut enc_2 = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-backdrop-blur-reuse"),
            });
        let _ = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut enc_2,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("second encode reuses scratch");
        ctx.queue().submit(Some(enc_2.finish()));
        assert_eq!(
            pipeline.scratch_allocation_count(),
            1,
            "steady-state frame must reuse ping-pong scratch textures without reallocating"
        );

        // 5. Invalidate drops scratch textures cleanly.
        pipeline.invalidate();
        assert!(!pipeline.has_scratch_textures());
        assert_eq!(pipeline.scratch_dimensions(), None);
    }

    #[test]
    fn analytical_drop_shadow_darkens_outer_perimeter_smoothly_without_allocating_blur_scratch() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 256_u32;
        let h = 256_u32;
        // Bright uniform gray backdrop so drop-shadow darkening is crystal clear.
        let base_color = [220_u8, 220, 220, 255];
        let original = make_solid_rgba(w, h, base_color);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

        let region = BackdropBlurRegion {
            rect: Rect::new(64.0, 64.0, 128.0, 128.0),
            corner_radius_px: 12.0,
            blur_px: 0, // shadow-only: must NOT allocate blur scratch textures!
            opacity_u8: 255,
            tint_rgba: [0.0, 0.0, 0.0, 0.0],
            shadow_radius_px: 16.0,
            shadow_offset: [0.0, 4.0],
            shadow_color: [0.0, 0.0, 0.0, 0.75],
        };

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-drop-shadow"),
            });
        let stats = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut encoder,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            )
            .expect("encode drop shadow");
        ctx.queue().submit(Some(encoder.finish()));

        assert_eq!(stats.blur_passes_executed, 0);
        assert_eq!(stats.shadow_passes_executed, 1);
        assert!(
            !pipeline.has_scratch_textures(),
            "shadow-only pass with blur_px == 0 must not allocate blur scratch textures"
        );

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback shadow target");

        // Interior of the panel rect is masked cleanly (unchanged from base_color).
        assert_eq!(
            pixel_at(&captured.rgba, w, 128, 128),
            base_color,
            "drop shadow must be masked cleanly outside the panel interior"
        );

        // Far outside the shadow scissor box remains completely untouched.
        assert_eq!(
            pixel_at(&captured.rgba, w, 4, 4),
            base_color,
            "far background outside shadow scissor must remain untouched"
        );

        // Just outside the bottom perimeter (offset +4px downward) must be smoothly darkened,
        // monotonically brightening as distance from the panel edge increases.
        let near = pixel_at(&captured.rgba, w, 128, 194)[0];
        let mid = pixel_at(&captured.rgba, w, 128, 202)[0];
        let far = pixel_at(&captured.rgba, w, 128, 214)[0];
        assert!(
            near < base_color[0] - 40,
            "near outer perimeter must be noticeably darkened (base={}, near={near})",
            base_color[0]
        );
        assert!(
            near < mid && mid < far && far <= base_color[0],
            "drop shadow must fall off smoothly with distance: near={near}, mid={mid}, far={far}"
        );

        // DeviceLost check
        ctx.mark_lost();
        let mut lost_enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-blur-lost"),
            });
        assert!(matches!(
            pipeline.encode_region_backdrop(
                &ctx,
                &mut lost_enc,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &region,
            ),
            Err(GpuError::DeviceLost)
        ));
    }

    #[test]
    fn multi_region_single_encoder_with_tint_and_bgra_format_switch() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut pipeline = BackdropBlurPipeline::new();

        let w = 256_u32;
        let h = 192_u32;
        let original = make_vertical_stripe_rgba(w, h, 4);
        let (_scene_tex, scene_view) = create_scene_texture(&ctx, w, h, &original);
        let (target_tex, target_view) = create_scene_texture(&ctx, w, h, &original);

        // Two distinct panels encoded into ONE CommandEncoder with different tints and blur radii:
        // verifies dynamic uniform ring offsets keep each panel's uniforms independent.
        let regions = [
            BackdropBlurRegion {
                rect: Rect::new(16.0, 24.0, 96.0, 96.0),
                corner_radius_px: 10.0,
                blur_px: 10,
                opacity_u8: 255,
                tint_rgba: [0.0, 0.2, 0.9, 0.5], // cool blue tint
                shadow_radius_px: 8.0,
                shadow_offset: [0.0, 3.0],
                shadow_color: [0.0, 0.0, 0.0, 0.5],
            },
            BackdropBlurRegion {
                rect: Rect::new(144.0, 24.0, 96.0, 96.0),
                corner_radius_px: 10.0,
                blur_px: 10,
                opacity_u8: 255,
                tint_rgba: [0.9, 0.2, 0.0, 0.5], // warm red tint
                shadow_radius_px: 8.0,
                shadow_offset: [0.0, 3.0],
                shadow_color: [0.0, 0.0, 0.0, 0.5],
            },
        ];

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-multi-region"),
            });
        let stats = pipeline
            .encode_regions_backdrop(
                &ctx,
                &mut encoder,
                &scene_view,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                &regions,
            )
            .expect("encode multiple regions into single encoder");
        ctx.queue().submit(Some(encoder.finish()));

        assert_eq!(stats.blur_passes_executed, 4);
        assert_eq!(stats.shadow_passes_executed, 2);
        assert_eq!(pipeline.scratch_allocation_count(), 1);

        let mut readback = AsyncCaptureReadback::new();
        let captured = readback
            .read_region_sync(
                &ctx,
                &target_tex,
                wgpu::TextureFormat::Rgba8Unorm,
                (w, h),
                CaptureCropRect::full(w, h),
            )
            .expect("readback multi-region target");

        // Left panel interior must be blue-tinted (B significantly greater than R).
        let left_px = pixel_at(&captured.rgba, w, 64, 72);
        assert!(
            left_px[2] > left_px[0].saturating_add(60),
            "left panel must preserve blue tint in shared encoder, got {left_px:?}"
        );

        // Right panel interior must be red-tinted (R significantly greater than B).
        let right_px = pixel_at(&captured.rgba, w, 192, 72);
        assert!(
            right_px[0] > right_px[2].saturating_add(60),
            "right panel must preserve red tint in shared encoder, got {right_px:?}"
        );

        // Switching target format to Bgra8Unorm lazily compiles Bgra8Unorm pipelines and
        // reallocates scratch targets for the new format cleanly.
        let bgra_tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-blur-bgra"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let bgra_view = bgra_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut bgra_enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-blur-bgra-enc"),
            });
        let bgra_stats = pipeline
            .encode_region_backdrop(
                &ctx,
                &mut bgra_enc,
                &bgra_view,
                &bgra_view,
                wgpu::TextureFormat::Bgra8Unorm,
                (w, h),
                &regions[0],
            )
            .expect("encode Bgra8Unorm region");
        ctx.queue().submit(Some(bgra_enc.finish()));
        assert_eq!(bgra_stats.blur_passes_executed, 2);
        assert_eq!(pipeline.scratch_allocation_count(), 2);
    }
}
