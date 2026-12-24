// SPDX-License-Identifier: MIT

//! Back-to-front scene descriptions and borrowed resource inputs.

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

/// Sampling and pixel-format conversion flags for a [`SceneQuad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SceneQuadFlags {
    /// Ignore the sampled alpha channel and force `alpha = 1.0` (for `XRGB*` / `XBGR*` formats).
    pub force_opaque: bool,
    /// Swap the red and blue channels in the fragment shader (for `AR30` / `XR30` formats where
    /// [`ClientFormatInfo::swaps_red_blue`] returns `true`).
    pub swap_rb: bool,
    /// Premultiply `rgb` by `a` after sampling (set for straight-alpha textures; leave `false`
    /// for premultiplied Wayland surfaces and Rune panel/SSD textures).
    pub straight_alpha: bool,
    /// Sample full-screen texture using screen-space UVs derived from fragment position
    /// (used for tiled backdrop blur under non-identity window transforms).
    pub screen_space_uv: bool,
}

impl SceneQuadFlags {
    /// Derives [`SceneQuadFlags`] from a [`ClientFormatInfo`] (setting `force_opaque` for `XRGB*`
    /// / `XBGR*` and `swap_rb` for `AR30` / `XR30`, assuming Wayland premultiplied alpha).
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

/// Axis-aligned rounded-rectangle clip mask in a [`SceneQuad`]'s unscaled, unrotated logical
/// coordinate space (before `pose.scale` and `pose.rotation` around `pose.anchor`).
///
/// Allows child surfaces (such as Wayland subsurfaces or partially cropped root surfaces) to be
/// clipped cleanly against their parent window's rounded content rectangle without rounding the
/// child quad's own interior corners.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundedClipRect {
    /// Unscaled logical bounding rectangle to clip against.
    pub rect: Rect,
    /// Corner radius in unscaled logical pixels (`0.0` = sharp rectangular clip).
    pub corner_radius_px: f32,
}

impl RoundedClipRect {
    /// Creates a [`RoundedClipRect`] from an unscaled logical rectangle and corner radius.
    #[must_use]
    pub const fn new(rect: Rect, corner_radius_px: f32) -> Self {
        Self {
            rect,
            corner_radius_px,
        }
    }
}

/// Geometry, UV crop, rounded-corner SDF radius, optional rounded clip mask, opacity, and
/// sampling flags for a textured compositor quad.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneQuad {
    /// Full 2D visual pose (`rect`, `scale`, `anchor`, `rotation`, `z_index`, `opacity`).
    pub pose: WindowPose,
    /// Rounded-rectangle SDF corner radius in window-local pixels (`0.0` = sharp corners).
    pub corner_radius_px: f32,
    /// Optional rounded-rectangle clip mask in the quad's unscaled logical space (separate from
    /// `pose.rect`), evaluated with analytical SDF anti-aliasing in the fragment shader.
    pub clip_rect: Option<RoundedClipRect>,
    /// Normalized `[0.0, 1.0]` UV source crop rectangle (defaults to full texture `0, 0, 1, 1`).
    pub uv_rect: Rect,
    /// Optional explicit opacity override in `[0.0, 1.0]` replacing `pose.opacity` when `Some`
    /// (for example `Some(pose.opacity * crossfade_alpha)` during resize crossfades).
    pub opacity_override: Option<f32>,
    /// Sampling and pixel-format conversion flags.
    pub flags: SceneQuadFlags,
    /// Optional per-quad HDR/color-management uniforms (selects `scene_hdr.wgsl` when `Some` on
    /// SDR outputs or overrides default desktop-chrome parameters on `Rgba16Float` targets).
    pub color_uniforms: Option<QuadColorUniforms>,
    pub icc_digest: Option<[u8; 32]>,
}

impl SceneQuad {
    /// Creates a [`SceneQuad`] covering the full texture (`uv_rect = [0, 0, 1, 1]`) with sharp
    /// corners, no separate clip rect, and default premultiplied sampling flags.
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

    /// Returns the effective quad opacity clamped to `[0.0, 1.0]`.
    #[must_use]
    pub fn effective_opacity(&self) -> f32 {
        super::draws::clamp_opacity(self.opacity_override.unwrap_or(self.pose.opacity))
    }
}

/// Texture lookup key identifying the backing GPU texture for a [`SceneItem::TexturedQuad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SceneTextureKey {
    /// Zero-copy imported client DMA-BUF in [`DmabufImportCache`].
    ClientBuffer(ClientBufferId),
    /// Uploaded `wl_shm` client buffer in [`ShmTextureCache`].
    ShmBuffer(ClientBufferId),
    /// Cached 1×1 single-pixel texture in [`SinglePixelTextureCache`]
    /// (`wp_single_pixel_buffer_v1`).
    SinglePixel([u8; 4]),
    /// Out-of-process Rune shell panel texture in [`MemfdPanelHost`].
    ShellPanel(PanelId),
    /// Caller-supplied external `wgpu::TextureView` registered in
    /// [`SceneResources::external_views`].
    ExternalView(u64),
    /// Per-panel cached frosted-glass backdrop (and optional drop shadow) texture owned by
    /// [`BackdropBlurPipeline`] and looked up via [`SceneResources::backdrop_blur`].
    CachedBackdrop(BackdropCacheKey),
}

/// In-compositor Server-Side Decoration (SSD) draw request backed by CPU-compiled Rune instances.
#[derive(Clone)]
pub struct SsdDrawItem<'a> {
    /// Owning managed window identifier (used to pool and dirty-cache per-window SSD textures).
    pub window_id: WindowId,
    /// Full 2D visual pose (`rect`, `scale`, `anchor`, `rotation`, `opacity`) applied when
    /// compositing the SSD chrome onto the output target.
    pub pose: WindowPose,
    /// Compiled 128-byte Rune draw instances in window-local coordinates (e.g. from `kylver-ssd`).
    pub instances: &'a [Instance],
    /// Optional monotonic content revision (e.g. from `SsdSceneBuilder::sync_window_with_revision`).
    ///
    /// When `Some(rev)`, skips per-frame `bytemuck::cast_slice` / `memcmp` instance comparisons in
    /// `O(1)` whenever `rev` matches the surface's last rendered revision.
    pub content_revision: Option<u64>,
    /// Optional per-SSD HDR/color-management uniforms (matches the owning window's resolved SDR
    /// EOTF and white level on HDR outputs so titlebars sit flush against app headers).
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

/// A single back-to-front ordered draw item inside a [`SceneFrame`].
#[derive(Debug, Clone)]
pub enum SceneItem<'a> {
    /// Solid-color rounded rectangle (backdrop scrims, grow-pad strips, fallback placeholders).
    ///
    /// `color` is straight RGBA `[r, g, b, a]` in `[0.0, 1.0]` and is premultiplied in the shader
    /// before blending with `pose.opacity` and SDF corner coverage.
    SolidRect {
        /// Full 2D visual pose (`rect`, `scale`, `anchor`, `rotation`, `opacity`).
        pose: WindowPose,
        /// Corner radius in window-local pixels (`0.0` = sharp corners).
        corner_radius_px: f32,
        /// Straight RGBA fill color `[r, g, b, a]` in `[0.0, 1.0]` (or explicit `alpha_mode` when
        /// `color_uniforms` is `Some`).
        color: [f32; 4],
        /// Optional rounded-rectangle clip mask in the quad's unscaled logical space (used by HDR
        /// single-pixel buffers clipped to their parent window corners).
        clip_rect: Option<RoundedClipRect>,
        /// Optional per-rect HDR/color-management uniforms.
        color_uniforms: Option<QuadColorUniforms>,
    },
    /// Textured quad (client windows, resize crossfades, popups, panels, software cursor).
    TexturedQuad {
        /// Backing GPU texture lookup key.
        texture: SceneTextureKey,
        /// Quad pose, SDF corner radius, UV crop, opacity, and pixel-format flags.
        quad: SceneQuad,
    },
    /// In-compositor Rune SSD chrome rendered into a pooled per-window offscreen texture and
    /// composited with full [`WindowPose`] transforms in the same `CommandEncoder`.
    SsdOverlay(SsdDrawItem<'a>),
    /// Physical-pixel-aligned textured quad rendered directly in framebuffer coordinates
    /// (`[x, y, width, height]` inside `[0..output_width, 0..output_height]`), bypassing
    /// `frame.output_transform` and `frame.output_scale`.
    ///
    /// Used to composite cached per-panel frosted-glass backdrop textures from
    /// [`BackdropBlurPipeline`] 1:1 with framebuffer texel centers inside the single
    /// [`super::SceneCompositor`] render pass across all 8 [`OutputTransform`] orientations and
    /// fractional scales.
    PhysicalTexturedQuad {
        /// Backing GPU texture lookup key (typically [`SceneTextureKey::CachedBackdrop`]).
        texture: SceneTextureKey,
        /// Destination rectangle `[x, y, width, height]` in physical framebuffer pixels.
        phys_rect: [u32; 4],
        /// Optional HDR/color-management uniforms (defaults to `LinearBt2020NitsPassthrough` on
        /// `Rgba16Float` targets).
        color_uniforms: Option<QuadColorUniforms>,
    },
    /// Sets or clears an active output-local logical screen-space scissor clip for subsequent
    /// scene items until replaced or cleared with `None`.
    SetScreenClip(Option<Rect>),
}

/// Complete back-to-front scene description for one compositor render pass.
#[derive(Debug, Clone, Copy)]
pub struct SceneFrame<'a> {
    /// Physical output render target width in pixels.
    pub output_width: u32,
    /// Physical output render target height in pixels.
    pub output_height: u32,
    /// Output logical dimensions `[width, height]` after output transform (e.g. `[1280.0, 720.0]`
    /// for a `1920×1080` target at `1.5×` scale). When either component is `<= 0.0` or non-finite,
    /// derived automatically from `(output_width, output_height)`, `output_scale`, and
    /// `output_transform`.
    pub logical_size: [f32; 2],
    /// Fractional or integer output scale factor (`scale_120 / 120.0`, e.g. `1.0`, `1.25`, `1.5`,
    /// `2.0`). Clamped to `0.5..=4.0` (defaults to `1.0` when non-positive or non-finite).
    pub output_scale: f32,
    /// Active physical output orientation transform covering all 8 `wl_output::Transform` variants.
    pub output_transform: OutputTransform,
    /// Optional 3×3 row-major RGB color transformation matrix applied as a post-composite
    /// [`super::ColorMatrixPass`] when hardware CRTC `CTM` is unavailable. `None` or an identity matrix
    /// executes `0` extra passes and `0` extra shader work.
    pub color_matrix: Option<[f32; 9]>,
    /// Output clear color in straight RGBA `[r, g, b, a]` (used when opening the render pass with
    /// [`SceneLoadOp::Clear`]).
    pub clear_color: [f32; 4],
    /// Optional desktop-chrome HDR uniform block defining the output's default SDR EOTF and
    /// `desktop_sdr_white_nits` when rendering into an `Rgba16Float` HDR scene target (used for
    /// `clear_color` linearization, scissored clears, and chrome items omitting `color_uniforms`).
    pub hdr_chrome: Option<QuadColorUniforms>,
    /// Back-to-front ordered scene items to composite.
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
    /// Creates an unscaled, unrotated [`SceneFrame`] with `logical_size = [output_width,
    /// output_height]`, `output_scale = 1.0`, `output_transform = OutputTransform::Normal`, and
    /// `color_matrix = None`.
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

/// Load operation for a [`super::SceneCompositor::encode_pass`] render pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneLoadOp {
    /// Clear the target view to `frame.clear_color` before drawing `frame.items`.
    Clear,
    /// Preserve existing target contents (e.g. when compositing translucent shell panels on top of
    /// a `WP-B6` backdrop-blurred base pass inside the same `CommandEncoder`).
    Load,
}

/// Borrowed external `wgpu::TextureView` plus a monotonic allocation generation used to key
/// [`super::SceneCompositor`]'s bind-group cache for [`SceneTextureKey::ExternalView`].
#[derive(Clone, Copy)]
pub struct ExternalTextureRef<'a> {
    /// Borrowed texture view (`wgpu::TextureUsages::TEXTURE_BINDING` required).
    pub view: &'a wgpu::TextureView,
    /// Monotonic generation number; advance whenever `view` references a newly allocated texture.
    pub generation: u64,
}

impl fmt::Debug for ExternalTextureRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExternalTextureRef")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// Borrowed GPU texture caches, panel host, external views, and optional SSD glyph atlas consumed
/// by [`super::SceneCompositor::encode_scene_pass`].
#[derive(Default)]
pub struct SceneResources<'a> {
    /// Imported client DMA-BUF texture cache.
    pub dmabufs: Option<&'a DmabufImportCache>,
    /// Uploaded `wl_shm` client texture cache.
    pub shm: Option<&'a ShmTextureCache>,
    /// Cached 1×1 single-pixel texture cache.
    pub single_pixel: Option<&'a SinglePixelTextureCache>,
    /// Out-of-process Rune panel host (for [`SceneTextureKey::ShellPanel`]).
    pub panels: Option<&'a MemfdPanelHost>,
    /// Optional caller-provided external views keyed by [`SceneTextureKey::ExternalView`].
    pub external_views: &'a [(u64, ExternalTextureRef<'a>)],
    /// Optional [`BackdropBlurPipeline`] supplying cached per-panel backdrop textures keyed by
    /// [`SceneTextureKey::CachedBackdrop`].
    pub backdrop_blur: Option<&'a BackdropBlurPipeline>,
    /// Shared CPU-rasterized `R8` Rune glyph/icon atlas for [`SceneItem::SsdOverlay`] items.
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

/// Per-frame and cache diagnostics for [`super::SceneCompositor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SceneCompositorStats {
    /// Number of quads drawn in the current/last frame.
    pub draws_last_frame: usize,
    /// Number of [`super::SceneCompositor`] main scene render passes encoded in the current/last frame
    /// (`1` on the single-pass fast path).
    pub render_passes_last_frame: usize,
    /// Number of new texture `wgpu::BindGroup`s allocated in the current/last frame (`0` in steady
    /// state).
    pub bind_groups_created_last_frame: usize,
    /// Number of uniform slab buffer reallocations in the current/last frame (`0` in steady state).
    pub uniform_slab_grows_last_frame: usize,
    /// Number of Rune SSD offscreen passes rasterized in the current/last frame (`0` when SSD
    /// instances and sizes are unchanged).
    pub ssd_renders_last_frame: usize,
    /// Number of post-composite [`super::ColorMatrixPass`] passes executed in the current/last frame
    /// (`0` whenever `color_matrix` is `None` or identity).
    pub color_matrix_passes_last_frame: usize,
    /// Number of scissor-clipped partial compositing passes executed in the current/last frame
    /// (`0` when full-frame rendering is used).
    pub partial_passes_last_frame: usize,
    /// Total number of scissor rectangles drawn across partial passes in the current/last frame.
    pub scissor_rects_last_frame: usize,
    /// Total number of cached texture bind groups currently resident.
    pub cached_bind_groups: usize,
    /// Current dynamic uniform slab capacity in draw slots.
    pub uniform_slab_capacity: usize,
}
