//! Bare-metal DRM/GBM Vulkan external-memory scanout render targets (`ScanoutSwapchain` &
//! `ScanoutSlot`), foreign-queue KMS handoff barriers, and pure software-Vulkan CPU readback
//! fallback (`ScanoutCpuFallback`).
//!
//! All public descriptors (`ScanoutDmabufDesc`) reuse [`DmabufPlaneDesc`] and remain 100%
//! independent of Smithay and Wayland server crates so `kylver-gpu` stays cleanly layered.
//!
//! `unsafe` is tightly quarantined to Vulkan external-memory DMA-BUF render-target import, RAII
//! Vulkan resource guards, and `VK_QUEUE_FAMILY_FOREIGN_EXT` pipeline barrier recording; all
//! validation, swapchain slot management, and CPU fallback readback/copy logic are 100% safe Rust.

use std::fmt;
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};

use ash::vk;
use tracing::{debug, warn};

use crate::capture_readback::{AsyncCaptureReadback, CaptureCropRect};
use crate::client_import::{
    DmabufPlaneDesc, ImportedClientTexture, MAX_DMABUF_PLANES,
    build_external_queue_acquire_barrier, build_external_queue_release_barrier,
    collect_unique_dmabuf_images,
};
use crate::device::{VulkanHostContext, VulkanInteropHandles};
use crate::dmabuf_bridge::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
};
use crate::error::GpuError;
use crate::format_table::{
    ClientFormatInfo, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, fourcc_to_client_format,
};

/// Backend-agnostic descriptor for importing a pre-allocated GBM scanout Linux DMA-BUF slot into
/// `kylver-gpu` as a renderable `wgpu::Texture`.
#[derive(Debug, Clone, Copy)]
pub struct ScanoutDmabufDesc<'a> {
    /// Target width in pixels (must be non-zero).
    pub width: u32,
    /// Target height in pixels (must be non-zero).
    pub height: u32,
    /// Linux DRM FourCC pixel format code (must exist in [`crate::format_table`] and match a
    /// directly renderable `wgpu::TextureFormat`).
    pub fourcc: u32,
    /// Linux DRM format modifier (use [`DRM_FORMAT_MOD_INVALID`] when implicit/unspecified).
    pub modifier: u64,
    /// Plane descriptors (`1..=4` planes).
    pub planes: &'a [DmabufPlaneDesc<'a>],
}

/// Capabilities confirmed for a DRM format modifier when used as a Vulkan scanout render target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanoutModifierCaps {
    /// Whether `VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT` is supported (enables
    /// [`wgpu::TextureUsages::TEXTURE_BINDING`] so backdrop blur can sample the scanout slot
    /// directly without an intermediate render target).
    pub supports_sampled: bool,
    /// Whether `VK_FORMAT_FEATURE_TRANSFER_SRC_BIT` is supported (enables
    /// [`wgpu::TextureUsages::COPY_SRC`] for zero-re-render screenshot/recording capture reuse).
    pub supports_transfer_src: bool,
}

/// A pre-allocated DRM/GBM scanout DMA-BUF slot imported once into [`VulkanHostContext`] as a
/// renderable `wgpu::Texture` (`RENDER_ATTACHMENT | COPY_SRC` and optional `TEXTURE_BINDING`).
pub struct ScanoutSlot {
    // Field order is load-bearing: `view` MUST drop before `texture` so the `wgpu::TextureView`
    // is always released before its parent `wgpu::Texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    slot_key: u64,
    width: u32,
    height: u32,
    format_info: ClientFormatInfo,
    modifier: u64,
    raw_image: vk::Image,
    supports_sampling: bool,
    supports_copy_src: bool,
    generation: u64,
}

impl fmt::Debug for ScanoutSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScanoutSlot")
            .field("slot_key", &self.slot_key)
            .field("generation", &self.generation)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format_info", &self.format_info)
            .field("modifier", &format_args!("{:#x}", self.modifier))
            .field("supports_sampling", &self.supports_sampling)
            .field("supports_copy_src", &self.supports_copy_src)
            .finish_non_exhaustive()
    }
}

impl ScanoutSlot {
    /// Returns the caller-assigned stable key identifying this scanout slot (e.g. DRM framebuffer
    /// handle or swapchain buffer handle).
    #[must_use]
    pub const fn slot_key(&self) -> u64 {
        self.slot_key
    }

    /// Returns a monotonic allocation generation that advances whenever this slot's backing
    /// texture is imported or recreated, enabling cached [`crate::BackdropBlurPipeline`] source
    /// bind groups.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the underlying renderable `wgpu::Texture`.
    #[must_use]
    pub const fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// Returns the default `wgpu::TextureView` suitable for `SceneCompositor` render passes.
    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Returns the `wgpu::TextureFormat` of this scanout render target.
    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        self.format_info.wgpu_format
    }

    /// Returns full DRM/Vulkan/`wgpu` pixel format metadata for this slot.
    #[must_use]
    pub const fn format_info(&self) -> ClientFormatInfo {
        self.format_info
    }

    /// Returns the target width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the target height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns `(width, height)` in pixels.
    #[must_use]
    pub const fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Returns the Linux DRM format modifier of the backing GBM buffer.
    #[must_use]
    pub const fn modifier(&self) -> u64 {
        self.modifier
    }

    /// Returns the non-owning raw `vk::Image` handle used for foreign-queue KMS handoff barriers.
    #[must_use]
    pub const fn raw_image(&self) -> vk::Image {
        self.raw_image
    }

    /// Returns `true` if this scanout slot supports [`wgpu::TextureUsages::TEXTURE_BINDING`].
    #[must_use]
    pub const fn supports_sampling(&self) -> bool {
        self.supports_sampling
    }

    /// Returns `true` if this scanout slot supports [`wgpu::TextureUsages::COPY_SRC`].
    #[must_use]
    pub const fn supports_copy_src(&self) -> bool {
        self.supports_copy_src
    }

    fn matches_desc(&self, desc: &ScanoutDmabufDesc<'_>) -> bool {
        self.width == desc.width
            && self.height == desc.height
            && self.format_info.fourcc == desc.fourcc
            && self.modifier == desc.modifier
    }
}

/// Per-output cache of pre-allocated GBM scanout DMA-BUF slots imported once as renderable
/// `wgpu::Texture`s (typically triple-buffered, 3–4 slots) with zero per-frame imports or
/// allocations in steady state.
#[derive(Debug)]
pub struct ScanoutSwapchain {
    slots: Vec<ScanoutSlot>,
    next_generation: u64,
}

impl Default for ScanoutSwapchain {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanoutSwapchain {
    /// Creates an empty [`ScanoutSwapchain`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: Vec::new(),
            next_generation: 1,
        }
    }

    /// Imports `desc` as a renderable [`ScanoutSlot`] keyed by `slot_key` if not already cached
    /// (or if dimensions/format/modifier changed), returning a reference to the cached slot with
    /// zero per-frame allocations on cache hits.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `desc.width == 0 || desc.height == 0` or
    ///   dimensions exceed `max_texture_dimension_2d`.
    /// - Returns [`GpuError::ScanoutTarget`] if the FourCC, plane count, stride, offset, DRM
    ///   modifier features, or Vulkan external-memory import fails.
    pub fn import_slot(
        &mut self,
        ctx: &VulkanHostContext,
        slot_key: u64,
        desc: &ScanoutDmabufDesc<'_>,
    ) -> Result<&ScanoutSlot, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        if let Some(existing_idx) = self.slots.iter().position(|s| s.slot_key == slot_key) {
            if self.slots[existing_idx].matches_desc(desc) {
                return Ok(&self.slots[existing_idx]);
            }
            let max_dim = ctx.device().limits().max_texture_dimension_2d;
            let format_info = validate_scanout_desc(desc, max_dim)?;
            let mut replacement = import_scanout_slot(ctx, slot_key, desc, format_info)?;
            replacement.generation = self.next_generation;
            self.next_generation = self.next_generation.wrapping_add(1).max(1);
            self.slots[existing_idx] = replacement;
            return Ok(&self.slots[existing_idx]);
        }

        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        let format_info = validate_scanout_desc(desc, max_dim)?;
        let mut imported = import_scanout_slot(ctx, slot_key, desc, format_info)?;
        imported.generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.slots.push(imported);
        let idx = self.slots.len() - 1;
        Ok(&self.slots[idx])
    }

    /// Looks up a previously imported [`ScanoutSlot`] by `slot_key`.
    #[must_use]
    pub fn get_slot(&self, slot_key: u64) -> Option<&ScanoutSlot> {
        self.slots.iter().find(|s| s.slot_key == slot_key)
    }

    /// Removes a single slot by `slot_key`, returning `true` if a slot was removed.
    pub fn remove_slot(&mut self, slot_key: u64) -> bool {
        if let Some(idx) = self.slots.iter().position(|s| s.slot_key == slot_key) {
            self.slots.swap_remove(idx);
            true
        } else {
            false
        }
    }

    /// Drops all imported scanout slots (call on output resize, VT resume, or before recreating
    /// [`VulkanHostContext`] on `GPU_LOST`).
    pub fn clear(&mut self) {
        self.slots.clear();
    }

    /// Returns the number of currently imported scanout slots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Returns `true` if no scanout slots are currently imported.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// Pure, zero-`unsafe` internal render target and CPU pixel readback helper for software Vulkan
/// (`!ctx.supports_dmabuf_export()`, such as `llvmpipe` on a KMS card).
///
/// Renders into a lazily allocated internal `wgpu::Texture` (`RENDER_ATTACHMENT | TEXTURE_BINDING
/// | COPY_SRC`) and reads back tightly packed pixels via [`AsyncCaptureReadback`] so software KMS
/// backends can blit cleanly into linear/dumb DRM scanout buffers without panicking.
#[derive(Debug, Default)]
pub struct ScanoutCpuFallback {
    target: Option<CpuFallbackTarget>,
    readback: AsyncCaptureReadback,
}

struct CpuFallbackTarget {
    // Field order is load-bearing: `view` MUST drop before `texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl fmt::Debug for CpuFallbackTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CpuFallbackTarget")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl ScanoutCpuFallback {
    /// Creates an empty [`ScanoutCpuFallback`] helper with zero initial GPU allocations.
    #[must_use]
    pub fn new() -> Self {
        Self {
            target: None,
            readback: AsyncCaptureReadback::with_slot_count(1),
        }
    }

    /// Lazily allocates (or reuses) an internal `wgpu::Texture` matching `(width, height, format)`
    /// and returns `(&texture, &view)` ready for `SceneCompositor` rendering.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `width == 0 || height == 0` or dimensions
    ///   exceed `max_texture_dimension_2d`.
    /// - Returns [`GpuError::ScanoutTarget`] if `format` is not an 8-bit RGBA/BGRA format
    ///   supported by CPU readback.
    pub fn ensure_target(
        &mut self,
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Result<(&wgpu::Texture, &wgpu::TextureView), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        if !matches!(
            format,
            wgpu::TextureFormat::Rgba8Unorm
                | wgpu::TextureFormat::Rgba8UnormSrgb
                | wgpu::TextureFormat::Bgra8Unorm
                | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            return Err(GpuError::ScanoutTarget(format!(
                "CPU scanout fallback requires 8-bit RGBA/BGRA format, got {format:?}"
            )));
        }

        let needs_alloc = self
            .target
            .as_ref()
            .is_none_or(|t| t.width != width || t.height != height || t.format != format);
        if needs_alloc {
            let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
                label: Some("kylver-scanout-cpu-fallback"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.target = Some(CpuFallbackTarget {
                view,
                texture,
                width,
                height,
                format,
            });
        }

        let target = self.target.as_ref().ok_or_else(|| {
            GpuError::ScanoutTarget("CPU fallback target missing after allocation".to_owned())
        })?;
        Ok((&target.texture, &target.view))
    }

    /// Returns the currently allocated internal fallback `wgpu::Texture`, if any.
    #[must_use]
    pub fn target_texture(&self) -> Option<&wgpu::Texture> {
        self.target.as_ref().map(|t| &t.texture)
    }

    /// Returns the currently allocated internal fallback `wgpu::TextureView`, if any.
    #[must_use]
    pub fn target_view(&self) -> Option<&wgpu::TextureView> {
        self.target.as_ref().map(|t| &t.view)
    }

    /// Returns the format of the currently allocated fallback target, if any.
    #[must_use]
    pub fn target_format(&self) -> Option<wgpu::TextureFormat> {
        self.target.as_ref().map(|t| t.format)
    }

    /// Returns `(width, height)` of the currently allocated fallback target, if any.
    #[must_use]
    pub fn target_size(&self) -> Option<(u32, u32)> {
        self.target.as_ref().map(|t| (t.width, t.height))
    }

    /// Synchronously reads back the full fallback render target as tightly packed opaque RGBA8
    /// bytes (`width * height * 4`).
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::ScanoutTarget`] if no fallback target has been allocated yet.
    /// - Returns [`GpuError::Poll`] if GPU readback fails.
    pub fn readback_rgba(&mut self, ctx: &VulkanHostContext) -> Result<Vec<u8>, GpuError> {
        let Some(target) = self.target.as_ref() else {
            return Err(GpuError::ScanoutTarget(
                "cannot read back CPU scanout fallback before ensure_target".to_owned(),
            ));
        };
        let crop = CaptureCropRect::full(target.width, target.height);
        let result = self.readback.read_region_sync(
            ctx,
            &target.texture,
            target.format,
            (target.width, target.height),
            crop,
        )?;
        Ok(result.rgba)
    }

    /// Synchronously reads back the full fallback render target and packs pixels to match
    /// `dst_fourcc` (`ARGB8888`/`XRGB8888` as little-endian `[B, G, R, 255]`, or
    /// `ABGR8888`/`XBGR8888` as little-endian `[R, G, B, 255]`).
    ///
    /// # Errors
    /// Returns [`GpuError::ScanoutTarget`] if `dst_fourcc` is unsupported or no target is
    /// allocated, or [`GpuError::DeviceLost`] / [`GpuError::Poll`] on readback failure.
    pub fn readback_for_fourcc(
        &mut self,
        ctx: &VulkanHostContext,
        dst_fourcc: u32,
    ) -> Result<Vec<u8>, GpuError> {
        let swap_rb = match dst_fourcc {
            DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 => true,
            DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888 => false,
            other => {
                return Err(GpuError::ScanoutTarget(format!(
                    "unsupported CPU scanout destination FourCC {other:#010x}"
                )));
            }
        };
        let mut pixels = self.readback_rgba(ctx)?;
        if swap_rb {
            for px in pixels.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        Ok(pixels)
    }

    /// Releases the internal fallback texture and readback staging ring (call on resize, VT
    /// resume, or `GPU_LOST`).
    pub fn clear(&mut self) {
        self.target = None;
        self.readback.reset_for_gpu_lost();
    }
}

/// Copies tightly packed 4-bpp pixels (`width * height * 4`) row-by-row into a strided scanout
/// destination buffer (e.g. a mapped KMS dumb buffer or linear GBM BO).
///
/// # Errors
/// Returns [`GpuError::InvalidDimensions`] if `width == 0 || height == 0`, or
/// [`GpuError::ScanoutTarget`] if `dst_stride < width * 4` or either slice is too short.
pub fn copy_packed_pixels_to_strided(
    src: &[u8],
    width: u32,
    height: u32,
    dst: &mut [u8],
    dst_stride: u32,
) -> Result<(), GpuError> {
    if width == 0 || height == 0 {
        return Err(GpuError::InvalidDimensions { width, height });
    }
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or_else(|| GpuError::ScanoutTarget("scanout row byte size overflow".to_owned()))?;
    let stride = usize::try_from(dst_stride)
        .map_err(|_| GpuError::ScanoutTarget("scanout stride overflows usize".to_owned()))?;
    if stride < row_bytes {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout destination stride {dst_stride} is smaller than row bytes {row_bytes}"
        )));
    }
    let rows = usize::try_from(height)
        .map_err(|_| GpuError::ScanoutTarget("scanout height overflows usize".to_owned()))?;
    let required_src = row_bytes
        .checked_mul(rows)
        .ok_or_else(|| GpuError::ScanoutTarget("scanout source length overflow".to_owned()))?;
    if src.len() < required_src {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout source buffer length {} is smaller than required {required_src}",
            src.len()
        )));
    }
    let required_dst = rows
        .checked_sub(1)
        .and_then(|prefix_rows| prefix_rows.checked_mul(stride))
        .and_then(|prefix| prefix.checked_add(row_bytes))
        .ok_or_else(|| GpuError::ScanoutTarget("scanout destination length overflow".to_owned()))?;
    if dst.len() < required_dst {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout destination buffer length {} is smaller than required {required_dst}",
            dst.len()
        )));
    }

    for row in 0..rows {
        let src_start = row * row_bytes;
        let dst_start = row * stride;
        dst[dst_start..dst_start + row_bytes]
            .copy_from_slice(&src[src_start..src_start + row_bytes]);
    }
    Ok(())
}

/// Builds a `VkImageMemoryBarrier` acquiring queue-family ownership of a scanout `VkImage` from
/// `VK_QUEUE_FAMILY_FOREIGN_EXT` into `queue_family_index` and transitioning its layout from
/// `UNDEFINED` to `COLOR_ATTACHMENT_OPTIMAL` for full-frame rendering.
pub fn scanout_acquire_barrier(
    image: vk::Image,
    queue_family_index: u32,
) -> vk::ImageMemoryBarrier<'static> {
    build_scanout_acquire_barrier(image, vk::QUEUE_FAMILY_FOREIGN_EXT, queue_family_index)
}

/// Builds a `VkImageMemoryBarrier` releasing queue-family ownership of a scanout `VkImage` from
/// `queue_family_index` back to `VK_QUEUE_FAMILY_FOREIGN_EXT` and transitioning its layout from
/// `COLOR_ATTACHMENT_OPTIMAL` to `GENERAL` for DRM/KMS scanout handoff.
pub fn scanout_release_barrier(
    image: vk::Image,
    queue_family_index: u32,
) -> vk::ImageMemoryBarrier<'static> {
    build_scanout_release_barrier(image, vk::QUEUE_FAMILY_FOREIGN_EXT, queue_family_index)
}

/// Builds an acquire `VkImageMemoryBarrier` using the selected external queue family
/// (`VK_QUEUE_FAMILY_FOREIGN_EXT`, `VK_QUEUE_FAMILY_EXTERNAL`, or `VK_QUEUE_FAMILY_IGNORED`).
///
/// Honors Vulkan `VUID-VkImageMemoryBarrier-srcQueueFamilyIndex-04070`: when
/// `external_queue_family == vk::QUEUE_FAMILY_IGNORED`, both queue-family indices are set to
/// `VK_QUEUE_FAMILY_IGNORED`.
fn build_scanout_acquire_barrier(
    image: vk::Image,
    external_queue_family: u32,
    local_queue_family: u32,
) -> vk::ImageMemoryBarrier<'static> {
    let (src_qf, dst_qf) = if external_queue_family == vk::QUEUE_FAMILY_IGNORED {
        (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
    } else {
        (external_queue_family, local_queue_family)
    };
    vk::ImageMemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::empty())
        .dst_access_mask(
            vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        )
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .src_queue_family_index(src_qf)
        .dst_queue_family_index(dst_qf)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
}

/// Builds a release `VkImageMemoryBarrier` using the selected external queue family
/// (`VK_QUEUE_FAMILY_FOREIGN_EXT`, `VK_QUEUE_FAMILY_EXTERNAL`, or `VK_QUEUE_FAMILY_IGNORED`).
fn build_scanout_release_barrier(
    image: vk::Image,
    external_queue_family: u32,
    local_queue_family: u32,
) -> vk::ImageMemoryBarrier<'static> {
    let (src_qf, dst_qf) = if external_queue_family == vk::QUEUE_FAMILY_IGNORED {
        (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
    } else {
        (local_queue_family, external_queue_family)
    };
    vk::ImageMemoryBarrier::default()
        .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
        .dst_access_mask(vk::AccessFlags::empty())
        .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .new_layout(vk::ImageLayout::GENERAL)
        .src_queue_family_index(src_qf)
        .dst_queue_family_index(dst_qf)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
}

fn select_external_queue_family(ctx: &VulkanHostContext) -> u32 {
    if ctx.supports_dmabuf_export() {
        if ctx.capabilities().supports_queue_family_foreign {
            vk::QUEUE_FAMILY_FOREIGN_EXT
        } else {
            vk::QUEUE_FAMILY_EXTERNAL
        }
    } else {
        vk::QUEUE_FAMILY_IGNORED
    }
}

/// Pipeline stage masks and batched `VkImageMemoryBarrier`s recorded into a single pre-scene or
/// post-scene composited barrier `CommandEncoder`.
#[derive(Debug)]
struct CompositedBarrierBatch {
    src_stage_mask: vk::PipelineStageFlags,
    dst_stage_mask: vk::PipelineStageFlags,
    barriers: Vec<vk::ImageMemoryBarrier<'static>>,
}

/// Builds a merged pre-scene acquire barrier batch combining an optional scanout render-target
/// acquire (`UNDEFINED -> COLOR_ATTACHMENT_OPTIMAL`) and any unique client DMA-BUF texture
/// acquires (`GENERAL -> SHADER_READ_ONLY_OPTIMAL`) into a single `vkCmdPipelineBarrier`.
///
/// Returns `None` when neither a non-null scanout image nor any non-null client DMA-BUF image is
/// present, allowing callers to skip allocating a `CommandEncoder` entirely.
fn build_composited_acquire_barriers(
    scanout_image: Option<vk::Image>,
    client_images: &[vk::Image],
    external_qf: u32,
    local_qf: u32,
) -> Option<CompositedBarrierBatch> {
    let scanout_img = scanout_image.filter(|&img| img != vk::Image::null());
    let mut dst_stage_mask = vk::PipelineStageFlags::empty();
    let mut barriers = Vec::with_capacity(usize::from(scanout_img.is_some()) + client_images.len());
    let mut seen_client: Vec<vk::Image> = Vec::with_capacity(client_images.len());

    if let Some(img) = scanout_img {
        dst_stage_mask |= vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
        barriers.push(build_scanout_acquire_barrier(img, external_qf, local_qf));
    }

    for &img in client_images {
        if img == vk::Image::null() || scanout_img == Some(img) || seen_client.contains(&img) {
            continue;
        }
        seen_client.push(img);
        dst_stage_mask |=
            vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER;
        barriers.push(build_external_queue_acquire_barrier(
            img,
            external_qf,
            local_qf,
        ));
    }

    if barriers.is_empty() {
        return None;
    }

    Some(CompositedBarrierBatch {
        src_stage_mask: vk::PipelineStageFlags::TOP_OF_PIPE,
        dst_stage_mask,
        barriers,
    })
}

/// Builds a merged post-scene release barrier batch combining any unique client DMA-BUF texture
/// releases (`SHADER_READ_ONLY_OPTIMAL -> GENERAL`) and an optional scanout render-target release
/// (`COLOR_ATTACHMENT_OPTIMAL -> GENERAL`) into a single `vkCmdPipelineBarrier`.
///
/// Returns `None` when neither a non-null scanout image nor any non-null client DMA-BUF image is
/// present, allowing callers to skip allocating a `CommandEncoder` entirely.
fn build_composited_release_barriers(
    scanout_image: Option<vk::Image>,
    client_images: &[vk::Image],
    external_qf: u32,
    local_qf: u32,
) -> Option<CompositedBarrierBatch> {
    let scanout_img = scanout_image.filter(|&img| img != vk::Image::null());
    let mut src_stage_mask = vk::PipelineStageFlags::empty();
    let mut barriers = Vec::with_capacity(usize::from(scanout_img.is_some()) + client_images.len());
    let mut seen_client: Vec<vk::Image> = Vec::with_capacity(client_images.len());

    for &img in client_images {
        if img == vk::Image::null() || scanout_img == Some(img) || seen_client.contains(&img) {
            continue;
        }
        seen_client.push(img);
        src_stage_mask |=
            vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER;
        barriers.push(build_external_queue_release_barrier(
            img,
            external_qf,
            local_qf,
        ));
    }

    if let Some(img) = scanout_img {
        src_stage_mask |= vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
        barriers.push(build_scanout_release_barrier(img, external_qf, local_qf));
    }

    if barriers.is_empty() {
        return None;
    }

    Some(CompositedBarrierBatch {
        src_stage_mask,
        dst_stage_mask: vk::PipelineStageFlags::BOTTOM_OF_PIPE,
        barriers,
    })
}

#[expect(
    unsafe_code,
    reason = "recording a batched Vulkan image memory barrier into a wgpu CommandEncoder requires unsafe as_hal_mut, raw_handle, and vkCmdPipelineBarrier"
)]
fn record_barrier_batch(
    interop: &VulkanInteropHandles,
    encoder: &mut wgpu::CommandEncoder,
    batch: &CompositedBarrierBatch,
) -> bool {
    if batch.barriers.is_empty() {
        return false;
    }

    let record = |hal_enc: Option<&mut wgpu_hal::vulkan::CommandEncoder>| -> bool {
        let Some(hal_enc) = hal_enc else {
            return false;
        };
        // SAFETY: `hal_enc` is open in recording state via `wgpu-core`'s `as_hal_mut`; we never
        // manually destroy the returned command buffer.
        let cmd_buf = unsafe { hal_enc.raw_handle() };
        if cmd_buf == vk::CommandBuffer::null() {
            return false;
        }
        // SAFETY: `cmd_buf` is a live recording command buffer on `interop.device()`, all stage
        // masks match the access masks of `batch.barriers`, and every `VkImage` in `batch.barriers`
        // is alive for the duration of this borrow.
        unsafe {
            interop.device().cmd_pipeline_barrier(
                cmd_buf,
                batch.src_stage_mask,
                batch.dst_stage_mask,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &batch.barriers,
            );
        }
        true
    };

    // SAFETY: `encoder` was created on `ctx.device()` and is open for recording. `record` does not
    // destroy or reset the underlying Vulkan command encoder or command buffer.
    unsafe { encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(record) }
}

/// Records an acquire barrier for `slot` into a dedicated raw `wgpu::CommandEncoder` transitioning
/// its `VkImage` from `UNDEFINED` / foreign queue ownership to `COLOR_ATTACHMENT_OPTIMAL`.
///
/// # `wgpu` Encoding Constraint
/// `wgpu` forbids mixing raw HAL commands (`CommandEncoder::as_hal_mut`) with high-level `wgpu`
/// render/compute passes on the **same** `CommandEncoder`. Use a dedicated `CommandEncoder` (or
/// [`encode_scanout_acquire`] / [`encode_composited_acquire_barriers`]).
pub fn record_scanout_acquire(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: &ScanoutSlot,
) -> bool {
    record_composited_acquire_barriers(ctx, encoder, Some(slot), &[])
}

/// Records a release barrier for `slot` into a dedicated raw `wgpu::CommandEncoder` transitioning
/// its `VkImage` from `COLOR_ATTACHMENT_OPTIMAL` to `GENERAL` and releasing queue-family ownership
/// to `VK_QUEUE_FAMILY_FOREIGN_EXT` (or `EXTERNAL` / `IGNORED`) for DRM/KMS scanout.
///
/// # `wgpu` Encoding Constraint
/// `wgpu` forbids mixing raw HAL commands (`CommandEncoder::as_hal_mut`) with high-level `wgpu`
/// render/compute passes on the **same** `CommandEncoder`. Use a dedicated `CommandEncoder` (or
/// [`encode_scanout_release`] / [`encode_composited_release_barriers`]).
pub fn record_scanout_release(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: &ScanoutSlot,
) -> bool {
    record_composited_release_barriers(ctx, encoder, Some(slot), &[])
}

/// Records merged pre-scene acquire barriers for an optional scanout render target (`slot`) and
/// any unique client DMA-BUF `client_textures` into a single dedicated raw `wgpu::CommandEncoder`
/// using one `vkCmdPipelineBarrier`.
///
/// Returns `true` if a Vulkan pipeline barrier was recorded, or `false` if `ctx.gpu_lost()`,
/// Vulkan interop is unavailable, neither `slot` nor `client_textures` contains a valid image, or
/// the encoder is not backed by Vulkan.
pub fn record_composited_acquire_barriers(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: Option<&ScanoutSlot>,
    client_textures: &[&ImportedClientTexture],
) -> bool {
    if ctx.gpu_lost() {
        return false;
    }
    let Some(interop) = ctx.interop() else {
        return false;
    };
    let client_images = collect_unique_dmabuf_images(client_textures);
    let external_qf = select_external_queue_family(ctx);
    let local_qf = interop.queue_family_index();
    let Some(batch) = build_composited_acquire_barriers(
        slot.map(ScanoutSlot::raw_image),
        &client_images,
        external_qf,
        local_qf,
    ) else {
        return false;
    };
    record_barrier_batch(interop, encoder, &batch)
}

/// Records merged post-scene release barriers for any unique client DMA-BUF `client_textures` and
/// an optional scanout render target (`slot`) into a single dedicated raw `wgpu::CommandEncoder`
/// using one `vkCmdPipelineBarrier`.
///
/// Returns `true` if a Vulkan pipeline barrier was recorded, or `false` if `ctx.gpu_lost()`,
/// Vulkan interop is unavailable, neither `slot` nor `client_textures` contains a valid image, or
/// the encoder is not backed by Vulkan.
pub fn record_composited_release_barriers(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: Option<&ScanoutSlot>,
    client_textures: &[&ImportedClientTexture],
) -> bool {
    if ctx.gpu_lost() {
        return false;
    }
    let Some(interop) = ctx.interop() else {
        return false;
    };
    let client_images = collect_unique_dmabuf_images(client_textures);
    let external_qf = select_external_queue_family(ctx);
    let local_qf = interop.queue_family_index();
    let Some(batch) = build_composited_release_barriers(
        slot.map(ScanoutSlot::raw_image),
        &client_images,
        external_qf,
        local_qf,
    ) else {
        return false;
    };
    record_barrier_batch(interop, encoder, &batch)
}

/// Allocates and finishes a single pre-scene `wgpu::CommandBuffer` containing merged acquire
/// barriers for an optional scanout `slot` and all unique client DMA-BUF `client_textures`, ready
/// to prepend to `[pre_barrier_cmd?, scene_cmd, post_barrier_cmd?]` (`3` encoders max instead of
/// `5`).
///
/// Returns `None` without allocating an encoder if `ctx.gpu_lost()`, `ctx.interop().is_none()`, or
/// neither `slot` nor `client_textures` contains a valid Vulkan image.
#[must_use]
pub fn encode_composited_acquire_barriers(
    ctx: &VulkanHostContext,
    slot: Option<&ScanoutSlot>,
    client_textures: &[&ImportedClientTexture],
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() {
        return None;
    }
    let interop = ctx.interop()?;
    let client_images = collect_unique_dmabuf_images(client_textures);
    let external_qf = select_external_queue_family(ctx);
    let local_qf = interop.queue_family_index();
    let batch = build_composited_acquire_barriers(
        slot.map(ScanoutSlot::raw_image),
        &client_images,
        external_qf,
        local_qf,
    )?;

    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-composited-acquire-barriers"),
        });
    if record_barrier_batch(interop, &mut encoder, &batch) {
        Some(encoder.finish())
    } else {
        None
    }
}

/// Allocates and finishes a single post-scene `wgpu::CommandBuffer` containing merged release
/// barriers for all unique client DMA-BUF `client_textures` and an optional scanout `slot`, ready
/// to append to `[pre_barrier_cmd?, scene_cmd, post_barrier_cmd?]` (`3` encoders max instead of
/// `5`).
///
/// Returns `None` without allocating an encoder if `ctx.gpu_lost()`, `ctx.interop().is_none()`, or
/// neither `slot` nor `client_textures` contains a valid Vulkan image.
#[must_use]
pub fn encode_composited_release_barriers(
    ctx: &VulkanHostContext,
    slot: Option<&ScanoutSlot>,
    client_textures: &[&ImportedClientTexture],
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() {
        return None;
    }
    let interop = ctx.interop()?;
    let client_images = collect_unique_dmabuf_images(client_textures);
    let external_qf = select_external_queue_family(ctx);
    let local_qf = interop.queue_family_index();
    let batch = build_composited_release_barriers(
        slot.map(ScanoutSlot::raw_image),
        &client_images,
        external_qf,
        local_qf,
    )?;

    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-composited-release-barriers"),
        });
    if record_barrier_batch(interop, &mut encoder, &batch) {
        Some(encoder.finish())
    } else {
        None
    }
}

/// Allocates and finishes a standalone `wgpu::CommandBuffer` containing the scanout acquire
/// barrier for `slot`, ready to submit before rendering into `slot`.
#[must_use]
pub fn encode_scanout_acquire(
    ctx: &VulkanHostContext,
    slot: &ScanoutSlot,
) -> Option<wgpu::CommandBuffer> {
    encode_composited_acquire_barriers(ctx, Some(slot), &[])
}

/// Allocates and finishes a standalone `wgpu::CommandBuffer` containing the scanout release
/// barrier for `slot`, ready to submit after rendering and before DRM/KMS scanout commit.
#[must_use]
pub fn encode_scanout_release(
    ctx: &VulkanHostContext,
    slot: &ScanoutSlot,
) -> Option<wgpu::CommandBuffer> {
    encode_composited_release_barriers(ctx, Some(slot), &[])
}

/// Validates a requested `(modifier, plane_count, is_disjoint)` tuple against driver-reported
/// `VkDrmFormatModifierPropertiesEXT` entries for a scanout render target format.
///
/// Requires `VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT`, exact `drmFormatModifierPlaneCount` match,
/// and `VK_FORMAT_FEATURE_DISJOINT_BIT` when `is_disjoint` is `true`. Reports optional
/// `SAMPLED_IMAGE` and `TRANSFER_SRC` capabilities in [`ScanoutModifierCaps`].
///
/// # Errors
/// Returns [`GpuError::ScanoutTarget`] if the modifier is unsupported, lacks
/// `COLOR_ATTACHMENT`, mismatches `plane_count`, or lacks `DISJOINT` for disjoint planes.
pub fn validate_scanout_modifier_props(
    modifier: u64,
    plane_count: usize,
    is_disjoint: bool,
    props: &[vk::DrmFormatModifierPropertiesEXT],
) -> Result<ScanoutModifierCaps, GpuError> {
    let entry = props
        .iter()
        .find(|prop| prop.drm_format_modifier == modifier)
        .ok_or_else(|| {
            GpuError::ScanoutTarget(format!(
                "DRM format modifier {modifier:#x} is not supported by the active Vulkan driver"
            ))
        })?;

    let features = entry.drm_format_modifier_tiling_features;
    if !features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT) {
        return Err(GpuError::ScanoutTarget(format!(
            "DRM format modifier {modifier:#x} does not support VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT"
        )));
    }

    let expected_planes = usize::try_from(entry.drm_format_modifier_plane_count).unwrap_or(0);
    if plane_count != expected_planes {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout DMA-BUF plane count {plane_count} does not match driver drmFormatModifierPlaneCount {expected_planes} for modifier {modifier:#x}"
        )));
    }

    if is_disjoint && !features.contains(vk::FormatFeatureFlags::DISJOINT) {
        return Err(GpuError::ScanoutTarget(format!(
            "disjoint scanout DMA-BUF planes requested for modifier {modifier:#x}, but driver lacks VK_FORMAT_FEATURE_DISJOINT_BIT"
        )));
    }

    Ok(ScanoutModifierCaps {
        supports_sampled: features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE),
        supports_transfer_src: features.contains(vk::FormatFeatureFlags::TRANSFER_SRC),
    })
}

/// Validates a [`ScanoutDmabufDesc`] purely on the CPU before touching Vulkan.
fn validate_scanout_desc(
    desc: &ScanoutDmabufDesc<'_>,
    max_texture_dimension_2d: u32,
) -> Result<ClientFormatInfo, GpuError> {
    if desc.width == 0
        || desc.height == 0
        || desc.width > max_texture_dimension_2d
        || desc.height > max_texture_dimension_2d
    {
        return Err(GpuError::InvalidDimensions {
            width: desc.width,
            height: desc.height,
        });
    }

    let format_info = fourcc_to_client_format(desc.fourcc).ok_or_else(|| {
        GpuError::ScanoutTarget(format!(
            "unsupported scanout DRM FourCC {:#010x} ({:?})",
            desc.fourcc,
            desc.fourcc.to_le_bytes()
        ))
    })?;

    if format_info.swaps_red_blue() {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout DRM FourCC {:#010x} ({:?}) requires red/blue channel swizzle unsupported for direct wgpu color attachment rendering",
            desc.fourcc,
            desc.fourcc.to_le_bytes()
        )));
    }

    if desc.planes.is_empty() || desc.planes.len() > MAX_DMABUF_PLANES {
        return Err(GpuError::ScanoutTarget(format!(
            "invalid scanout DMA-BUF plane count {} (expected 1..={MAX_DMABUF_PLANES})",
            desc.planes.len()
        )));
    }

    for (idx, plane) in desc.planes.iter().enumerate() {
        if plane.stride == 0 {
            return Err(GpuError::ScanoutTarget(format!(
                "scanout DMA-BUF plane {idx} has zero stride"
            )));
        }
    }

    let min_row_bytes = desc
        .width
        .checked_mul(format_info.bytes_per_pixel)
        .ok_or_else(|| GpuError::ScanoutTarget("scanout row byte size overflow".to_owned()))?;
    if (desc.modifier == DRM_FORMAT_MOD_LINEAR || desc.modifier == DRM_FORMAT_MOD_INVALID)
        && desc.planes[0].stride < min_row_bytes
    {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout DMA-BUF plane 0 stride {} is smaller than width * bpp ({min_row_bytes})",
            desc.planes[0].stride
        )));
    }

    Ok(format_info)
}

/// Determines whether multi-plane DMA-BUF descriptors reference distinct underlying kernel
/// DMA-BUF objects (requiring `VK_IMAGE_CREATE_DISJOINT_BIT` and per-plane memory binds).
fn planes_are_disjoint(planes: &[DmabufPlaneDesc<'_>]) -> Result<bool, GpuError> {
    if planes.len() <= 1 {
        return Ok(false);
    }

    let first_stat = rustix::fs::fstat(planes[0].fd).map_err(|err| {
        GpuError::ScanoutTarget(format!("fstat failed on scanout DMA-BUF plane 0: {err}"))
    })?;
    let first_id = (first_stat.st_dev, first_stat.st_ino);

    for (idx, plane) in planes.iter().enumerate().skip(1) {
        if plane.fd.as_raw_fd() == planes[0].fd.as_raw_fd() {
            continue;
        }
        let stat = rustix::fs::fstat(plane.fd).map_err(|err| {
            GpuError::ScanoutTarget(format!(
                "fstat failed on scanout DMA-BUF plane {idx}: {err}"
            ))
        })?;
        if (stat.st_dev, stat.st_ino) != first_id {
            return Ok(true);
        }
    }

    Ok(false)
}

fn memory_plane_aspect(plane_idx: usize) -> Result<vk::ImageAspectFlags, GpuError> {
    match plane_idx {
        0 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
        1 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_1_EXT),
        2 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_2_EXT),
        3 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_3_EXT),
        other => Err(GpuError::ScanoutTarget(format!(
            "scanout DMA-BUF plane index {other} exceeds maximum supported plane count ({MAX_DMABUF_PLANES})"
        ))),
    }
}

#[expect(
    unsafe_code,
    reason = "querying VkDrmFormatModifierPropertiesListEXT requires unsafe vkGetPhysicalDeviceFormatProperties2"
)]
fn query_and_validate_scanout_modifier(
    interop: &VulkanInteropHandles,
    vk_format: vk::Format,
    modifier: u64,
    plane_count: usize,
    is_disjoint: bool,
) -> Result<ScanoutModifierCaps, GpuError> {
    let count = {
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut format_props = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: `VK_EXT_image_drm_format_modifier` is enabled (which guarantees Vulkan >= 1.1 on
        // this context) and `mod_list` outlives `format_props`.
        unsafe {
            interop.instance().get_physical_device_format_properties2(
                interop.physical_device(),
                vk_format,
                &mut format_props,
            );
        }
        usize::try_from(mod_list.drm_format_modifier_count).unwrap_or(0)
    };

    if count == 0 {
        return Err(GpuError::ScanoutTarget(format!(
            "driver reports zero supported DRM format modifiers for {vk_format:?}"
        )));
    }

    let mut raw_props = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
    let actual_count = {
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut raw_props);
        let mut format_props = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: `raw_props` has initialized length `count` and stays live and unmoved while
        // mutably borrowed by `mod_list` across the call; `mod_list` outlives `format_props`.
        unsafe {
            interop.instance().get_physical_device_format_properties2(
                interop.physical_device(),
                vk_format,
                &mut format_props,
            );
        }
        usize::try_from(mod_list.drm_format_modifier_count)
            .unwrap_or(0)
            .min(raw_props.len())
    };

    validate_scanout_modifier_props(
        modifier,
        plane_count,
        is_disjoint,
        &raw_props[..actual_count],
    )
}

#[expect(
    unsafe_code,
    reason = "importing a GBM scanout DMA-BUF into Vulkan external memory and wrapping it as a renderable wgpu::Texture requires unsafe ash and wgpu-hal calls"
)]
fn import_scanout_slot(
    ctx: &VulkanHostContext,
    slot_key: u64,
    desc: &ScanoutDmabufDesc<'_>,
    format_info: ClientFormatInfo,
) -> Result<ScanoutSlot, GpuError> {
    if !ctx.supports_dmabuf_export() {
        return Err(GpuError::ScanoutTarget(
            "active VulkanHostContext does not support Linux DMA-BUF external memory".to_owned(),
        ));
    }
    let interop = ctx.interop().ok_or_else(|| {
        GpuError::ScanoutTarget("Vulkan interop handles are unavailable".to_owned())
    })?;
    if !interop.has_extension(ash::khr::external_memory_fd::NAME)
        || !interop.has_extension(ash::ext::external_memory_dma_buf::NAME)
    {
        return Err(GpuError::ScanoutTarget(
            "required VK_KHR_external_memory_fd / VK_EXT_external_memory_dma_buf extensions are not enabled"
                .to_owned(),
        ));
    }

    let use_drm_modifier =
        ctx.capabilities().supports_drm_format_modifier && desc.modifier != DRM_FORMAT_MOD_INVALID;
    if !use_drm_modifier {
        if desc.planes.len() > 1 {
            return Err(GpuError::ScanoutTarget(format!(
                "multi-plane scanout DMA-BUF ({} planes) requires VK_EXT_image_drm_format_modifier and a valid modifier",
                desc.planes.len()
            )));
        }
        if desc.planes[0].offset != 0 {
            return Err(GpuError::ScanoutTarget(format!(
                "non-zero scanout DMA-BUF plane 0 offset ({}) requires VK_EXT_image_drm_format_modifier",
                desc.planes[0].offset
            )));
        }
    }

    let is_disjoint = if use_drm_modifier {
        planes_are_disjoint(desc.planes)?
    } else {
        false
    };

    let modifier_caps = if use_drm_modifier {
        query_and_validate_scanout_modifier(
            interop,
            format_info.vk_format,
            desc.modifier,
            desc.planes.len(),
            is_disjoint,
        )?
    } else {
        ScanoutModifierCaps {
            supports_sampled: true,
            supports_transfer_src: true,
        }
    };

    let (vk_image, supports_sampling, supports_copy_src) = create_scanout_vk_image(
        interop,
        desc,
        format_info,
        use_drm_modifier,
        is_disjoint,
        modifier_caps,
    )?;

    // Declare `memory_guard` BEFORE `image_guard` so on any error unwind `image_guard` destroys
    // `VkImage` before `memory_guard` frees any bound `VkDeviceMemory` (Vulkan spec order).
    let mut memory_guard = VkMemoryListGuard::new(interop.device());
    let mut image_guard = VkImageGuard::new(interop.device(), vk_image);

    let ext_mem_fd =
        ash::khr::external_memory_fd::Device::new(interop.instance(), interop.device());

    if is_disjoint {
        for (plane_idx, plane) in desc.planes.iter().enumerate() {
            let plane_aspect = memory_plane_aspect(plane_idx)?;
            let mut plane_req_info =
                vk::ImagePlaneMemoryRequirementsInfo::default().plane_aspect(plane_aspect);
            let req_info2 = vk::ImageMemoryRequirementsInfo2::default()
                .image(vk_image)
                .push_next(&mut plane_req_info);
            let mut mem_reqs2 = vk::MemoryRequirements2::default();
            // SAFETY: `vk_image` was created with `VK_IMAGE_CREATE_DISJOINT_BIT` and
            // `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT` on Vulkan >= 1.1; `plane_req_info`
            // outlives `req_info2`.
            unsafe {
                interop
                    .device()
                    .get_image_memory_requirements2(&req_info2, &mut mem_reqs2);
            }

            // Per Vulkan spec `VUID-VkMemoryDedicatedAllocateInfo-image-01797`, disjoint images
            // must NOT chain `VkMemoryDedicatedAllocateInfo::image`.
            let vk_memory = allocate_scanout_dmabuf_memory(
                interop,
                &ext_mem_fd,
                plane.fd,
                mem_reqs2.memory_requirements,
                None,
            )?;
            memory_guard.push(vk_memory);
        }

        let mut bind_plane_infos = [
            vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
            vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_1_EXT),
            vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_2_EXT),
            vk::BindImagePlaneMemoryInfo::default()
                .plane_aspect(vk::ImageAspectFlags::MEMORY_PLANE_3_EXT),
        ];
        let bind_infos: Vec<vk::BindImageMemoryInfo<'_>> = memory_guard
            .memories()
            .iter()
            .zip(bind_plane_infos.iter_mut())
            .map(|(&memory, plane_info)| {
                vk::BindImageMemoryInfo::default()
                    .image(vk_image)
                    .memory(memory)
                    .memory_offset(0)
                    .push_next(plane_info)
            })
            .collect();

        // SAFETY: `vk_image` is a valid disjoint image on `interop.device()`, each plane memory
        // matches its plane requirements, and `bind_plane_infos` outlives `bind_infos`.
        unsafe { interop.device().bind_image_memory2(&bind_infos) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::ScanoutTarget(format!("vkBindImageMemory2 (disjoint) failed: {err}"))
            }
        })?;
    } else {
        // SAFETY: `vk_image` is a valid `VkImage` created on `interop.device()`.
        let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };

        let vk_memory = allocate_scanout_dmabuf_memory(
            interop,
            &ext_mem_fd,
            desc.planes[0].fd,
            mem_reqs,
            Some(vk_image),
        )?;
        memory_guard.push(vk_memory);

        // SAFETY: `vk_image` and `vk_memory` are valid handles on `interop.device()`, allocated
        // for `mem_reqs` with a compatible memory type index and `memoryOffset == 0`.
        unsafe { interop.device().bind_image_memory(vk_image, vk_memory, 0) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::ScanoutTarget(format!("vkBindImageMemory failed: {err}"))
            }
        })?;
    }

    let extent = wgpu::Extent3d {
        width: desc.width,
        height: desc.height,
        depth_or_array_layers: 1,
    };

    let mut hal_usage = wgpu::TextureUses::COLOR_TARGET;
    let mut wgpu_usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
    if supports_copy_src {
        hal_usage |= wgpu::TextureUses::COPY_SRC;
        wgpu_usage |= wgpu::TextureUsages::COPY_SRC;
    }
    if supports_sampling {
        hal_usage |= wgpu::TextureUses::RESOURCE;
        wgpu_usage |= wgpu::TextureUsages::TEXTURE_BINDING;
    }

    let hal_desc = wgpu_hal::TextureDescriptor {
        label: Some("kylver-drm-scanout-slot"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format_info.wgpu_format,
        usage: hal_usage,
        memory_flags: wgpu_hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let wgpu_desc = wgpu::TextureDescriptor {
        label: Some("kylver-drm-scanout-slot"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format_info.wgpu_format,
        usage: wgpu_usage,
        view_formats: &[],
    };

    // SAFETY: `ctx.device()` is live and backed by Vulkan; we never destroy the guard's
    // underlying `wgpu_hal::vulkan::Device`.
    let hal_device_guard =
        unsafe { ctx.device().as_hal::<wgpu_hal::api::Vulkan>() }.ok_or_else(|| {
            GpuError::ScanoutTarget("wgpu device is not backed by wgpu-hal Vulkan".to_owned())
        })?;

    // Disarm RAII guards strictly after `as_hal` succeeds: subsequent ownership transfer to
    // `wgpu-hal` is infallible.
    let owned_image = image_guard.disarm();
    let owned_memories = memory_guard.disarm();

    let (drop_callback, texture_memory): (
        Option<wgpu_hal::DropCallback>,
        wgpu_hal::vulkan::TextureMemory,
    ) = if owned_memories.len() == 1 {
        (
            None,
            wgpu_hal::vulkan::TextureMemory::Dedicated(owned_memories[0]),
        )
    } else {
        let drop_device = interop.device().clone();
        let callback: wgpu_hal::DropCallback = Box::new(move || {
            // SAFETY: `wgpu-hal` invokes `DropCallback` only after all GPU commands referencing
            // `owned_image` have completed. Destroy the image before freeing bound plane memories.
            unsafe { drop_device.destroy_image(owned_image, None) };
            for memory in owned_memories {
                // SAFETY: `owned_image` was just destroyed and `memory` was bound exclusively to
                // it on `drop_device`.
                unsafe { drop_device.free_memory(memory, None) };
            }
        });
        (Some(callback), wgpu_hal::vulkan::TextureMemory::External)
    };

    // SAFETY:
    // - `owned_image` and its bound memory were created on this exact Vulkan device with format
    //   and usages compatible with `hal_desc`.
    // - Either `TextureMemory::Dedicated` (with `drop_callback = None`) or `TextureMemory::External`
    //   (with a `DropCallback` freeing image + all plane memories) hands complete lifecycle
    //   ownership to `wgpu-hal::vulkan::Device::destroy_texture`.
    let hal_texture = unsafe {
        hal_device_guard.texture_from_raw(owned_image, &hal_desc, drop_callback, texture_memory)
    };
    drop(hal_device_guard);

    // SAFETY: `hal_texture` was constructed on `ctx.device()` with `hal_desc` matching
    // `wgpu_desc`. Callers submit `encode_scanout_acquire` before rendering (transitioning to
    // `COLOR_ATTACHMENT_OPTIMAL`, matching `TextureUses::COLOR_TARGET`) and `encode_scanout_release`
    // afterward for DRM/KMS scanout handoff.
    let texture = unsafe {
        ctx.device()
            .create_texture_from_hal::<wgpu_hal::api::Vulkan>(
                hal_texture,
                &wgpu_desc,
                wgpu::TextureUses::COLOR_TARGET,
            )
    };
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    debug!(
        slot_key,
        width = desc.width,
        height = desc.height,
        fourcc = ?format_info.fourcc_bytes(),
        modifier = format_args!("{:#x}", desc.modifier),
        planes = desc.planes.len(),
        disjoint = is_disjoint,
        use_drm_modifier,
        supports_sampling,
        supports_copy_src,
        "imported GBM scanout DMA-BUF slot into renderable wgpu::Texture"
    );

    Ok(ScanoutSlot {
        view,
        texture,
        slot_key,
        width: desc.width,
        height: desc.height,
        format_info,
        modifier: desc.modifier,
        raw_image: owned_image,
        supports_sampling,
        supports_copy_src,
        generation: 0,
    })
}

/// Creates a renderable `VkImage` (`COLOR_ATTACHMENT` + optional `TRANSFER_SRC` + optional
/// `SAMPLED`) configured for external DMA-BUF memory import.
///
/// Returns `(vk_image, supports_sampling, supports_copy_src)`.
#[expect(
    unsafe_code,
    reason = "creating a renderable DMA-BUF VkImage and checking linear subresource layout require unsafe ash calls"
)]
fn create_scanout_vk_image(
    interop: &VulkanInteropHandles,
    desc: &ScanoutDmabufDesc<'_>,
    format_info: ClientFormatInfo,
    use_drm_modifier: bool,
    is_disjoint: bool,
    modifier_caps: ScanoutModifierCaps,
) -> Result<(vk::Image, bool, bool), GpuError> {
    let base_flags = if is_disjoint {
        vk::ImageCreateFlags::DISJOINT
    } else {
        vk::ImageCreateFlags::empty()
    };
    let extent = vk::Extent3D {
        width: desc.width,
        height: desc.height,
        depth: 1,
    };

    // Attempt full usages first (`COLOR_ATTACHMENT | TRANSFER_SRC | SAMPLED`), falling back
    // cleanly if the driver rejects `SAMPLED` or `TRANSFER_SRC` on a scanout modifier.
    let usage_attempts: Vec<(vk::ImageUsageFlags, bool, bool)> = {
        let mut list = Vec::with_capacity(3);
        if modifier_caps.supports_sampled && modifier_caps.supports_transfer_src {
            list.push((
                vk::ImageUsageFlags::COLOR_ATTACHMENT
                    | vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::SAMPLED,
                true,
                true,
            ));
        }
        if modifier_caps.supports_transfer_src {
            list.push((
                vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
                false,
                true,
            ));
        }
        if modifier_caps.supports_sampled && !modifier_caps.supports_transfer_src {
            list.push((
                vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::SAMPLED,
                true,
                false,
            ));
        }
        list.push((vk::ImageUsageFlags::COLOR_ATTACHMENT, false, false));
        list
    };

    if use_drm_modifier {
        let mut plane_layouts = [vk::SubresourceLayout::default(); MAX_DMABUF_PLANES];
        for (slot, plane) in plane_layouts.iter_mut().zip(desc.planes.iter()) {
            slot.offset = u64::from(plane.offset);
            slot.row_pitch = u64::from(plane.stride);
            slot.size = 0;
            slot.array_pitch = 0;
            slot.depth_pitch = 0;
        }
        let active_layouts = &plane_layouts[..desc.planes.len()];

        let mut last_err = None;
        for &(usage, sampled, copy_src) in &usage_attempts {
            let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut drm_mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
                .drm_format_modifier(desc.modifier)
                .plane_layouts(active_layouts);
            let create_info = vk::ImageCreateInfo::default()
                .flags(base_flags)
                .image_type(vk::ImageType::TYPE_2D)
                .format(format_info.vk_format)
                .extent(extent)
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut ext_mem_info)
                .push_next(&mut drm_mod_info);

            // SAFETY: `VK_EXT_image_drm_format_modifier` and `VK_EXT_external_memory_dma_buf` are
            // enabled on `interop.device()`, and all `pNext` structs live on the stack across the
            // call.
            match unsafe { interop.device().create_image(&create_info, None) } {
                Ok(image) => return Ok((image, sampled, copy_src)),
                Err(vk::Result::ERROR_DEVICE_LOST) => return Err(GpuError::DeviceLost),
                Err(err) => {
                    warn!(
                        ?usage,
                        modifier = format_args!("{:#x}", desc.modifier),
                        error = %err,
                        "vkCreateImage (scanout DRM_FORMAT_MODIFIER_EXT) failed for usage; trying narrower fallback"
                    );
                    last_err = Some(err);
                }
            }
        }

        return Err(GpuError::ScanoutTarget(format!(
            "vkCreateImage (scanout DRM_FORMAT_MODIFIER_EXT {:#x}) failed: {}",
            desc.modifier,
            last_err.unwrap_or(vk::Result::ERROR_UNKNOWN)
        )));
    }

    let tilings: &[vk::ImageTiling] = if desc.modifier == DRM_FORMAT_MOD_LINEAR {
        &[vk::ImageTiling::LINEAR]
    } else {
        &[vk::ImageTiling::OPTIMAL, vk::ImageTiling::LINEAR]
    };

    let mut last_err = None;
    for &tiling in tilings {
        for &(usage, sampled, copy_src) in &usage_attempts {
            let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let create_info = vk::ImageCreateInfo::default()
                .flags(base_flags)
                .image_type(vk::ImageType::TYPE_2D)
                .format(format_info.vk_format)
                .extent(extent)
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(tiling)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut ext_mem_info);

            // SAFETY: `VK_EXT_external_memory_dma_buf` is enabled on `interop.device()` and
            // `ext_mem_info` lives on the stack across the call.
            match unsafe { interop.device().create_image(&create_info, None) } {
                Ok(image) => {
                    if tiling == vk::ImageTiling::LINEAR {
                        let mut guard = VkImageGuard::new(interop.device(), image);
                        let subresource = vk::ImageSubresource {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            mip_level: 0,
                            array_layer: 0,
                        };
                        // SAFETY: `image` is a valid `VK_IMAGE_TILING_LINEAR` color image on
                        // `interop.device()`.
                        let layout = unsafe {
                            interop
                                .device()
                                .get_image_subresource_layout(image, subresource)
                        };
                        if layout.offset != 0
                            || layout.row_pitch != u64::from(desc.planes[0].stride)
                        {
                            return Err(GpuError::ScanoutTarget(format!(
                                "linear scanout fallback layout mismatch: driver expects offset={}, row_pitch={}, GBM supplied offset={}, stride={}",
                                layout.offset,
                                layout.row_pitch,
                                desc.planes[0].offset,
                                desc.planes[0].stride
                            )));
                        }
                        return Ok((guard.disarm(), sampled, copy_src));
                    }
                    return Ok((image, sampled, copy_src));
                }
                Err(vk::Result::ERROR_DEVICE_LOST) => return Err(GpuError::DeviceLost),
                Err(err) => last_err = Some(err),
            }
        }
    }

    Err(GpuError::ScanoutTarget(format!(
        "vkCreateImage (scanout fallback tiling) failed: {}",
        last_err.unwrap_or(vk::Result::ERROR_UNKNOWN)
    )))
}

#[expect(
    unsafe_code,
    reason = "querying DMA-BUF FD memory properties and importing an external FD into VkDeviceMemory require unsafe ash calls"
)]
fn allocate_scanout_dmabuf_memory(
    interop: &VulkanInteropHandles,
    ext_mem_fd: &ash::khr::external_memory_fd::Device,
    plane_fd: BorrowedFd<'_>,
    mem_reqs: vk::MemoryRequirements,
    dedicated_image: Option<vk::Image>,
) -> Result<vk::DeviceMemory, GpuError> {
    let mut fd_props = vk::MemoryFdPropertiesKHR::default();
    // SAFETY: `VK_KHR_external_memory_fd` and `VK_EXT_external_memory_dma_buf` are enabled on
    // `interop.device()` and `plane_fd` is a valid borrowed file descriptor for the duration of
    // this call.
    unsafe {
        ext_mem_fd.get_memory_fd_properties(
            vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
            plane_fd.as_raw_fd(),
            &mut fd_props,
        )
    }
    .map_err(|err| {
        if err == vk::Result::ERROR_DEVICE_LOST {
            GpuError::DeviceLost
        } else {
            GpuError::ScanoutTarget(format!("vkGetMemoryFdPropertiesKHR failed: {err}"))
        }
    })?;

    let compatible_bits = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
    let memory_type_index = interop
        .find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|| {
            interop.find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::empty())
        })
        .ok_or_else(|| {
            GpuError::ScanoutTarget(format!(
                "no compatible Vulkan memory type for scanout image bits {:#x} & dmabuf fd bits {:#x}",
                mem_reqs.memory_type_bits, fd_props.memory_type_bits
            ))
        })?;

    // Duplicate the caller's FD before passing it to `vkAllocateMemory`: Vulkan takes ownership of
    // the FD only on success; on failure `dup_fd` drops and closes cleanly without leaking.
    let dup_fd = rustix::io::fcntl_dupfd_cloexec(plane_fd, 0).map_err(|err| {
        GpuError::ScanoutTarget(format!("failed to dup scanout DMA-BUF fd: {err}"))
    })?;
    let raw_fd = dup_fd.as_raw_fd();

    let mut import_fd_info = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
        .fd(raw_fd);
    let mut dedicated_info =
        dedicated_image.map(|image| vk::MemoryDedicatedAllocateInfo::default().image(image));

    let mut alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(mem_reqs.size)
        .memory_type_index(memory_type_index)
        .push_next(&mut import_fd_info);
    if let Some(ref mut dedicated) = dedicated_info {
        alloc_info = alloc_info.push_next(dedicated);
    }

    // SAFETY: `alloc_info` references stack-pinned valid `ImportMemoryFdInfoKHR` (with valid owned
    // `raw_fd`) and optional `MemoryDedicatedAllocateInfo` on `interop.device()`.
    let vk_memory =
        unsafe { interop.device().allocate_memory(&alloc_info, None) }.map_err(|err| {
            if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::ScanoutTarget(format!("vkAllocateMemory (scanout import) failed: {err}"))
            }
        })?;

    // Vulkan now owns `raw_fd`; release Rust's `OwnedFd` without closing it.
    let _transferred_fd = dup_fd.into_raw_fd();

    Ok(vk_memory)
}

/// RAII cleanup guard destroying a `VkImage` unless disarmed upon ownership transfer to `wgpu-hal`.
struct VkImageGuard<'a> {
    device: &'a ash::Device,
    image: Option<vk::Image>,
}

impl<'a> VkImageGuard<'a> {
    const fn new(device: &'a ash::Device, image: vk::Image) -> Self {
        Self {
            device,
            image: Some(image),
        }
    }

    fn disarm(&mut self) -> vk::Image {
        self.image
            .take()
            .expect("VkImageGuard must only be disarmed once")
    }
}

impl Drop for VkImageGuard<'_> {
    #[expect(
        unsafe_code,
        reason = "destroying a VkImage on scanout import error unwind requires unsafe ash::Device::destroy_image"
    )]
    fn drop(&mut self) {
        if let Some(image) = self.image.take() {
            // SAFETY: `image` was created on `self.device`, was never transferred to `wgpu-hal`,
            // and is not referenced by any submitted command buffer.
            unsafe { self.device.destroy_image(image, None) };
        }
    }
}

/// RAII cleanup guard freeing one or more imported `VkDeviceMemory` allocations unless disarmed
/// upon ownership transfer to `wgpu-hal`.
struct VkMemoryListGuard<'a> {
    device: &'a ash::Device,
    memories: Vec<vk::DeviceMemory>,
}

impl<'a> VkMemoryListGuard<'a> {
    const fn new(device: &'a ash::Device) -> Self {
        Self {
            device,
            memories: Vec::new(),
        }
    }

    fn push(&mut self, memory: vk::DeviceMemory) {
        self.memories.push(memory);
    }

    fn memories(&self) -> &[vk::DeviceMemory] {
        &self.memories
    }

    fn disarm(&mut self) -> Vec<vk::DeviceMemory> {
        std::mem::take(&mut self.memories)
    }
}

impl Drop for VkMemoryListGuard<'_> {
    #[expect(
        unsafe_code,
        reason = "freeing VkDeviceMemory on scanout import error unwind requires unsafe ash::Device::free_memory"
    )]
    fn drop(&mut self) {
        for memory in self.memories.drain(..) {
            // SAFETY: `memory` was allocated on `self.device`, was never transferred to
            // `wgpu-hal`, and `VkImageGuard` (declared after this guard) has already destroyed any
            // bound image.
            unsafe { self.device.free_memory(memory, None) };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;

    use ash::vk;

    use super::{
        ScanoutCpuFallback, ScanoutDmabufDesc, ScanoutModifierCaps, ScanoutSlot, ScanoutSwapchain,
        build_composited_acquire_barriers, build_composited_release_barriers,
        build_scanout_acquire_barrier, build_scanout_release_barrier,
        copy_packed_pixels_to_strided, encode_composited_acquire_barriers,
        encode_composited_release_barriers, encode_scanout_acquire, encode_scanout_release,
        record_composited_acquire_barriers, record_composited_release_barriers,
        scanout_acquire_barrier, scanout_release_barrier, validate_scanout_desc,
        validate_scanout_modifier_props,
    };
    use crate::client_import::{DmabufPlaneDesc, tests::make_live_vulkan_test_dmabuf_tex};
    use crate::compositor::readback_texture_rgba;
    use crate::device::VulkanHostContext;
    use crate::dmabuf_bridge::{
        DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufPanelTarget,
    };
    use crate::error::GpuError;
    use crate::format_table::{
        DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, fourcc_to_client_format,
    };

    fn dummy_memfd(name: &str) -> std::os::fd::OwnedFd {
        rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC)
            .expect("create dummy memfd for scanout validation test")
    }

    #[test]
    fn validate_scanout_desc_rejects_invalid_dimensions_formats_and_planes() {
        let fd = dummy_memfd("kylver-scanout-val");
        let plane = DmabufPlaneDesc {
            fd: fd.as_fd(),
            offset: 0,
            stride: 256,
        };

        // Zero width / height rejected as InvalidDimensions.
        let zero_w = ScanoutDmabufDesc {
            width: 0,
            height: 64,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[plane],
        };
        assert!(matches!(
            validate_scanout_desc(&zero_w, 8192),
            Err(GpuError::InvalidDimensions {
                width: 0,
                height: 64
            })
        ));

        let zero_h = ScanoutDmabufDesc {
            width: 64,
            height: 0,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[plane],
        };
        assert!(matches!(
            validate_scanout_desc(&zero_h, 8192),
            Err(GpuError::InvalidDimensions {
                width: 64,
                height: 0
            })
        ));

        // Exceeding max texture dimension rejected.
        let too_large = ScanoutDmabufDesc {
            width: 9000,
            height: 64,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[DmabufPlaneDesc {
                fd: fd.as_fd(),
                offset: 0,
                stride: 9000 * 4,
            }],
        };
        assert!(matches!(
            validate_scanout_desc(&too_large, 8192),
            Err(GpuError::InvalidDimensions { .. })
        ));

        // Unsupported FourCC rejected as ScanoutTarget.
        let bad_fourcc = ScanoutDmabufDesc {
            width: 64,
            height: 64,
            fourcc: u32::from_le_bytes(*b"NV12"),
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[plane],
        };
        assert!(matches!(
            validate_scanout_desc(&bad_fourcc, 8192),
            Err(GpuError::ScanoutTarget(_))
        ));

        // Red/blue-swapped 10-bit ARGB2101010 rejected for direct color-attachment rendering.
        let swapped_10bit = ScanoutDmabufDesc {
            width: 64,
            height: 64,
            fourcc: DRM_FORMAT_ARGB2101010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[plane],
        };
        assert!(matches!(
            validate_scanout_desc(&swapped_10bit, 8192),
            Err(GpuError::ScanoutTarget(_))
        ));

        // Empty planes and > 4 planes rejected.
        let no_planes = ScanoutDmabufDesc {
            width: 64,
            height: 64,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[],
        };
        assert!(matches!(
            validate_scanout_desc(&no_planes, 8192),
            Err(GpuError::ScanoutTarget(_))
        ));

        let five_planes = [plane; 5];
        let too_many_planes = ScanoutDmabufDesc {
            width: 64,
            height: 64,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &five_planes,
        };
        assert!(matches!(
            validate_scanout_desc(&too_many_planes, 8192),
            Err(GpuError::ScanoutTarget(_))
        ));

        // Stride smaller than width * 4 rejected for linear/invalid modifiers.
        let short_stride = ScanoutDmabufDesc {
            width: 64,
            height: 64,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[DmabufPlaneDesc {
                fd: fd.as_fd(),
                offset: 0,
                stride: 128,
            }],
        };
        assert!(matches!(
            validate_scanout_desc(&short_stride, 8192),
            Err(GpuError::ScanoutTarget(_))
        ));

        // Valid XRGB8888 linear descriptor passes.
        let valid = ScanoutDmabufDesc {
            width: 64,
            height: 64,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[plane],
        };
        let info = validate_scanout_desc(&valid, 8192).expect("valid XRGB8888 scanout desc");
        assert_eq!(info.wgpu_format, wgpu::TextureFormat::Bgra8Unorm);
    }

    #[test]
    fn validate_scanout_modifier_props_checks_color_attachment_planes_and_disjoint() {
        let props = [
            vk::DrmFormatModifierPropertiesEXT {
                drm_format_modifier: DRM_FORMAT_MOD_LINEAR,
                drm_format_modifier_plane_count: 1,
                drm_format_modifier_tiling_features: vk::FormatFeatureFlags::COLOR_ATTACHMENT
                    | vk::FormatFeatureFlags::SAMPLED_IMAGE
                    | vk::FormatFeatureFlags::TRANSFER_SRC,
            },
            vk::DrmFormatModifierPropertiesEXT {
                drm_format_modifier: 0x0100_0000_0000_0001,
                drm_format_modifier_plane_count: 2,
                drm_format_modifier_tiling_features: vk::FormatFeatureFlags::COLOR_ATTACHMENT
                    | vk::FormatFeatureFlags::TRANSFER_SRC,
            },
            vk::DrmFormatModifierPropertiesEXT {
                drm_format_modifier: 0x0100_0000_0000_0002,
                drm_format_modifier_plane_count: 1,
                drm_format_modifier_tiling_features: vk::FormatFeatureFlags::SAMPLED_IMAGE,
            },
            vk::DrmFormatModifierPropertiesEXT {
                drm_format_modifier: 0x0100_0000_0000_0003,
                drm_format_modifier_plane_count: 2,
                drm_format_modifier_tiling_features: vk::FormatFeatureFlags::COLOR_ATTACHMENT
                    | vk::FormatFeatureFlags::DISJOINT,
            },
        ];

        // Full-featured linear modifier passes with sampled + transfer_src.
        assert_eq!(
            validate_scanout_modifier_props(DRM_FORMAT_MOD_LINEAR, 1, false, &props)
                .expect("linear modifier valid"),
            ScanoutModifierCaps {
                supports_sampled: true,
                supports_transfer_src: true,
            }
        );

        // Two-plane modifier without SAMPLED_IMAGE passes with supports_sampled = false.
        assert_eq!(
            validate_scanout_modifier_props(0x0100_0000_0000_0001, 2, false, &props)
                .expect("two-plane modifier valid"),
            ScanoutModifierCaps {
                supports_sampled: false,
                supports_transfer_src: true,
            }
        );

        // Plane count mismatch fails.
        assert!(matches!(
            validate_scanout_modifier_props(0x0100_0000_0000_0001, 1, false, &props),
            Err(GpuError::ScanoutTarget(_))
        ));

        // Disjoint planes without DISJOINT feature fails.
        assert!(matches!(
            validate_scanout_modifier_props(0x0100_0000_0000_0001, 2, true, &props),
            Err(GpuError::ScanoutTarget(_))
        ));

        // Disjoint planes with DISJOINT feature passes.
        assert_eq!(
            validate_scanout_modifier_props(0x0100_0000_0000_0003, 2, true, &props)
                .expect("disjoint modifier valid"),
            ScanoutModifierCaps {
                supports_sampled: false,
                supports_transfer_src: false,
            }
        );

        // Modifier lacking COLOR_ATTACHMENT fails.
        assert!(matches!(
            validate_scanout_modifier_props(0x0100_0000_0000_0002, 1, false, &props),
            Err(GpuError::ScanoutTarget(_))
        ));

        // Unknown modifier fails.
        assert!(matches!(
            validate_scanout_modifier_props(0xDEAD_BEEF, 1, false, &props),
            Err(GpuError::ScanoutTarget(_))
        ));
    }

    #[test]
    fn scanout_swapchain_rejects_headless_fallback_and_tracks_len_clear() {
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        let mut swapchain = ScanoutSwapchain::new();
        assert_eq!(swapchain.len(), 0);
        assert!(swapchain.is_empty());
        assert!(swapchain.get_slot(1).is_none());

        let fd = dummy_memfd("kylver-scanout-headless");
        let desc = ScanoutDmabufDesc {
            width: 64,
            height: 64,
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_INVALID,
            planes: &[DmabufPlaneDesc {
                fd: fd.as_fd(),
                offset: 16,
                stride: 256,
            }],
        };
        assert!(matches!(
            swapchain.import_slot(&ctx, 1, &desc),
            Err(GpuError::ScanoutTarget(_))
        ));
        assert_eq!(swapchain.len(), 0);

        // DeviceLost takes precedence before import.
        ctx.mark_lost();
        assert!(matches!(
            swapchain.import_slot(&ctx, 1, &desc),
            Err(GpuError::DeviceLost)
        ));

        swapchain.clear();
        assert!(swapchain.is_empty());
    }

    #[test]
    fn scanout_barriers_honor_queue_family_and_layout_transitions() {
        let img = vk::Image::null();
        let acq = scanout_acquire_barrier(img, 2);
        assert_eq!(acq.old_layout, vk::ImageLayout::UNDEFINED);
        assert_eq!(acq.new_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        assert_eq!(acq.src_queue_family_index, vk::QUEUE_FAMILY_FOREIGN_EXT);
        assert_eq!(acq.dst_queue_family_index, 2);

        let rel = scanout_release_barrier(img, 2);
        assert_eq!(rel.old_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        assert_eq!(rel.new_layout, vk::ImageLayout::GENERAL);
        assert_eq!(rel.src_queue_family_index, 2);
        assert_eq!(rel.dst_queue_family_index, vk::QUEUE_FAMILY_FOREIGN_EXT);

        // IGNORED must set both src and dst queue family indices to IGNORED (VUID 04070).
        let acq_ign = build_scanout_acquire_barrier(img, vk::QUEUE_FAMILY_IGNORED, 2);
        assert_eq!(acq_ign.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
        assert_eq!(acq_ign.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);

        let rel_ign = build_scanout_release_barrier(img, vk::QUEUE_FAMILY_IGNORED, 2);
        assert_eq!(rel_ign.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
        assert_eq!(rel_ign.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
    }

    #[test]
    fn scanout_cpu_fallback_renders_reads_back_and_copies_to_strided_buffer() {
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        let mut fallback = ScanoutCpuFallback::new();
        assert!(fallback.target_texture().is_none());

        let width = 16_u32;
        let height = 8_u32;
        {
            let (_tex, view) = fallback
                .ensure_target(&ctx, width, height, wgpu::TextureFormat::Bgra8Unorm)
                .expect("allocate CPU fallback target");
            let mut encoder =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kylver-test-cpu-fallback-clear"),
                    });
            {
                let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("kylver-test-clear"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.25,
                                g: 0.50,
                                b: 0.75,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
            let _sub = ctx.queue().submit([encoder.finish()]);
        }

        let rgba = fallback.readback_rgba(&ctx).expect("readback RGBA");
        assert_eq!(rgba.len(), (width * height * 4) as usize);
        assert!((i16::from(rgba[0]) - 64).abs() <= 2);
        assert!((i16::from(rgba[1]) - 128).abs() <= 2);
        assert!((i16::from(rgba[2]) - 191).abs() <= 2);
        assert_eq!(rgba[3], 255);

        let xrgb = fallback
            .readback_for_fourcc(&ctx, DRM_FORMAT_XRGB8888)
            .expect("readback XRGB8888");
        assert_eq!(xrgb[0], rgba[2]); // B
        assert_eq!(xrgb[1], rgba[1]); // G
        assert_eq!(xrgb[2], rgba[0]); // R
        assert_eq!(xrgb[3], 255);

        let xbgr = fallback
            .readback_for_fourcc(&ctx, DRM_FORMAT_XBGR8888)
            .expect("readback XBGR8888");
        assert_eq!(xbgr, rgba);

        // Copy packed pixels into a padded strided buffer (stride = 128 bytes vs row_bytes = 64).
        let stride = 128_u32;
        let mut dst = vec![0xEE_u8; (stride * height) as usize];
        copy_packed_pixels_to_strided(&xrgb, width, height, &mut dst, stride)
            .expect("strided copy");
        assert_eq!(&dst[0..4], &xrgb[0..4]);
        assert_eq!(dst[64], 0xEE); // padding untouched
        assert_eq!(&dst[128..132], &xrgb[64..68]);

        // Reject under-sized stride.
        assert!(matches!(
            copy_packed_pixels_to_strided(&xrgb, width, height, &mut dst, 32),
            Err(GpuError::ScanoutTarget(_))
        ));

        fallback.clear();
        assert!(fallback.target_texture().is_none());
    }

    #[test]
    fn scanout_swapchain_hardware_dmabuf_loopback_renders_and_verifies_pixels() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        if !ctx.supports_dmabuf_export() {
            // Software rasterizer (llvmpipe) lacks hardware DMA-BUF external memory; skip loopback.
            return;
        }

        // Non-zero offset fallback check when modifier is INVALID.
        let fd = dummy_memfd("kylver-scanout-nonzero-off");
        let mut swapchain = ScanoutSwapchain::new();
        let bad_offset_desc = ScanoutDmabufDesc {
            width: 32,
            height: 32,
            fourcc: DRM_FORMAT_ABGR8888,
            modifier: DRM_FORMAT_MOD_INVALID,
            planes: &[DmabufPlaneDesc {
                fd: fd.as_fd(),
                offset: 64,
                stride: 128,
            }],
        };
        assert!(matches!(
            swapchain.import_slot(&ctx, 999, &bad_offset_desc),
            Err(GpuError::ScanoutTarget(_))
        ));

        // Allocate an exportable DMA-BUF target and re-import it as a renderable ScanoutSlot.
        let width = 64_u32;
        let height = 32_u32;
        let exported =
            DmabufPanelTarget::new(&ctx, width, height).expect("allocate DmabufPanelTarget");
        let dmabuf = exported.dmabuf();
        let desc = ScanoutDmabufDesc {
            width: dmabuf.width,
            height: dmabuf.height,
            fourcc: dmabuf.fourcc,
            modifier: dmabuf.modifier,
            planes: &[DmabufPlaneDesc {
                fd: dmabuf.as_fd(),
                offset: dmabuf.offset,
                stride: dmabuf.stride,
            }],
        };

        let slot = swapchain
            .import_slot(&ctx, 7, &desc)
            .expect("import exported DMA-BUF as ScanoutSlot");
        assert_eq!(slot.slot_key(), 7);
        assert_eq!(slot.size(), (width, height));
        assert_eq!(swapchain.len(), 1);

        // Cache hit must return existing slot without growing swapchain.
        let _cached = swapchain
            .import_slot(&ctx, 7, &desc)
            .expect("cached ScanoutSlot hit");
        assert_eq!(swapchain.len(), 1);

        let slot = swapchain.get_slot(7).expect("slot 7 cached");
        let acq_cmd = encode_scanout_acquire(&ctx, slot);
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-scanout-loopback"),
            });
        {
            let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kylver-test-scanout-clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: slot.view(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.8,
                            g: 0.2,
                            b: 0.4,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
        let mut render_cmds = Vec::with_capacity(2);
        if let Some(cmd) = acq_cmd {
            render_cmds.push(cmd);
        }
        render_cmds.push(encoder.finish());
        let _sub = ctx.queue().submit(render_cmds);

        if slot.supports_copy_src() {
            let pixels = readback_texture_rgba(&ctx, slot.texture(), width, height)
                .expect("readback rendered ScanoutSlot");
            assert_eq!(pixels.len(), (width * height * 4) as usize);
            assert!((i16::from(pixels[0]) - 204).abs() <= 2);
            assert!((i16::from(pixels[1]) - 51).abs() <= 2);
            assert!((i16::from(pixels[2]) - 102).abs() <= 2);
            assert_eq!(pixels[3], 255);

            // Restore wgpu's tracked image layout from TRANSFER_SRC_OPTIMAL back to
            // COLOR_ATTACHMENT_OPTIMAL before encoding the foreign-queue release barrier.
            let mut restore_encoder =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kylver-test-scanout-restore-color-layout"),
                    });
            {
                let _restore_pass =
                    restore_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("kylver-test-scanout-restore-pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: slot.view(),
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
            }
            let _restore_sub = ctx.queue().submit([restore_encoder.finish()]);
        }

        if let Some(rel_cmd) = encode_scanout_release(&ctx, slot) {
            let rel_sub = ctx.queue().submit([rel_cmd]);
            ctx.device()
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(rel_sub),
                    timeout: None,
                })
                .expect("wait for scanout release barrier");
        }

        swapchain.clear();
        assert_eq!(swapchain.len(), 0);
        assert!(swapchain.is_empty());
    }

    #[test]
    fn composited_barrier_batches_merge_scanout_and_client_dmabufs_and_deduplicate() {
        use ash::vk::Handle;

        let scanout_img = vk::Image::from_raw(0x1001);
        let client_a = vk::Image::from_raw(0x2001);
        let client_b = vk::Image::from_raw(0x2002);
        let qf = 1_u32;

        // 1. Neither scanout nor client images -> None (skips allocating any CommandEncoder).
        assert!(
            build_composited_acquire_barriers(None, &[], vk::QUEUE_FAMILY_FOREIGN_EXT, qf)
                .is_none()
        );
        assert!(
            build_composited_release_barriers(None, &[], vk::QUEUE_FAMILY_FOREIGN_EXT, qf)
                .is_none()
        );
        assert!(
            build_composited_acquire_barriers(
                Some(vk::Image::null()),
                &[vk::Image::null()],
                vk::QUEUE_FAMILY_FOREIGN_EXT,
                qf,
            )
            .is_none()
        );

        // 2. Scanout-only batch uses COLOR_ATTACHMENT_OUTPUT only.
        let scanout_only_acq = build_composited_acquire_barriers(
            Some(scanout_img),
            &[],
            vk::QUEUE_FAMILY_FOREIGN_EXT,
            qf,
        )
        .expect("scanout-only acquire batch");
        assert_eq!(
            scanout_only_acq.src_stage_mask,
            vk::PipelineStageFlags::TOP_OF_PIPE
        );
        assert_eq!(
            scanout_only_acq.dst_stage_mask,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
        );
        assert_eq!(scanout_only_acq.barriers.len(), 1);
        assert_eq!(scanout_only_acq.barriers[0].image, scanout_img);

        let scanout_only_rel = build_composited_release_barriers(
            Some(scanout_img),
            &[],
            vk::QUEUE_FAMILY_FOREIGN_EXT,
            qf,
        )
        .expect("scanout-only release batch");
        assert_eq!(
            scanout_only_rel.src_stage_mask,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
        );
        assert_eq!(
            scanout_only_rel.dst_stage_mask,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE
        );
        assert_eq!(scanout_only_rel.barriers.len(), 1);
        assert_eq!(scanout_only_rel.barriers[0].image, scanout_img);

        // 3. Merged scanout + client DMA-BUF batch combines both into ONE vkCmdPipelineBarrier,
        //    deduplicating repeated client images and any collision with the scanout image.
        let merged_acq = build_composited_acquire_barriers(
            Some(scanout_img),
            &[client_a, scanout_img, client_a, client_b, vk::Image::null()],
            vk::QUEUE_FAMILY_FOREIGN_EXT,
            qf,
        )
        .expect("merged acquire batch");
        assert_eq!(
            merged_acq.src_stage_mask,
            vk::PipelineStageFlags::TOP_OF_PIPE
        );
        assert_eq!(
            merged_acq.dst_stage_mask,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                | vk::PipelineStageFlags::FRAGMENT_SHADER
                | vk::PipelineStageFlags::COMPUTE_SHADER
        );
        assert_eq!(merged_acq.barriers.len(), 3);
        assert_eq!(merged_acq.barriers[0].image, scanout_img);
        assert_eq!(
            merged_acq.barriers[0].new_layout,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
        );
        assert_eq!(merged_acq.barriers[1].image, client_a);
        assert_eq!(
            merged_acq.barriers[1].new_layout,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        );
        assert_eq!(merged_acq.barriers[2].image, client_b);

        let merged_rel = build_composited_release_barriers(
            Some(scanout_img),
            &[client_a, scanout_img, client_a, client_b],
            vk::QUEUE_FAMILY_IGNORED,
            qf,
        )
        .expect("merged release batch");
        assert_eq!(
            merged_rel.src_stage_mask,
            vk::PipelineStageFlags::FRAGMENT_SHADER
                | vk::PipelineStageFlags::COMPUTE_SHADER
                | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
        );
        assert_eq!(
            merged_rel.dst_stage_mask,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE
        );
        assert_eq!(merged_rel.barriers.len(), 3);
        assert_eq!(merged_rel.barriers[0].image, client_a);
        assert_eq!(merged_rel.barriers[1].image, client_b);
        assert_eq!(merged_rel.barriers[2].image, scanout_img);
        for barrier in &merged_rel.barriers {
            assert_eq!(barrier.new_layout, vk::ImageLayout::GENERAL);
            assert_eq!(barrier.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
            assert_eq!(barrier.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
        }
    }

    #[expect(
        unsafe_code,
        reason = "extracting a real non-owning vk::Image handle from a wgpu::Texture for live merged scanout+DMA-BUF barrier testing requires unsafe as_hal and raw_handle"
    )]
    fn make_live_vulkan_test_scanout_slot(ctx: &VulkanHostContext) -> ScanoutSlot {
        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-merged-scanout-slot"),
            size: wgpu::Extent3d {
                width: 8,
                height: 8,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        // SAFETY: `texture` belongs to `ctx.device()` and lives inside the returned `ScanoutSlot`;
        // we never destroy the underlying HAL texture.
        let hal_tex_guard = unsafe { texture.as_hal::<wgpu_hal::api::Vulkan>() };
        let raw_image = hal_tex_guard
            .as_ref()
            .map(|hal_tex| {
                // SAFETY: `hal_tex` belongs to the live `texture`; we never destroy `vk::Image`.
                unsafe { hal_tex.raw_handle() }
            })
            .unwrap_or(vk::Image::null());
        drop(hal_tex_guard);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        ScanoutSlot {
            view,
            texture,
            slot_key: 42,
            width: 8,
            height: 8,
            format_info: fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("ABGR8888 format"),
            modifier: DRM_FORMAT_MOD_LINEAR,
            raw_image,
            supports_sampling: false,
            supports_copy_src: true,
            generation: 1,
        }
    }

    #[test]
    fn encode_composited_barriers_live_vulkan_records_merged_pre_and_post_encoders() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        if ctx.interop().is_none() {
            return;
        }

        // Zero scanout slot + zero DMA-BUF textures must return None without allocating encoders.
        assert!(encode_composited_acquire_barriers(&ctx, None, &[]).is_none());
        assert!(encode_composited_release_barriers(&ctx, None, &[]).is_none());

        let slot = make_live_vulkan_test_scanout_slot(&ctx);
        let client_a = make_live_vulkan_test_dmabuf_tex(&ctx, 1);
        let client_b = make_live_vulkan_test_dmabuf_tex(&ctx, 2);

        if !ctx.supports_dmabuf_export() {
            // Software Vulkan (`llvmpipe`) executes QUEUE_FAMILY_IGNORED barriers live on regular
            // Vulkan images: verify 3 merged command buffers ([pre, scene, post]) execute cleanly.
            let pre_cmd = encode_composited_acquire_barriers(
                &ctx,
                Some(&slot),
                &[&client_a, &client_a, &client_b],
            );
            assert!(
                pre_cmd.is_some(),
                "merged pre-scene acquire encoder must be produced"
            );

            let mut scene_enc =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kylver-test-merged-scene"),
                    });
            {
                let _pass = scene_enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("kylver-test-merged-clear"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: slot.view(),
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::GREEN),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
            }
            let scene_cmd = scene_enc.finish();

            let post_cmd = encode_composited_release_barriers(
                &ctx,
                Some(&slot),
                &[&client_a, &client_a, &client_b],
            );
            assert!(
                post_cmd.is_some(),
                "merged post-scene release encoder must be produced"
            );

            let cmds = [pre_cmd, Some(scene_cmd), post_cmd];
            assert_eq!(cmds.iter().filter(|c| c.is_some()).count(), 3);
            let sub = ctx.queue().submit(cmds.into_iter().flatten());
            ctx.device()
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(sub),
                    timeout: None,
                })
                .expect("merged 3-command-buffer submission must complete cleanly");
        }

        // GPU_LOST must short-circuit merged barrier recording/encoding without panicking.
        ctx.mark_lost();
        assert!(encode_composited_acquire_barriers(&ctx, Some(&slot), &[&client_a]).is_none());
        assert!(encode_composited_release_barriers(&ctx, Some(&slot), &[&client_a]).is_none());
        let mut lost_enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-lost-merged"),
            });
        assert!(!record_composited_acquire_barriers(
            &ctx,
            &mut lost_enc,
            Some(&slot),
            &[&client_a]
        ));
        assert!(!record_composited_release_barriers(
            &ctx,
            &mut lost_enc,
            Some(&slot),
            &[&client_a]
        ));
    }
}
