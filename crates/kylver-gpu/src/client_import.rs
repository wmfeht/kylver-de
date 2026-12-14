//! Client buffer texture import caches (`DmabufImportCache`, `ShmTextureCache`,
//! `SinglePixelTextureCache`) and Vulkan foreign-queue ownership transfer helpers.
//!
//! All public descriptors (`ClientBufferId`, `DmabufPlaneDesc`, `ClientDmabufDesc`) are 100%
//! independent of Smithay and Wayland protocol crates so `kylver-gpu` stays cleanly layered.
//!
//! `unsafe` is tightly quarantined to the Vulkan external-memory DMA-BUF import, RAII Vulkan
//! resource guards, and `VK_QUEUE_FAMILY_FOREIGN_EXT` pipeline barrier recording functions; all
//! validation, `wl_shm` uploads, single-pixel caching, and barrier descriptor construction are
//! 100% safe Rust.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};

use ash::vk;
use tracing::debug;

use crate::device::{VulkanHostContext, VulkanInteropHandles};
use crate::dmabuf_bridge::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR};
use crate::error::GpuError;
use crate::format_table::{
    ClientFormatInfo, DRM_FORMAT_ABGR8888, ShmPixelFormat, fourcc_to_client_format,
};

/// Maximum number of DMA-BUF planes accepted per buffer (matches Linux DRM/Wayland `dmabuf` ABI).
pub const MAX_DMABUF_PLANES: usize = 4;

/// Default bounded capacity for [`SinglePixelTextureCache`].
pub const DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY: usize = 256;

/// Backend-agnostic identifier for a client-supplied Wayland buffer (e.g. compositor-assigned
/// unique ID per `wl_buffer` or surface SHM backing).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientBufferId(pub u64);

impl fmt::Display for ClientBufferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "buffer#{}", self.0)
    }
}

/// Plane descriptor for a Linux DMA-BUF buffer imported via [`DmabufImportCache`].
#[derive(Debug, Clone, Copy)]
pub struct DmabufPlaneDesc<'a> {
    /// Borrowed Linux DMA-BUF file descriptor for this plane.
    ///
    /// [`DmabufImportCache`] duplicates this descriptor (`F_DUPFD_CLOEXEC`) before transferring
    /// ownership to Vulkan so the caller's FD remains untouched regardless of import success or
    /// failure.
    pub fd: BorrowedFd<'a>,
    /// Byte offset of this plane within the underlying DMA-BUF allocation.
    pub offset: u32,
    /// Row stride (pitch) in bytes for this plane.
    pub stride: u32,
}

/// Backend-agnostic descriptor for importing a client Linux DMA-BUF into `kylver-gpu`.
#[derive(Debug, Clone, Copy)]
pub struct ClientDmabufDesc<'a> {
    /// Buffer width in pixels (must be non-zero).
    pub width: u32,
    /// Buffer height in pixels (must be non-zero).
    pub height: u32,
    /// Linux DRM FourCC pixel format code (must exist in [`crate::format_table`]).
    pub fourcc: u32,
    /// Linux DRM format modifier (use [`DRM_FORMAT_MOD_INVALID`] when implicit/unspecified).
    pub modifier: u64,
    /// Plane descriptors (`1..=4` planes).
    pub planes: &'a [DmabufPlaneDesc<'a>],
}

/// GPU-resident client texture imported from a Linux DMA-BUF, uploaded from `wl_shm`, or created
/// as a 1×1 single-pixel texture.
pub struct ImportedClientTexture {
    // Field order is load-bearing: `view` MUST drop before `texture` so the `wgpu::TextureView`
    // is always released before its parent `wgpu::Texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: ClientFormatInfo,
    is_dmabuf: bool,
    raw_image: Option<vk::Image>,
    generation: u64,
    upload_revision: u64,
}

impl fmt::Debug for ImportedClientTexture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportedClientTexture")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .field("is_dmabuf", &self.is_dmabuf)
            .field("has_raw_image", &self.raw_image.is_some())
            .field("generation", &self.generation)
            .field("upload_revision", &self.upload_revision)
            .finish_non_exhaustive()
    }
}

impl ImportedClientTexture {
    /// Returns the underlying `wgpu::Texture`.
    #[must_use]
    pub const fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    /// Returns the default `wgpu::TextureView` suitable for compositor bind groups.
    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Returns the texture width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the texture height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns the pixel format metadata (including `is_opaque` and `swaps_red_blue()`).
    #[must_use]
    pub const fn format(&self) -> ClientFormatInfo {
        self.format
    }

    /// Returns `true` if this texture was zero-copy imported from a Linux DMA-BUF.
    #[must_use]
    pub const fn is_dmabuf(&self) -> bool {
        self.is_dmabuf
    }

    /// Returns the non-owning raw `vk::Image` handle for DMA-BUF imports (used for foreign-queue
    /// ownership transfer barriers), or `None` for `wl_shm` / single-pixel textures.
    #[must_use]
    pub const fn raw_image(&self) -> Option<vk::Image> {
        self.raw_image
    }

    /// Returns a monotonic texture allocation generation number.
    ///
    /// Remains constant across in-place `wl_shm` uploads and cache hits, and advances whenever a
    /// new underlying `wgpu::Texture` is allocated so downstream bind-group caches know when to
    /// rebuild.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns a monotonic content upload revision number.
    ///
    /// Advances on every `wl_shm` full or partial damage upload (including in-place uploads that
    /// keep [`Self::generation`] constant) so downstream dirty-region caches can detect pixel
    /// mutations reliably.
    #[must_use]
    pub const fn upload_revision(&self) -> u64 {
        self.upload_revision
    }
}

/// Cache of zero-copy imported Vulkan external-memory DMA-BUF client textures keyed by
/// [`ClientBufferId`].
#[derive(Debug)]
pub struct DmabufImportCache {
    entries: HashMap<ClientBufferId, ImportedClientTexture>,
    next_generation: u64,
}

impl Default for DmabufImportCache {
    fn default() -> Self {
        Self::new()
    }
}

impl DmabufImportCache {
    /// Creates an empty [`DmabufImportCache`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_generation: 1,
        }
    }

    /// Returns the cached [`ImportedClientTexture`] for `id`, or imports `desc` into `ctx` and
    /// caches it under `id`.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `desc.width == 0 || desc.height == 0`.
    /// - Returns [`GpuError::DmabufImport`] if the FourCC, plane count, or plane stride is
    ///   invalid, if the active context/driver does not support DMA-BUF import, or if any Vulkan
    ///   import call fails.
    pub fn get_or_import(
        &mut self,
        ctx: &VulkanHostContext,
        id: ClientBufferId,
        desc: &ClientDmabufDesc<'_>,
    ) -> Result<&ImportedClientTexture, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        match self.entries.entry(id) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(slot) => {
                let max_dim = ctx.device().limits().max_texture_dimension_2d;
                let format_info = validate_dmabuf_desc(desc, max_dim)?;
                let imported = import_dmabuf_texture(ctx, desc, format_info, self.next_generation)?;
                self.next_generation = self.next_generation.wrapping_add(1).max(1);
                Ok(slot.insert(imported))
            }
        }
    }

    /// Returns a previously imported texture by [`ClientBufferId`], if cached.
    #[must_use]
    pub fn get(&self, id: ClientBufferId) -> Option<&ImportedClientTexture> {
        self.entries.get(&id)
    }

    /// Returns `true` if `id` is currently cached.
    #[must_use]
    pub fn contains(&self, id: ClientBufferId) -> bool {
        self.entries.contains_key(&id)
    }

    /// Evicts `id` from the cache (for example when a client destroys its `wl_buffer`), returning
    /// `true` if an entry was removed.
    pub fn evict(&mut self, id: ClientBufferId) -> bool {
        self.entries.remove(&id).is_some()
    }

    /// Retains only cached textures for which `predicate` returns `true`.
    pub fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(ClientBufferId, &ImportedClientTexture) -> bool,
    {
        self.entries.retain(|&id, tex| predicate(id, tex));
    }

    /// Evicts all cached textures (for example during `GPU_LOST` recovery).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns the number of cached DMA-BUF textures.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the cache contains no textures.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Safe `wgpu::Queue::write_texture` cache for Wayland `wl_shm` CPU-backed client buffers,
/// supporting arbitrary row strides and damage-rectangle partial uploads.
#[derive(Debug)]
pub struct ShmTextureCache {
    entries: HashMap<ClientBufferId, ImportedClientTexture>,
    next_generation: u64,
}

impl Default for ShmTextureCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ShmTextureCache {
    /// Creates an empty [`ShmTextureCache`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_generation: 1,
        }
    }

    /// Uploads a full `wl_shm` pixel buffer into the cached texture for `id`, recreating the
    /// underlying `wgpu::Texture` only when `id` is new or its `(width, height, format)` changed.
    ///
    /// Arbitrary row strides (`stride >= width * 4`) are supported directly without extra CPU
    /// repacking.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `width == 0 || height == 0`.
    /// - Returns [`GpuError::DmabufImport`] if `stride < width * 4` or `pixels` is shorter than
    ///   the required byte footprint for `(width, height, stride)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "upload_full mirrors the explicit wl_shm buffer geometry (ctx, id, width, height, stride, format, pixels)"
    )]
    pub fn upload_full(
        &mut self,
        ctx: &VulkanHostContext,
        id: ClientBufferId,
        width: u32,
        height: u32,
        stride: u32,
        format: ShmPixelFormat,
        pixels: &[u8],
    ) -> Result<&ImportedClientTexture, GpuError> {
        let format_info = validate_shm_upload(ctx, width, height, stride, format, pixels)?;
        let (entry, _recreated) = self.ensure_shm_texture(ctx, id, width, height, format_info);

        write_shm_subrect(
            ctx.queue(),
            entry.texture(),
            stride,
            format_info.bytes_per_pixel,
            pixels,
            0,
            0,
            width,
            height,
        );
        entry.upload_revision = entry.upload_revision.wrapping_add(1).max(1);

        Ok(entry)
    }

    /// Uploads one or more damage rectangles `(x, y, width, height)` from a `wl_shm` buffer into
    /// the cached texture for `id`.
    ///
    /// Damage rectangles are clamped to `[0..width, 0..height]` and empty rects are skipped. If no
    /// texture is cached for `id` yet, or if `(width, height, format)` changed, the texture is
    /// recreated and automatically receives a full upload regardless of `damage`.
    ///
    /// # Errors
    /// - Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    /// - Returns [`GpuError::InvalidDimensions`] if `width == 0 || height == 0`.
    /// - Returns [`GpuError::DmabufImport`] if `stride < width * 4` or `pixels` is shorter than
    ///   the required byte footprint for `(width, height, stride)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "upload_damage mirrors the explicit wl_shm buffer geometry plus damage rects"
    )]
    pub fn upload_damage(
        &mut self,
        ctx: &VulkanHostContext,
        id: ClientBufferId,
        width: u32,
        height: u32,
        stride: u32,
        format: ShmPixelFormat,
        pixels: &[u8],
        damage: &[(u32, u32, u32, u32)],
    ) -> Result<&ImportedClientTexture, GpuError> {
        let format_info = validate_shm_upload(ctx, width, height, stride, format, pixels)?;
        let (entry, recreated) = self.ensure_shm_texture(ctx, id, width, height, format_info);

        if recreated {
            write_shm_subrect(
                ctx.queue(),
                entry.texture(),
                stride,
                format_info.bytes_per_pixel,
                pixels,
                0,
                0,
                width,
                height,
            );
            entry.upload_revision = entry.upload_revision.wrapping_add(1).max(1);
            return Ok(entry);
        }

        let mut uploaded_any = false;
        for &(rx, ry, rw, rh) in damage {
            let x0 = rx.min(width);
            let y0 = ry.min(height);
            let x1 = rx.saturating_add(rw).min(width);
            let y1 = ry.saturating_add(rh).min(height);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            write_shm_subrect(
                ctx.queue(),
                entry.texture(),
                stride,
                format_info.bytes_per_pixel,
                pixels,
                x0,
                y0,
                x1 - x0,
                y1 - y0,
            );
            uploaded_any = true;
        }
        if uploaded_any {
            entry.upload_revision = entry.upload_revision.wrapping_add(1).max(1);
        }

        Ok(entry)
    }

    /// Returns a previously uploaded SHM texture by [`ClientBufferId`], if cached.
    #[must_use]
    pub fn get(&self, id: ClientBufferId) -> Option<&ImportedClientTexture> {
        self.entries.get(&id)
    }

    /// Returns `true` if `id` is currently cached.
    #[must_use]
    pub fn contains(&self, id: ClientBufferId) -> bool {
        self.entries.contains_key(&id)
    }

    /// Evicts `id` from the cache, returning `true` if an entry was removed.
    pub fn evict(&mut self, id: ClientBufferId) -> bool {
        self.entries.remove(&id).is_some()
    }

    /// Retains only cached textures for which `predicate` returns `true`.
    pub fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(ClientBufferId, &ImportedClientTexture) -> bool,
    {
        self.entries.retain(|&id, tex| predicate(id, tex));
    }

    /// Evicts all cached textures (for example during `GPU_LOST` recovery).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns the number of cached SHM textures.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the cache contains no textures.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn ensure_shm_texture(
        &mut self,
        ctx: &VulkanHostContext,
        id: ClientBufferId,
        width: u32,
        height: u32,
        format: ClientFormatInfo,
    ) -> (&mut ImportedClientTexture, bool) {
        match self.entries.entry(id) {
            Entry::Occupied(mut occupied) => {
                let existing = occupied.get();
                if existing.width == width && existing.height == height && existing.format == format
                {
                    (occupied.into_mut(), false)
                } else {
                    let tex = create_shm_texture(ctx, width, height, format, self.next_generation);
                    self.next_generation = self.next_generation.wrapping_add(1).max(1);
                    occupied.insert(tex);
                    (occupied.into_mut(), true)
                }
            }
            Entry::Vacant(vacant) => {
                let tex = create_shm_texture(ctx, width, height, format, self.next_generation);
                self.next_generation = self.next_generation.wrapping_add(1).max(1);
                (vacant.insert(tex), true)
            }
        }
    }
}

/// Bounded cache of 1×1 `Rgba8Unorm` `wgpu::Texture`s keyed by `[u8; 4]` RGBA color for Wayland
/// `wp_single_pixel_buffer_v1` surfaces.
#[derive(Debug)]
pub struct SinglePixelTextureCache {
    entries: HashMap<[u8; 4], ImportedClientTexture>,
    insertion_order: VecDeque<[u8; 4]>,
    max_entries: usize,
    next_generation: u64,
}

impl Default for SinglePixelTextureCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SinglePixelTextureCache {
    /// Creates a [`SinglePixelTextureCache`] bounded to [`DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY`]
    /// (`256`) unique colors.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY)
    }

    /// Creates a [`SinglePixelTextureCache`] bounded to `max_entries.max(1)` unique colors.
    #[must_use]
    pub fn with_capacity(max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        Self {
            entries: HashMap::with_capacity(cap.min(DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY)),
            insertion_order: VecDeque::with_capacity(cap.min(DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY)),
            max_entries: cap,
            next_generation: 1,
        }
    }

    /// Converts Wayland `wp_single_pixel_buffer_v1` 32-bit unsigned normalized color channels
    /// (`0..=u32::MAX`) into an 8-bit `[r, g, b, a]` cache key with round-to-nearest quantization.
    #[must_use]
    pub const fn rgba8_from_wp_u32(r: u32, g: u32, b: u32, a: u32) -> [u8; 4] {
        [
            quantize_u32_to_u8(r),
            quantize_u32_to_u8(g),
            quantize_u32_to_u8(b),
            quantize_u32_to_u8(a),
        ]
    }

    /// Returns the cached 1×1 `Rgba8Unorm` texture for `rgba`, creating and uploading it if not
    /// already present (evicting the oldest entry if the cache is at capacity).
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn get_or_create(
        &mut self,
        ctx: &VulkanHostContext,
        rgba: [u8; 4],
    ) -> Result<&ImportedClientTexture, GpuError> {
        self.get_or_create_with_evicted(ctx, rgba)
            .map(|(tex, _evicted)| tex)
    }

    /// Like [`Self::get_or_create`], additionally returning the evicted `[u8; 4]` color key when
    /// inserting a new color displaced the oldest cached entry so downstream bind-group caches
    /// (such as [`crate::SceneCompositor`]) can evict the stale bind group immediately.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`] if `ctx.gpu_lost()` is `true`.
    pub fn get_or_create_with_evicted(
        &mut self,
        ctx: &VulkanHostContext,
        rgba: [u8; 4],
    ) -> Result<(&ImportedClientTexture, Option<[u8; 4]>), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }

        let mut evicted = None;
        if !self.entries.contains_key(&rgba) {
            while self.entries.len() >= self.max_entries {
                let Some(oldest) = self.insertion_order.pop_front() else {
                    break;
                };
                if self.entries.remove(&oldest).is_some() {
                    evicted = Some(oldest);
                }
            }

            let tex = create_single_pixel_texture(ctx, rgba, self.next_generation);
            self.next_generation = self.next_generation.wrapping_add(1).max(1);
            self.entries.insert(rgba, tex);
            self.insertion_order.push_back(rgba);
        }

        let tex = self.entries.get(&rgba).ok_or_else(|| {
            GpuError::DmabufImport("single-pixel texture missing after insertion".to_owned())
        })?;
        Ok((tex, evicted))
    }

    /// Returns a cached 1×1 texture for `rgba`, if present.
    #[must_use]
    pub fn get(&self, rgba: [u8; 4]) -> Option<&ImportedClientTexture> {
        self.entries.get(&rgba)
    }

    /// Returns the maximum number of cached 1×1 colors.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.max_entries
    }

    /// Returns the current number of cached 1×1 textures.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no 1×1 textures are cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Clears all cached 1×1 textures (for example during `GPU_LOST` recovery).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.insertion_order.clear();
    }
}

/// Builds a `VkImageMemoryBarrier` acquiring queue-family ownership of an imported DMA-BUF image
/// from `VK_QUEUE_FAMILY_FOREIGN_EXT` into `queue_family_index` and transitioning its layout from
/// `GENERAL` to `SHADER_READ_ONLY_OPTIMAL`.
pub fn foreign_queue_acquire_barrier(
    image: vk::Image,
    queue_family_index: u32,
) -> vk::ImageMemoryBarrier<'static> {
    build_external_queue_acquire_barrier(image, vk::QUEUE_FAMILY_FOREIGN_EXT, queue_family_index)
}

/// Builds a `VkImageMemoryBarrier` releasing queue-family ownership of an imported DMA-BUF image
/// from `queue_family_index` back to `VK_QUEUE_FAMILY_FOREIGN_EXT` and transitioning its layout
/// from `SHADER_READ_ONLY_OPTIMAL` to `GENERAL`.
pub fn foreign_queue_release_barrier(
    image: vk::Image,
    queue_family_index: u32,
) -> vk::ImageMemoryBarrier<'static> {
    build_external_queue_release_barrier(image, vk::QUEUE_FAMILY_FOREIGN_EXT, queue_family_index)
}

/// Builds an acquire `VkImageMemoryBarrier` using the chosen external queue family
/// (`VK_QUEUE_FAMILY_FOREIGN_EXT`, `VK_QUEUE_FAMILY_EXTERNAL`, or `VK_QUEUE_FAMILY_IGNORED`).
///
/// Honors Vulkan `VUID-VkImageMemoryBarrier-srcQueueFamilyIndex-04070`: when
/// `external_queue_family == vk::QUEUE_FAMILY_IGNORED`, both `src_queue_family_index` and
/// `dst_queue_family_index` are set to `VK_QUEUE_FAMILY_IGNORED` for a pure same-queue layout
/// transition.
pub(crate) fn build_external_queue_acquire_barrier(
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
        .dst_access_mask(vk::AccessFlags::SHADER_READ)
        .old_layout(vk::ImageLayout::GENERAL)
        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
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

/// Builds a release `VkImageMemoryBarrier` using the chosen external queue family
/// (`VK_QUEUE_FAMILY_FOREIGN_EXT`, `VK_QUEUE_FAMILY_EXTERNAL`, or `VK_QUEUE_FAMILY_IGNORED`).
pub(crate) fn build_external_queue_release_barrier(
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
        .src_access_mask(vk::AccessFlags::SHADER_READ)
        .dst_access_mask(vk::AccessFlags::empty())
        .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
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

/// Selects the appropriate external queue family sentinel for `ctx`:
/// - `VK_QUEUE_FAMILY_FOREIGN_EXT` when both external DMA-BUF support and
///   `VK_EXT_queue_family_foreign` are active,
/// - `VK_QUEUE_FAMILY_EXTERNAL` when external DMA-BUF support is active without
///   `VK_EXT_queue_family_foreign`,
/// - `VK_QUEUE_FAMILY_IGNORED` otherwise (pure `GENERAL <-> SHADER_READ_ONLY_OPTIMAL` layout
///   transition).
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

/// Collects unique non-null DMA-BUF `vk::Image` handles from `textures` in first-seen order so a
/// single `vkCmdPipelineBarrier` never emits duplicate barriers for the same cached texture.
pub(crate) fn collect_unique_dmabuf_images(textures: &[&ImportedClientTexture]) -> Vec<vk::Image> {
    let mut unique = Vec::with_capacity(textures.len());
    for tex in textures {
        if !tex.is_dmabuf() {
            continue;
        }
        let Some(image) = tex.raw_image() else {
            continue;
        };
        if image != vk::Image::null() && !unique.contains(&image) {
            unique.push(image);
        }
    }
    unique
}

#[expect(
    unsafe_code,
    reason = "recording a DMA-BUF acquire barrier into a wgpu CommandEncoder requires unsafe as_hal_mut, raw_handle, and vkCmdPipelineBarrier"
)]
fn record_foreign_queue_acquire_images(
    ctx: &VulkanHostContext,
    interop: &VulkanInteropHandles,
    encoder: &mut wgpu::CommandEncoder,
    unique_images: &[vk::Image],
) -> bool {
    if unique_images.is_empty() {
        return false;
    }

    let external_qf = select_external_queue_family(ctx);
    let local_qf = interop.queue_family_index();
    let barriers: Vec<vk::ImageMemoryBarrier<'_>> = unique_images
        .iter()
        .map(|&image| build_external_queue_acquire_barrier(image, external_qf, local_qf))
        .collect();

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
        // SAFETY: `cmd_buf` is a live recording command buffer on `interop.device()`,
        // `external_qf` was selected against `ctx.capabilities()`, and every unique `VkImage` in
        // `barriers` is alive for the duration of this borrow.
        unsafe {
            interop.device().cmd_pipeline_barrier(
                cmd_buf,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers,
            );
        }
        true
    };

    // SAFETY: `encoder` was created on `ctx.device()` and is open for recording. `record` does not
    // destroy or reset the underlying Vulkan command encoder or command buffer.
    unsafe { encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(record) }
}

/// Records a batched acquire barrier into a dedicated raw `wgpu::CommandEncoder` for all unique
/// DMA-BUF textures in `textures`.
///
/// Uses `VK_QUEUE_FAMILY_FOREIGN_EXT` when `supports_queue_family_foreign` is enabled on a
/// DMA-BUF-capable context, falling back to `VK_QUEUE_FAMILY_EXTERNAL` (Vulkan 1.1+) or
/// `VK_QUEUE_FAMILY_IGNORED` so imported images always transition cleanly from `GENERAL` to
/// `SHADER_READ_ONLY_OPTIMAL`.
///
/// # `wgpu` Encoding Constraint
/// `wgpu` 30 forbids mixing raw HAL commands (`CommandEncoder::as_hal_mut`) with high-level `wgpu`
/// render/compute passes on the **same** `CommandEncoder`. Pass a dedicated `CommandEncoder` (or
/// use [`encode_foreign_queue_acquire`]) and submit `[acquire_cmd, scene_cmd, release_cmd]`
/// together in a single `wgpu::Queue::submit` call (`1` `vkQueueSubmit`).
///
/// Returns `true` if a Vulkan pipeline barrier was recorded, or `false` if `ctx.gpu_lost()`, no
/// DMA-BUF images were provided, or the encoder is not backed by Vulkan.
pub fn record_foreign_queue_acquire(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    textures: &[&ImportedClientTexture],
) -> bool {
    if ctx.gpu_lost() {
        return false;
    }
    let Some(interop) = ctx.interop() else {
        return false;
    };
    let unique_images = collect_unique_dmabuf_images(textures);
    record_foreign_queue_acquire_images(ctx, interop, encoder, &unique_images)
}

#[expect(
    unsafe_code,
    reason = "recording a DMA-BUF release barrier into a wgpu CommandEncoder requires unsafe as_hal_mut, raw_handle, and vkCmdPipelineBarrier"
)]
fn record_foreign_queue_release_images(
    ctx: &VulkanHostContext,
    interop: &VulkanInteropHandles,
    encoder: &mut wgpu::CommandEncoder,
    unique_images: &[vk::Image],
) -> bool {
    if unique_images.is_empty() {
        return false;
    }

    let external_qf = select_external_queue_family(ctx);
    let local_qf = interop.queue_family_index();
    let barriers: Vec<vk::ImageMemoryBarrier<'_>> = unique_images
        .iter()
        .map(|&image| build_external_queue_release_barrier(image, external_qf, local_qf))
        .collect();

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
        // SAFETY: `cmd_buf` is a live recording command buffer on `interop.device()`,
        // `external_qf` was selected against `ctx.capabilities()`, and every unique `VkImage` in
        // `barriers` is alive for the duration of this borrow.
        unsafe {
            interop.device().cmd_pipeline_barrier(
                cmd_buf,
                vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers,
            );
        }
        true
    };

    // SAFETY: `encoder` was created on `ctx.device()` and is open for recording. `record` does not
    // destroy or reset the underlying Vulkan command encoder or command buffer.
    unsafe { encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(record) }
}

/// Records a batched release barrier into a dedicated raw `wgpu::CommandEncoder` for all unique
/// DMA-BUF textures in `textures`.
///
/// Uses `VK_QUEUE_FAMILY_FOREIGN_EXT` when `supports_queue_family_foreign` is enabled on a
/// DMA-BUF-capable context, falling back to `VK_QUEUE_FAMILY_EXTERNAL` (Vulkan 1.1+) or
/// `VK_QUEUE_FAMILY_IGNORED` so imported images transition cleanly from `SHADER_READ_ONLY_OPTIMAL`
/// back to `GENERAL`.
///
/// # `wgpu` Encoding Constraint
/// `wgpu` 30 forbids mixing raw HAL commands (`CommandEncoder::as_hal_mut`) with high-level `wgpu`
/// render/compute passes on the **same** `CommandEncoder`. Pass a dedicated `CommandEncoder` (or
/// use [`encode_foreign_queue_release`]) and submit `[acquire_cmd, scene_cmd, release_cmd]`
/// together in a single `wgpu::Queue::submit` call (`1` `vkQueueSubmit`).
///
/// Returns `true` if a Vulkan pipeline barrier was recorded, or `false` if `ctx.gpu_lost()`, no
/// DMA-BUF images were provided, or the encoder is not backed by Vulkan.
pub fn record_foreign_queue_release(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    textures: &[&ImportedClientTexture],
) -> bool {
    if ctx.gpu_lost() {
        return false;
    }
    let Some(interop) = ctx.interop() else {
        return false;
    };
    let unique_images = collect_unique_dmabuf_images(textures);
    record_foreign_queue_release_images(ctx, interop, encoder, &unique_images)
}

/// Allocates and finishes a standalone `wgpu::CommandBuffer` containing the batched DMA-BUF
/// acquire barriers for `textures`, ready to prepend to a single `wgpu::Queue::submit` batch
/// alongside the scene's `CommandBuffer`.
///
/// Returns `None` without allocating an encoder if `ctx.gpu_lost()`, `ctx.interop().is_none()`, or
/// `textures` contains no DMA-BUF images.
#[must_use]
pub fn encode_foreign_queue_acquire(
    ctx: &VulkanHostContext,
    textures: &[&ImportedClientTexture],
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() {
        return None;
    }
    let interop = ctx.interop()?;
    let unique_images = collect_unique_dmabuf_images(textures);
    if unique_images.is_empty() {
        return None;
    }
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-dmabuf-acquire-barriers"),
        });
    if record_foreign_queue_acquire_images(ctx, interop, &mut encoder, &unique_images) {
        Some(encoder.finish())
    } else {
        None
    }
}

/// Allocates and finishes a standalone `wgpu::CommandBuffer` containing the batched DMA-BUF
/// release barriers for `textures`, ready to append to a single `wgpu::Queue::submit` batch
/// alongside the scene's `CommandBuffer`.
///
/// Returns `None` without allocating an encoder if `ctx.gpu_lost()`, `ctx.interop().is_none()`, or
/// `textures` contains no DMA-BUF images.
#[must_use]
pub fn encode_foreign_queue_release(
    ctx: &VulkanHostContext,
    textures: &[&ImportedClientTexture],
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() {
        return None;
    }
    let interop = ctx.interop()?;
    let unique_images = collect_unique_dmabuf_images(textures);
    if unique_images.is_empty() {
        return None;
    }
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-dmabuf-release-barriers"),
        });
    if record_foreign_queue_release_images(ctx, interop, &mut encoder, &unique_images) {
        Some(encoder.finish())
    } else {
        None
    }
}

/// Validates a [`ClientDmabufDesc`] purely on the CPU before touching Vulkan.
fn validate_dmabuf_desc(
    desc: &ClientDmabufDesc<'_>,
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
        GpuError::DmabufImport(format!(
            "unsupported DRM FourCC {:#010x} ({:?})",
            desc.fourcc,
            desc.fourcc.to_le_bytes()
        ))
    })?;

    if desc.planes.is_empty() || desc.planes.len() > MAX_DMABUF_PLANES {
        return Err(GpuError::DmabufImport(format!(
            "invalid DMA-BUF plane count {} (expected 1..={MAX_DMABUF_PLANES})",
            desc.planes.len()
        )));
    }

    for (idx, plane) in desc.planes.iter().enumerate() {
        if plane.stride == 0 {
            return Err(GpuError::DmabufImport(format!(
                "DMA-BUF plane {idx} has zero stride"
            )));
        }
    }

    let min_row_bytes = desc
        .width
        .checked_mul(format_info.bytes_per_pixel)
        .ok_or_else(|| GpuError::DmabufImport("DMA-BUF row byte size overflow".to_owned()))?;
    if (desc.modifier == DRM_FORMAT_MOD_LINEAR || desc.modifier == DRM_FORMAT_MOD_INVALID)
        && desc.planes[0].stride < min_row_bytes
    {
        return Err(GpuError::DmabufImport(format!(
            "DMA-BUF plane 0 stride {} is smaller than width * bpp ({min_row_bytes})",
            desc.planes[0].stride
        )));
    }

    Ok(format_info)
}

/// Validates a `wl_shm` upload request before touching `wgpu`.
fn validate_shm_upload(
    ctx: &VulkanHostContext,
    width: u32,
    height: u32,
    stride: u32,
    format: ShmPixelFormat,
    pixels: &[u8],
) -> Result<ClientFormatInfo, GpuError> {
    if ctx.gpu_lost() {
        return Err(GpuError::DeviceLost);
    }
    let max_dim = ctx.device().limits().max_texture_dimension_2d;
    if width == 0 || height == 0 || width > max_dim || height > max_dim {
        return Err(GpuError::InvalidDimensions { width, height });
    }

    let format_info = format.to_client_format();
    let row_bytes = width
        .checked_mul(format_info.bytes_per_pixel)
        .ok_or_else(|| GpuError::DmabufImport("SHM row byte size overflow".to_owned()))?;
    if stride < row_bytes {
        return Err(GpuError::DmabufImport(format!(
            "SHM stride {stride} is smaller than width * bpp ({row_bytes})"
        )));
    }

    let required_bytes = usize::try_from(height - 1)
        .ok()
        .and_then(|rows| usize::try_from(stride).ok()?.checked_mul(rows))
        .and_then(|prefix| usize::try_from(row_bytes).ok()?.checked_add(prefix))
        .ok_or_else(|| GpuError::DmabufImport("SHM buffer byte length overflow".to_owned()))?;

    if pixels.len() < required_bytes {
        return Err(GpuError::DmabufImport(format!(
            "SHM pixel slice length {} is smaller than required {} bytes ({width}x{height}, stride {stride})",
            pixels.len(),
            required_bytes
        )));
    }

    Ok(format_info)
}

/// Creates a `wgpu::Texture` + `wgpu::TextureView` for `wl_shm` CPU uploads.
fn create_shm_texture(
    ctx: &VulkanHostContext,
    width: u32,
    height: u32,
    format: ClientFormatInfo,
    generation: u64,
) -> ImportedClientTexture {
    let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-client-shm"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format.wgpu_format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    ImportedClientTexture {
        view,
        texture,
        width,
        height,
        format,
        is_dmabuf: false,
        raw_image: None,
        generation,
        upload_revision: 1,
    }
}

/// Uploads a sub-rectangle `(x, y, width, height)` of `pixels` into `texture` via
/// `wgpu::Queue::write_texture`, slicing only the damaged byte span and preserving arbitrary row
/// strides directly.
#[expect(
    clippy::too_many_arguments,
    reason = "internal helper bundling queue, texture, source layout, and destination subrect"
)]
fn write_shm_subrect(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    stride: u32,
    bytes_per_pixel: u32,
    pixels: &[u8],
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) {
    if width == 0 || height == 0 {
        return;
    }
    let stride_usize = stride as usize;
    let bpp_usize = bytes_per_pixel as usize;
    let start = (y as usize) * stride_usize + (x as usize) * bpp_usize;
    let subrect_bytes = ((height - 1) as usize) * stride_usize + (width as usize) * bpp_usize;
    let subrect = &pixels[start..start + subrect_bytes];
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d { x, y, z: 0 },
            aspect: wgpu::TextureAspect::All,
        },
        subrect,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: (height > 1).then_some(stride),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

/// Creates and populates a 1×1 `Rgba8Unorm` texture for [`SinglePixelTextureCache`].
fn create_single_pixel_texture(
    ctx: &VulkanHostContext,
    rgba: [u8; 4],
    generation: u64,
) -> ImportedClientTexture {
    let format = fourcc_to_client_format(DRM_FORMAT_ABGR8888).unwrap_or(ClientFormatInfo {
        fourcc: DRM_FORMAT_ABGR8888,
        vk_format: vk::Format::R8G8B8A8_UNORM,
        wgpu_format: wgpu::TextureFormat::Rgba8Unorm,
        is_opaque: false,
        bytes_per_pixel: 4,
    });

    let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-client-single-pixel"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format.wgpu_format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    ImportedClientTexture {
        view,
        texture,
        width: 1,
        height: 1,
        format,
        is_dmabuf: false,
        raw_image: None,
        generation,
        upload_revision: 1,
    }
}

/// Round-to-nearest conversion from a Wayland `wp_single_pixel_buffer_v1` `u32` channel
/// (`0..=u32::MAX`) to `u8` (`0..=255`).
const fn quantize_u32_to_u8(value: u32) -> u8 {
    let numerator = (value as u64) * 255 + ((u32::MAX as u64) / 2);
    (numerator / (u32::MAX as u64)) as u8
}

/// Determines whether multi-plane DMA-BUF descriptors reference distinct underlying kernel
/// DMA-BUF objects (requiring `VK_IMAGE_CREATE_DISJOINT_BIT` and per-plane memory binds).
fn planes_are_disjoint(planes: &[DmabufPlaneDesc<'_>]) -> Result<bool, GpuError> {
    if planes.len() <= 1 {
        return Ok(false);
    }

    let first_stat = rustix::fs::fstat(planes[0].fd)
        .map_err(|err| GpuError::DmabufImport(format!("fstat failed on DMA-BUF plane 0: {err}")))?;
    let first_id = (first_stat.st_dev, first_stat.st_ino);

    for (idx, plane) in planes.iter().enumerate().skip(1) {
        if plane.fd.as_raw_fd() == planes[0].fd.as_raw_fd() {
            continue;
        }
        let stat = rustix::fs::fstat(plane.fd).map_err(|err| {
            GpuError::DmabufImport(format!("fstat failed on DMA-BUF plane {idx}: {err}"))
        })?;
        if (stat.st_dev, stat.st_ino) != first_id {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Maps a DMA-BUF plane index (`0..=3`) to its `VK_EXT_image_drm_format_modifier` memory plane
/// aspect flag.
fn memory_plane_aspect(plane_idx: usize) -> Result<vk::ImageAspectFlags, GpuError> {
    match plane_idx {
        0 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT),
        1 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_1_EXT),
        2 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_2_EXT),
        3 => Ok(vk::ImageAspectFlags::MEMORY_PLANE_3_EXT),
        other => Err(GpuError::DmabufImport(format!(
            "DMA-BUF plane index {other} exceeds maximum supported plane count ({MAX_DMABUF_PLANES})"
        ))),
    }
}

/// Validates a requested `(modifier, plane_count, is_disjoint)` tuple against driver-reported
/// `VkDrmFormatModifierPropertiesEXT` entries for a Vulkan format.
fn validate_drm_modifier_props(
    modifier: u64,
    plane_count: usize,
    is_disjoint: bool,
    props: &[vk::DrmFormatModifierPropertiesEXT],
) -> Result<(), GpuError> {
    let entry = props
        .iter()
        .find(|prop| prop.drm_format_modifier == modifier)
        .ok_or_else(|| {
            GpuError::DmabufImport(format!(
                "DRM format modifier {modifier:#x} is not supported by the active Vulkan driver"
            ))
        })?;

    let features = entry.drm_format_modifier_tiling_features;
    if !features.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE) {
        return Err(GpuError::DmabufImport(format!(
            "DRM format modifier {modifier:#x} does not support VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT"
        )));
    }

    let expected_planes = usize::try_from(entry.drm_format_modifier_plane_count).unwrap_or(0);
    if plane_count != expected_planes {
        return Err(GpuError::DmabufImport(format!(
            "DMA-BUF plane count {plane_count} does not match driver drmFormatModifierPlaneCount {expected_planes} for modifier {modifier:#x}"
        )));
    }

    if is_disjoint && !features.contains(vk::FormatFeatureFlags::DISJOINT) {
        return Err(GpuError::DmabufImport(format!(
            "disjoint DMA-BUF planes requested for modifier {modifier:#x}, but driver lacks VK_FORMAT_FEATURE_DISJOINT_BIT"
        )));
    }

    Ok(())
}

/// Queries `vkGetPhysicalDeviceFormatProperties2` + `VkDrmFormatModifierPropertiesListEXT` for
/// `vk_format` and verifies that `modifier`, `plane_count`, and `is_disjoint` are supported by the
/// active Vulkan physical device before calling `vkCreateImage`.
#[expect(
    unsafe_code,
    reason = "querying VkDrmFormatModifierPropertiesListEXT requires unsafe vkGetPhysicalDeviceFormatProperties2"
)]
fn query_and_validate_drm_modifier(
    interop: &VulkanInteropHandles,
    vk_format: vk::Format,
    modifier: u64,
    plane_count: usize,
    is_disjoint: bool,
) -> Result<(), GpuError> {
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
        return Err(GpuError::DmabufImport(format!(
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

    validate_drm_modifier_props(
        modifier,
        plane_count,
        is_disjoint,
        &raw_props[..actual_count],
    )
}

/// Imports a client Linux DMA-BUF into `ctx` via `VK_EXT_external_memory_dma_buf` +
/// `VK_KHR_external_memory_fd` (and `VK_EXT_image_drm_format_modifier` when supported and
/// `modifier != DRM_FORMAT_MOD_INVALID`) and wraps it as a `wgpu::Texture`.
#[expect(
    unsafe_code,
    reason = "importing a Linux DMA-BUF into Vulkan external memory and wrapping it via wgpu-hal requires unsafe ash and wgpu-hal calls"
)]
fn import_dmabuf_texture(
    ctx: &VulkanHostContext,
    desc: &ClientDmabufDesc<'_>,
    format_info: ClientFormatInfo,
    generation: u64,
) -> Result<ImportedClientTexture, GpuError> {
    if !ctx.supports_dmabuf_export() {
        return Err(GpuError::DmabufImport(
            "active VulkanHostContext does not support Linux DMA-BUF external memory".to_owned(),
        ));
    }
    let interop = ctx.interop().ok_or_else(|| {
        GpuError::DmabufImport("Vulkan interop handles are unavailable".to_owned())
    })?;
    if !interop.has_extension(ash::khr::external_memory_fd::NAME)
        || !interop.has_extension(ash::ext::external_memory_dma_buf::NAME)
    {
        return Err(GpuError::DmabufImport(
            "required VK_KHR_external_memory_fd / VK_EXT_external_memory_dma_buf extensions are not enabled"
                .to_owned(),
        ));
    }

    let use_drm_modifier =
        ctx.capabilities().supports_drm_format_modifier && desc.modifier != DRM_FORMAT_MOD_INVALID;
    if !use_drm_modifier {
        if desc.planes.len() > 1 {
            return Err(GpuError::DmabufImport(format!(
                "multi-plane DMA-BUF ({} planes) requires VK_EXT_image_drm_format_modifier and a valid modifier",
                desc.planes.len()
            )));
        }
        // Per Vulkan spec `VUID-vkBindImageMemory-memory-01509`, dedicated external-memory binds
        // require `memoryOffset == 0`. Non-zero plane offsets require explicit DRM modifier plane
        // layouts via `VK_EXT_image_drm_format_modifier`.
        if desc.planes[0].offset != 0 {
            return Err(GpuError::DmabufImport(format!(
                "non-zero DMA-BUF plane 0 offset ({}) requires VK_EXT_image_drm_format_modifier",
                desc.planes[0].offset
            )));
        }
    }

    let is_disjoint = if use_drm_modifier {
        planes_are_disjoint(desc.planes)?
    } else {
        false
    };

    if use_drm_modifier {
        query_and_validate_drm_modifier(
            interop,
            format_info.vk_format,
            desc.modifier,
            desc.planes.len(),
            is_disjoint,
        )?;
    }

    let vk_image =
        create_imported_vk_image(interop, desc, format_info, use_drm_modifier, is_disjoint)?;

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
            let vk_memory = allocate_imported_dmabuf_memory(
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
            GpuError::DmabufImport(format!("vkBindImageMemory2 (disjoint) failed: {err}"))
        })?;
    } else {
        // SAFETY: `vk_image` is a valid `VkImage` created on `interop.device()`.
        let mem_reqs = unsafe { interop.device().get_image_memory_requirements(vk_image) };

        let vk_memory = allocate_imported_dmabuf_memory(
            interop,
            &ext_mem_fd,
            desc.planes[0].fd,
            mem_reqs,
            Some(vk_image),
        )?;
        memory_guard.push(vk_memory);

        // SAFETY: `vk_image` and `vk_memory` are valid handles on `interop.device()`, allocated
        // for `mem_reqs` with a compatible memory type index and `memoryOffset == 0` (matching
        // `MemoryDedicatedAllocateInfo` and `VUID-vkBindImageMemory-memory-01509`).
        unsafe { interop.device().bind_image_memory(vk_image, vk_memory, 0) }
            .map_err(|err| GpuError::DmabufImport(format!("vkBindImageMemory failed: {err}")))?;
    }

    let extent = wgpu::Extent3d {
        width: desc.width,
        height: desc.height,
        depth_or_array_layers: 1,
    };
    // Keep imported client textures strictly sampled (`RESOURCE` / `TEXTURE_BINDING`) so `wgpu`
    // never transitions them out of `SHADER_READ_ONLY_OPTIMAL` (e.g. to `TRANSFER_SRC_OPTIMAL`),
    // keeping `record_foreign_queue_release`'s `old_layout = SHADER_READ_ONLY_OPTIMAL` exact.
    let hal_desc = wgpu_hal::TextureDescriptor {
        label: Some("kylver-client-dmabuf"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format_info.wgpu_format,
        usage: wgpu::TextureUses::RESOURCE,
        memory_flags: wgpu_hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let wgpu_desc = wgpu::TextureDescriptor {
        label: Some("kylver-client-dmabuf"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: format_info.wgpu_format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };

    // SAFETY: `ctx.device()` is live and backed by Vulkan; we never destroy the guard's
    // underlying `wgpu_hal::vulkan::Device`.
    let hal_device_guard =
        unsafe { ctx.device().as_hal::<wgpu_hal::api::Vulkan>() }.ok_or_else(|| {
            GpuError::DmabufImport("wgpu device is not backed by wgpu-hal Vulkan".to_owned())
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
    // `wgpu_desc`. Passing `TextureUses::RESOURCE` preserves the client's existing DMA-BUF image
    // contents (avoiding a destructive `UNDEFINED` layout transition); callers record
    // `record_foreign_queue_acquire` before sampling and `record_foreign_queue_release` afterward.
    let texture = unsafe {
        ctx.device()
            .create_texture_from_hal::<wgpu_hal::api::Vulkan>(
                hal_texture,
                &wgpu_desc,
                wgpu::TextureUses::RESOURCE,
            )
    };
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

    debug!(
        width = desc.width,
        height = desc.height,
        fourcc = ?format_info.fourcc_bytes(),
        modifier = format_args!("{:#x}", desc.modifier),
        planes = desc.planes.len(),
        disjoint = is_disjoint,
        use_drm_modifier,
        "imported client Linux DMA-BUF into wgpu::Texture"
    );

    Ok(ImportedClientTexture {
        view,
        texture,
        width: desc.width,
        height: desc.height,
        format: format_info,
        is_dmabuf: true,
        raw_image: Some(owned_image),
        generation,
        upload_revision: 1,
    })
}

/// Creates a sampled-only `VkImage` configured for external DMA-BUF memory import.
///
/// On the `VK_IMAGE_TILING_LINEAR` fallback path, also verifies via `vkGetImageSubresourceLayout`
/// that the driver's linear `row_pitch` matches `desc.planes[0].stride` and `offset == 0` so
/// stride-mismatched linear buffers are rejected cleanly instead of rendering skewed pixels.
#[expect(
    unsafe_code,
    reason = "creating a DMA-BUF importable VkImage and querying linear subresource layout require unsafe ash calls"
)]
fn create_imported_vk_image(
    interop: &VulkanInteropHandles,
    desc: &ClientDmabufDesc<'_>,
    format_info: ClientFormatInfo,
    use_drm_modifier: bool,
    is_disjoint: bool,
) -> Result<vk::Image, GpuError> {
    let mut base_flags = vk::ImageCreateFlags::empty();
    if is_disjoint {
        base_flags |= vk::ImageCreateFlags::DISJOINT;
    }
    if format_info.swaps_red_blue() {
        base_flags |= vk::ImageCreateFlags::MUTABLE_FORMAT;
    }

    let extent = vk::Extent3D {
        width: desc.width,
        height: desc.height,
        depth: 1,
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
        let view_formats = [format_info.vk_format, vk::Format::A2B10G10R10_UNORM_PACK32];

        let mut ext_mem_info = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut drm_mod_info = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(desc.modifier)
            .plane_layouts(active_layouts);
        let mut format_list = vk::ImageFormatListCreateInfo::default().view_formats(&view_formats);

        let mut create_info = vk::ImageCreateInfo::default()
            .flags(base_flags)
            .image_type(vk::ImageType::TYPE_2D)
            .format(format_info.vk_format)
            .extent(extent)
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::SAMPLED)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut ext_mem_info)
            .push_next(&mut drm_mod_info);
        if format_info.swaps_red_blue() {
            create_info = create_info.push_next(&mut format_list);
        }

        // SAFETY: `VK_EXT_image_drm_format_modifier` and `VK_EXT_external_memory_dma_buf` are
        // enabled on `interop.device()`, and all `pNext` structs live on the stack across the
        // call.
        return unsafe { interop.device().create_image(&create_info, None) }.map_err(|err| {
            GpuError::DmabufImport(format!(
                "vkCreateImage (DRM_FORMAT_MODIFIER_EXT {:#x}) failed: {err}",
                desc.modifier
            ))
        });
    }

    let tilings: &[vk::ImageTiling] = if desc.modifier == DRM_FORMAT_MOD_LINEAR {
        &[vk::ImageTiling::LINEAR]
    } else {
        &[vk::ImageTiling::OPTIMAL, vk::ImageTiling::LINEAR]
    };

    let mut last_err = None;
    for &tiling in tilings {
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
            .usage(vk::ImageUsageFlags::SAMPLED)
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
                    if layout.offset != 0 || layout.row_pitch != u64::from(desc.planes[0].stride) {
                        return Err(GpuError::DmabufImport(format!(
                            "linear fallback layout mismatch: driver expects offset={}, row_pitch={}, client supplied offset={}, stride={}",
                            layout.offset,
                            layout.row_pitch,
                            desc.planes[0].offset,
                            desc.planes[0].stride
                        )));
                    }
                    return Ok(guard.disarm());
                }
                return Ok(image);
            }
            Err(err) => last_err = Some(err),
        }
    }

    Err(GpuError::DmabufImport(format!(
        "vkCreateImage (fallback tiling) failed: {}",
        last_err.unwrap_or(vk::Result::ERROR_UNKNOWN)
    )))
}

/// Duplicates `plane_fd` via `F_DUPFD_CLOEXEC`, queries `vkGetMemoryFdPropertiesKHR`, and imports
/// the DMA-BUF FD into a Vulkan `VkDeviceMemory` allocation.
///
/// Guarantees strict FD ownership hygiene: on `vkAllocateMemory` error the duplicated `OwnedFd` is
/// closed automatically via Drop; on success ownership transfers to Vulkan via `into_raw_fd()` so
/// it is never double-closed.
#[expect(
    unsafe_code,
    reason = "querying DMA-BUF FD memory properties and importing an external FD into VkDeviceMemory require unsafe ash calls"
)]
fn allocate_imported_dmabuf_memory(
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
    .map_err(|err| GpuError::DmabufImport(format!("vkGetMemoryFdPropertiesKHR failed: {err}")))?;

    let compatible_bits = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
    let memory_type_index = interop
        .find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|| {
            interop.find_memory_type_index(compatible_bits, vk::MemoryPropertyFlags::empty())
        })
        .ok_or_else(|| {
            GpuError::DmabufImport(format!(
                "no compatible Vulkan memory type for image bits {:#x} & dmabuf fd bits {:#x}",
                mem_reqs.memory_type_bits, fd_props.memory_type_bits
            ))
        })?;

    // Duplicate the caller's FD before passing it to `vkAllocateMemory` because Vulkan takes
    // ownership of the imported FD upon success. If `vkAllocateMemory` fails, `dup_fd` drops and
    // closes cleanly without leaking; if it succeeds, `into_raw_fd()` disarms Drop.
    let dup_fd = rustix::io::fcntl_dupfd_cloexec(plane_fd, 0)
        .map_err(|err| GpuError::DmabufImport(format!("failed to dup DMA-BUF fd: {err}")))?;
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
            GpuError::DmabufImport(format!("vkAllocateMemory (import) failed: {err}"))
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
        reason = "destroying a VkImage on import error unwind requires unsafe ash::Device::destroy_image"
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
        reason = "freeing VkDeviceMemory on import error unwind requires unsafe ash::Device::free_memory"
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
pub(crate) mod tests {
    use std::os::fd::AsFd;
    use std::sync::mpsc;

    use ash::vk;

    use super::{
        ClientBufferId, ClientDmabufDesc, DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY, DmabufImportCache,
        DmabufPlaneDesc, ImportedClientTexture, ShmTextureCache, SinglePixelTextureCache,
        build_external_queue_acquire_barrier, build_external_queue_release_barrier,
        collect_unique_dmabuf_images, encode_foreign_queue_acquire, encode_foreign_queue_release,
        foreign_queue_acquire_barrier, foreign_queue_release_barrier, planes_are_disjoint,
        record_foreign_queue_acquire, record_foreign_queue_release, validate_drm_modifier_props,
    };
    use crate::device::VulkanHostContext;
    use crate::dmabuf_bridge::{
        DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
        DmabufPanelTarget,
    };
    use crate::error::GpuError;
    use crate::format_table::{ShmPixelFormat, fourcc_to_client_format};

    /// Reads tightly packed 4-bpp pixels back from a `wgpu::Texture` created with `COPY_SRC`.
    fn readback_texture_bytes(
        ctx: &VulkanHostContext,
        texture: &wgpu::Texture,
        width: u32,
        height: u32,
    ) -> Vec<u8> {
        let unpadded_row = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_row = unpadded_row.div_ceil(align) * align;
        let buf_size = u64::from(padded_row) * u64::from(height);

        let staging = ctx.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-test-readback"),
            size: buf_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-readback-enc"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let sub = ctx.queue().submit(Some(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: None,
            })
            .expect("poll readback submission");
        rx.recv()
            .expect("receive map_async result")
            .expect("map staging buffer");

        let mapped = slice.get_mapped_range().expect("get mapped buffer view");
        let mut out = Vec::with_capacity((unpadded_row * height) as usize);
        for row in 0..height {
            let start = (row * padded_row) as usize;
            let end = start + (unpadded_row as usize);
            out.extend_from_slice(&mapped[start..end]);
        }
        drop(mapped);
        staging.unmap();
        out
    }

    #[test]
    fn shm_texture_cache_full_and_damage_upload_handles_padded_stride_resize_and_eviction() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut cache = ShmTextureCache::new();
        assert!(cache.is_empty());

        // Odd dimensions + non-256-aligned padded stride (13 * 4 = 52 active bytes + 12 padding = 64).
        let width = 13_u32;
        let height = 7_u32;
        let stride = 64_u32;
        let mut pixels = vec![0xEE_u8; (stride * height) as usize];
        for y in 0..height {
            for x in 0..width {
                let off = (y * stride + x * 4) as usize;
                pixels[off] = (x * 15) as u8;
                pixels[off + 1] = (y * 30) as u8;
                pixels[off + 2] = 0x42;
                pixels[off + 3] = 0xFF;
            }
        }

        let buf_id = ClientBufferId(10);
        let gen_1 = {
            let entry = cache
                .upload_full(
                    &ctx,
                    buf_id,
                    width,
                    height,
                    stride,
                    ShmPixelFormat::Abgr8888,
                    &pixels,
                )
                .expect("full SHM upload");
            assert_eq!(entry.width(), width);
            assert_eq!(entry.height(), height);
            assert!(!entry.is_dmabuf());
            assert_eq!(entry.raw_image(), None);
            assert!(!entry.format().is_opaque);
            assert_eq!(entry.format().wgpu_format, wgpu::TextureFormat::Rgba8Unorm);

            let readback = readback_texture_bytes(&ctx, entry.texture(), width, height);
            for y in 0..height {
                for x in 0..width {
                    let idx = ((y * width + x) * 4) as usize;
                    assert_eq!(
                        &readback[idx..idx + 4],
                        &[(x * 15) as u8, (y * 30) as u8, 0x42, 0xFF],
                        "pixel mismatch at ({x}, {y}) after full upload"
                    );
                }
            }
            entry.generation()
        };
        assert_eq!(cache.len(), 1);
        assert!(cache.contains(buf_id));

        // Mutate BOTH pixels inside damage rects AND pixel (0, 0) outside damage rects.
        // Only the damaged rects must change on the GPU!
        pixels[0..4].copy_from_slice(&[0x99, 0x99, 0x99, 0xFF]);
        for y in 2..5_u32 {
            for x in 3..8_u32 {
                let off = (y * stride + x * 4) as usize;
                pixels[off..off + 4].copy_from_slice(&[0x10, 0xA0, 0xF0, 0xFF]);
            }
        }
        for y in 5..7_u32 {
            for x in 11..13_u32 {
                let off = (y * stride + x * 4) as usize;
                pixels[off..off + 4].copy_from_slice(&[0xF0, 0x20, 0x30, 0xFF]);
            }
        }

        // Include an out-of-bounds rect, a zero-area rect, and an edge-clamped rect.
        let damage = [
            (3, 2, 5, 3),
            (100, 100, 10, 10),
            (1, 1, 0, 4),
            (11, 5, 20, 20),
        ];
        {
            let entry = cache
                .upload_damage(
                    &ctx,
                    buf_id,
                    width,
                    height,
                    stride,
                    ShmPixelFormat::Abgr8888,
                    &pixels,
                    &damage,
                )
                .expect("partial damage upload");
            assert_eq!(
                entry.generation(),
                gen_1,
                "in-place damage upload must reuse texture without advancing generation"
            );
            let readback = readback_texture_bytes(&ctx, entry.texture(), width, height);

            // Pixel (0, 0) was outside damage rects => must retain its original value.
            assert_eq!(&readback[0..4], &[0, 0, 0x42, 0xFF]);
            // Pixel (4, 3) was inside (3, 2, 5, 3) => must reflect updated value.
            let p1 = ((3 * width + 4) * 4) as usize;
            assert_eq!(&readback[p1..p1 + 4], &[0x10, 0xA0, 0xF0, 0xFF]);
            // Pixel (12, 6) was inside clamped (11, 5, 20, 20) => must reflect updated value.
            let p2 = ((6 * width + 12) * 4) as usize;
            assert_eq!(&readback[p2..p2 + 4], &[0xF0, 0x20, 0x30, 0xFF]);
        }

        // Resizing via `upload_damage` with a tiny damage rect must recreate the texture and
        // perform a FULL upload so pixels outside the damage rect are initialized properly.
        let new_w = 5_u32;
        let new_h = 4_u32;
        let new_stride = new_w * 4;
        let mut resized_pixels = vec![0_u8; (new_stride * new_h) as usize];
        for chunk in resized_pixels.as_chunks_mut::<4>().0 {
            *chunk = [0x11, 0x22, 0x33, 0x44];
        }
        let gen_2 = {
            let entry = cache
                .upload_damage(
                    &ctx,
                    buf_id,
                    new_w,
                    new_h,
                    new_stride,
                    ShmPixelFormat::Xrgb8888,
                    &resized_pixels,
                    &[(0, 0, 1, 1)],
                )
                .expect("resized damage upload");
            assert!(
                entry.generation() > gen_1,
                "resize/format change must advance generation"
            );
            assert!(entry.format().is_opaque);
            assert_eq!(entry.format().wgpu_format, wgpu::TextureFormat::Bgra8Unorm);

            let readback = readback_texture_bytes(&ctx, entry.texture(), new_w, new_h);
            let last = (((new_h - 1) * new_w + (new_w - 1)) * 4) as usize;
            assert_eq!(
                &readback[last..last + 4],
                &[0x11, 0x22, 0x33, 0x44],
                "resized texture must receive a full upload even when damage is a 1x1 rect"
            );
            entry.generation()
        };
        assert!(gen_2 > gen_1);

        // Validation errors on invalid dimensions / stride / buffer length.
        assert!(matches!(
            cache.upload_full(&ctx, buf_id, 0, 4, 16, ShmPixelFormat::Abgr8888, &[]),
            Err(GpuError::InvalidDimensions {
                width: 0,
                height: 4
            })
        ));
        assert!(matches!(
            cache.upload_full(&ctx, buf_id, 4, 4, 12, ShmPixelFormat::Abgr8888, &[0; 64]),
            Err(GpuError::DmabufImport(_))
        ));
        assert!(matches!(
            cache.upload_full(&ctx, buf_id, 4, 4, 16, ShmPixelFormat::Abgr8888, &[0; 48]),
            Err(GpuError::DmabufImport(_))
        ));

        // Eviction, retain, and clear.
        let other_id = ClientBufferId(20);
        let _ = cache
            .upload_full(
                &ctx,
                other_id,
                2,
                2,
                8,
                ShmPixelFormat::Argb8888,
                &[0xAA; 16],
            )
            .expect("upload second buffer");
        assert_eq!(cache.len(), 2);
        cache.retain(|id, _| id == other_id);
        assert_eq!(cache.len(), 1);
        assert!(cache.get(buf_id).is_none());
        assert!(cache.evict(other_id));
        assert!(!cache.evict(other_id));
        assert!(cache.is_empty());

        // GPU_LOST rejects uploads cleanly.
        ctx.mark_lost();
        assert!(matches!(
            cache.upload_full(&ctx, buf_id, 2, 2, 8, ShmPixelFormat::Argb8888, &[0; 16]),
            Err(GpuError::DeviceLost)
        ));
    }

    #[test]
    fn shm_texture_cache_damage_upload_supports_single_row_and_tight_last_row_slice() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut cache = ShmTextureCache::new();

        // Tightly-sized slice: (height - 1) * stride + width * 4 with no trailing padding on the
        // last row, exercising single-row (height == 1) and bottom-right corner damage rects.
        let width = 6_u32;
        let height = 4_u32;
        let stride = 32_u32; // padded beyond 6 * 4 = 24
        let tight_len = ((height - 1) * stride + width * 4) as usize;
        let mut pixels = vec![0xAA_u8; tight_len];
        for y in 0..height {
            for x in 0..width {
                let off = (y * stride + x * 4) as usize;
                pixels[off..off + 4].copy_from_slice(&[10, 20, 30, 255]);
            }
        }

        let buf_id = ClientBufferId(77);
        let _ = cache
            .upload_full(
                &ctx,
                buf_id,
                width,
                height,
                stride,
                ShmPixelFormat::Abgr8888,
                &pixels,
            )
            .expect("full upload on tight slice");

        // Mutate a single-row interior strip (x=2..5, y=1, h=1) and the bottom-right pixel
        // (x=5, y=3, w=1, h=1), plus an undamaged pixel (0, 0) that must stay unchanged.
        pixels[0..4].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
        for x in 2..5_u32 {
            let off = (stride + x * 4) as usize;
            pixels[off..off + 4].copy_from_slice(&[100, 150, 200, 255]);
        }
        let br_off = (3 * stride + 5 * 4) as usize;
        pixels[br_off..br_off + 4].copy_from_slice(&[250, 50, 25, 255]);

        let entry = cache
            .upload_damage(
                &ctx,
                buf_id,
                width,
                height,
                stride,
                ShmPixelFormat::Abgr8888,
                &pixels,
                &[(2, 1, 3, 1), (5, 3, 1, 1)],
            )
            .expect("single-row and bottom-right damage upload");
        let readback = readback_texture_bytes(&ctx, entry.texture(), width, height);

        assert_eq!(&readback[0..4], &[10, 20, 30, 255]);
        for x in 2..5_u32 {
            let idx = ((width + x) * 4) as usize;
            assert_eq!(&readback[idx..idx + 4], &[100, 150, 200, 255]);
        }
        let br_idx = ((3 * width + 5) * 4) as usize;
        assert_eq!(&readback[br_idx..br_idx + 4], &[250, 50, 25, 255]);
    }

    #[test]
    fn single_pixel_texture_cache_deduplicates_bounds_capacity_and_uploads_exact_rgba() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");

        let default_cache = SinglePixelTextureCache::new();
        assert_eq!(
            default_cache.capacity(),
            DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY
        );
        assert!(default_cache.is_empty());

        assert_eq!(
            SinglePixelTextureCache::rgba8_from_wp_u32(0, 0x8000_0000, u32::MAX, u32::MAX),
            [0, 128, 255, 255]
        );

        let mut cache = SinglePixelTextureCache::with_capacity(3);
        let c1 = [255, 128, 64, 255];
        let gen_1 = {
            let tex = cache.get_or_create(&ctx, c1).expect("create c1");
            assert_eq!(tex.width(), 1);
            assert_eq!(tex.height(), 1);
            assert!(!tex.is_dmabuf());
            assert_eq!(readback_texture_bytes(&ctx, tex.texture(), 1, 1), c1);
            tex.generation()
        };

        // Deduplication: requesting `c1` again returns the exact same generation.
        let gen_1_again = cache
            .get_or_create(&ctx, c1)
            .expect("cached c1")
            .generation();
        assert_eq!(gen_1_again, gen_1);
        assert_eq!(cache.len(), 1);

        // Insert 3 more distinct colors into capacity-3 cache => oldest (`c1`) must be evicted.
        let c2 = [10, 20, 30, 255];
        let c3 = [40, 50, 60, 255];
        let c4 = [70, 80, 90, 200];
        let _ = cache.get_or_create(&ctx, c2).expect("create c2");
        let _ = cache.get_or_create(&ctx, c3).expect("create c3");
        assert_eq!(cache.len(), 3);
        let _ = cache.get_or_create(&ctx, c4).expect("create c4");
        assert_eq!(cache.len(), 3);
        assert!(cache.get(c1).is_none(), "oldest entry must be evicted");
        assert!(cache.get(c2).is_some());
        assert!(cache.get(c3).is_some());
        assert!(cache.get(c4).is_some());

        cache.clear();
        assert!(cache.is_empty());

        ctx.mark_lost();
        assert!(matches!(
            cache.get_or_create(&ctx, c1),
            Err(GpuError::DeviceLost)
        ));
    }

    #[test]
    fn dmabuf_import_cache_validates_inputs_and_reports_unsupported_driver() {
        let fallback_ctx =
            VulkanHostContext::new_headless_fallback().expect("init headless fallback ctx");
        assert!(!fallback_ctx.supports_dmabuf_export());

        let memfd =
            rustix::fs::memfd_create(c"kylver-dmabuf-validation", rustix::fs::MemfdFlags::CLOEXEC)
                .expect("create memfd");
        let valid_plane = DmabufPlaneDesc {
            fd: memfd.as_fd(),
            offset: 0,
            stride: 64,
        };

        let mut cache = DmabufImportCache::new();
        assert!(cache.is_empty());

        // Zero width / height.
        let zero_size = ClientDmabufDesc {
            width: 0,
            height: 16,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[valid_plane],
        };
        assert!(matches!(
            cache.get_or_import(&fallback_ctx, ClientBufferId(1), &zero_size),
            Err(GpuError::InvalidDimensions {
                width: 0,
                height: 16
            })
        ));

        // Empty planes.
        let empty_planes = ClientDmabufDesc {
            width: 16,
            height: 16,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[],
        };
        assert!(matches!(
            cache.get_or_import(&fallback_ctx, ClientBufferId(2), &empty_planes),
            Err(GpuError::DmabufImport(_))
        ));

        // Too many planes (> 4).
        let five_planes = [valid_plane; 5];
        let too_many_planes = ClientDmabufDesc {
            width: 16,
            height: 16,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &five_planes,
        };
        assert!(matches!(
            cache.get_or_import(&fallback_ctx, ClientBufferId(3), &too_many_planes),
            Err(GpuError::DmabufImport(_))
        ));

        // Unsupported FourCC.
        let bad_fourcc = ClientDmabufDesc {
            width: 16,
            height: 16,
            fourcc: u32::from_le_bytes(*b"NV12"),
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[valid_plane],
        };
        assert!(matches!(
            cache.get_or_import(&fallback_ctx, ClientBufferId(4), &bad_fourcc),
            Err(GpuError::DmabufImport(_))
        ));

        // Zero stride.
        let zero_stride_plane = DmabufPlaneDesc {
            fd: memfd.as_fd(),
            offset: 0,
            stride: 0,
        };
        let zero_stride = ClientDmabufDesc {
            width: 16,
            height: 16,
            fourcc: DRM_FORMAT_ABGR8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[zero_stride_plane],
        };
        assert!(matches!(
            cache.get_or_import(&fallback_ctx, ClientBufferId(5), &zero_stride),
            Err(GpuError::DmabufImport(_))
        ));

        // Stride smaller than width * bpp for linear modifier.
        let small_stride_plane = DmabufPlaneDesc {
            fd: memfd.as_fd(),
            offset: 0,
            stride: 32,
        };
        let small_stride = ClientDmabufDesc {
            width: 16,
            height: 16,
            fourcc: DRM_FORMAT_ABGR8888,
            modifier: DRM_FORMAT_MOD_INVALID,
            planes: &[small_stride_plane],
        };
        assert!(matches!(
            cache.get_or_import(&fallback_ctx, ClientBufferId(6), &small_stride),
            Err(GpuError::DmabufImport(_))
        ));

        // Valid descriptor against unsupported driver (headless fallback).
        let valid_desc = ClientDmabufDesc {
            width: 16,
            height: 16,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[valid_plane],
        };
        assert!(matches!(
            cache.get_or_import(&fallback_ctx, ClientBufferId(7), &valid_desc),
            Err(GpuError::DmabufImport(_))
        ));
        assert!(cache.is_empty());
        assert!(!cache.evict(ClientBufferId(7)));

        // GPU_LOST returns DeviceLost before touching validation/import.
        fallback_ctx.mark_lost();
        assert!(matches!(
            cache.get_or_import(&fallback_ctx, ClientBufferId(8), &valid_desc),
            Err(GpuError::DeviceLost)
        ));
    }

    /// Samples an [`ImportedClientTexture`] through a minimal WGSL fullscreen-triangle shader into
    /// an offscreen `Rgba8Unorm` target, bracketed by `record_foreign_queue_acquire` and
    /// `record_foreign_queue_release` (with duplicate texture entries to exercise deduplication),
    /// and returns the tightly packed RGBA8 pixels.
    fn sample_imported_texture_via_shader(
        ctx: &VulkanHostContext,
        imported: &ImportedClientTexture,
    ) -> (Vec<u8>, bool, bool) {
        let width = imported.width();
        let height = imported.height();
        let device = ctx.device();

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-test-sample-imported"),
            source: wgpu::ShaderSource::Wgsl(
                r"
@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let p = positions[idx];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(src_tex, src_sampler, in.uv);
}
"
                .into(),
            ),
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kylver-test-sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-test-bgl"),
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

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-test-bg"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(imported.view()),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kylver-test-pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-test-pipe"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm,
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

        let dst = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-dst"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let dst_view = dst.create_view(&wgpu::TextureViewDescriptor::default());

        let acquire_cmd = encode_foreign_queue_acquire(ctx, &[imported, imported]);
        let acquired = acquire_cmd.is_some();

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-sample-enc"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("kylver-test-sample-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &dst_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
        }
        let scene_cmd = encoder.finish();

        let release_cmd = encode_foreign_queue_release(ctx, &[imported, imported]);
        let released = release_cmd.is_some();

        let mut batch = Vec::with_capacity(3);
        if let Some(cmd) = acquire_cmd {
            batch.push(cmd);
        }
        batch.push(scene_cmd);
        if let Some(cmd) = release_cmd {
            batch.push(cmd);
        }
        let sub = ctx.queue().submit(batch);
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: None,
            })
            .expect("poll shader sample submission");

        let pixels = readback_texture_bytes(ctx, &dst, width, height);
        (pixels, acquired, released)
    }

    #[test]
    fn foreign_queue_barrier_descriptors_and_noop_behavior() {
        let fake_image = vk::Image::null();
        let qf = 3_u32;

        let acquire = foreign_queue_acquire_barrier(fake_image, qf);
        assert_eq!(acquire.src_queue_family_index, vk::QUEUE_FAMILY_FOREIGN_EXT);
        assert_eq!(acquire.dst_queue_family_index, qf);
        assert_eq!(acquire.old_layout, vk::ImageLayout::GENERAL);
        assert_eq!(
            acquire.new_layout,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        );
        assert_eq!(acquire.src_access_mask, vk::AccessFlags::empty());
        assert_eq!(acquire.dst_access_mask, vk::AccessFlags::SHADER_READ);

        let release = foreign_queue_release_barrier(fake_image, qf);
        assert_eq!(release.src_queue_family_index, qf);
        assert_eq!(release.dst_queue_family_index, vk::QUEUE_FAMILY_FOREIGN_EXT);
        assert_eq!(
            release.old_layout,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        );
        assert_eq!(release.new_layout, vk::ImageLayout::GENERAL);
        assert_eq!(release.src_access_mask, vk::AccessFlags::SHADER_READ);
        assert_eq!(release.dst_access_mask, vk::AccessFlags::empty());

        // Fallback to VK_QUEUE_FAMILY_EXTERNAL (Vulkan 1.1+ without VK_EXT_queue_family_foreign).
        let ext_acq =
            build_external_queue_acquire_barrier(fake_image, vk::QUEUE_FAMILY_EXTERNAL, qf);
        assert_eq!(ext_acq.src_queue_family_index, vk::QUEUE_FAMILY_EXTERNAL);
        assert_eq!(ext_acq.dst_queue_family_index, qf);
        let ext_rel =
            build_external_queue_release_barrier(fake_image, vk::QUEUE_FAMILY_EXTERNAL, qf);
        assert_eq!(ext_rel.src_queue_family_index, qf);
        assert_eq!(ext_rel.dst_queue_family_index, vk::QUEUE_FAMILY_EXTERNAL);

        // Fallback to VK_QUEUE_FAMILY_IGNORED must set BOTH src and dst to QUEUE_FAMILY_IGNORED.
        let ign_acq =
            build_external_queue_acquire_barrier(fake_image, vk::QUEUE_FAMILY_IGNORED, qf);
        assert_eq!(ign_acq.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
        assert_eq!(ign_acq.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
        let ign_rel =
            build_external_queue_release_barrier(fake_image, vk::QUEUE_FAMILY_IGNORED, qf);
        assert_eq!(ign_rel.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
        assert_eq!(ign_rel.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);

        // On headless fallback (or for non-DMA-BUF textures), recording helpers must be clean no-ops.
        let fallback_ctx =
            VulkanHostContext::new_headless_fallback().expect("init headless fallback ctx");
        let mut shm = ShmTextureCache::new();
        let tex = shm
            .upload_full(
                &fallback_ctx,
                ClientBufferId(1),
                2,
                2,
                8,
                ShmPixelFormat::Abgr8888,
                &[0xFF; 16],
            )
            .expect("upload shm");
        let mut encoder =
            fallback_ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("foreign-queue-noop"),
                });
        assert!(!record_foreign_queue_acquire(
            &fallback_ctx,
            &mut encoder,
            &[tex]
        ));
        assert!(!record_foreign_queue_release(
            &fallback_ctx,
            &mut encoder,
            &[tex]
        ));
        let _ = fallback_ctx.queue().submit(Some(encoder.finish()));
    }

    /// Creates a synthetic test `ImportedClientTexture` wrapping a real Vulkan `wgpu::Texture` and
    /// exposing its live `vk::Image` handle so `llvmpipe` CI can exercise `CommandEncoder::as_hal_mut`
    /// and batched barrier recording/deduplication end-to-end.
    #[expect(
        unsafe_code,
        reason = "extracting a real non-owning vk::Image handle from a wgpu::Texture for live Vulkan barrier testing requires unsafe as_hal and raw_handle"
    )]
    pub(crate) fn make_live_vulkan_test_dmabuf_tex(
        ctx: &VulkanHostContext,
        generation: u64,
    ) -> ImportedClientTexture {
        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-vk-barrier-tex"),
            size: wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // Initialize texture contents so its layout starts in a valid Vulkan state on llvmpipe.
        ctx.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &[0x80_u8; 4 * 4 * 4],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(16),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
        );

        // SAFETY: `texture` was created on `ctx.device()` and stays alive inside the returned
        // `ImportedClientTexture`; we never manually destroy the HAL texture.
        let hal_tex_guard = unsafe { texture.as_hal::<wgpu_hal::api::Vulkan>() };
        let raw_image = hal_tex_guard.as_ref().map(|hal_tex| {
            // SAFETY: `hal_tex` belongs to the live `texture`; we never manually destroy the
            // returned `vk::Image`.
            unsafe { hal_tex.raw_handle() }
        });
        drop(hal_tex_guard);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        ImportedClientTexture {
            view,
            texture,
            width: 4,
            height: 4,
            format: fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("ABGR8888 format"),
            is_dmabuf: true,
            raw_image,
            generation,
            upload_revision: 1,
        }
    }

    #[test]
    #[expect(
        unsafe_code,
        reason = "verifying wgpu CommandEncoder::as_hal_mut opens a non-null vk::CommandBuffer on a fresh encoder requires unsafe as_hal_mut and raw_handle"
    )]
    fn foreign_queue_barriers_record_on_fresh_vulkan_encoder_and_deduplicate() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        if ctx.interop().is_none() {
            return;
        }

        // Verify a brand-new wgpu::CommandEncoder yields a live non-null vk::CommandBuffer via
        // `as_hal_mut` without needing any prior wgpu commands.
        let mut fresh_encoder =
            ctx.device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("fresh-encoder-check"),
                });
        let check_non_null = |hal_enc: Option<&mut wgpu_hal::vulkan::CommandEncoder>| -> bool {
            let Some(hal_enc) = hal_enc else {
                return false;
            };
            // SAFETY: `hal_enc` is open in recording state via `wgpu-core`'s `as_hal_mut`.
            let cmd_buf = unsafe { hal_enc.raw_handle() };
            cmd_buf != vk::CommandBuffer::null()
        };
        // SAFETY: `fresh_encoder` is open for recording on `ctx.device()`.
        let opened_non_null =
            unsafe { fresh_encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(check_non_null) };
        assert!(
            opened_non_null,
            "CommandEncoder::as_hal_mut must open a valid non-null vk::CommandBuffer on a fresh encoder"
        );
        let _ = ctx.queue().submit(Some(fresh_encoder.finish()));

        // Create two real Vulkan textures, verify duplicate deduplication, and record live
        // acquire + release barriers on a fresh Vulkan CommandEncoder.
        let tex_a = make_live_vulkan_test_dmabuf_tex(&ctx, 1);
        let tex_b = make_live_vulkan_test_dmabuf_tex(&ctx, 2);
        let img_a = tex_a.raw_image().expect("real vk::Image A");
        let img_b = tex_b.raw_image().expect("real vk::Image B");
        assert_ne!(img_a, vk::Image::null());
        assert_ne!(img_b, vk::Image::null());
        assert_ne!(img_a, img_b);

        let deduped = collect_unique_dmabuf_images(&[&tex_a, &tex_a, &tex_b, &tex_a]);
        assert_eq!(
            deduped,
            vec![img_a, img_b],
            "collect_unique_dmabuf_images must deduplicate repeated textures while preserving order"
        );

        // On non-external test textures when hardware supports DMA-BUF export, skip submitting
        // foreign-queue barriers on non-external images (the loopback test covers real external
        // DMA-BUF images); on software Vulkan (`llvmpipe`), `QUEUE_FAMILY_IGNORED` barriers are
        // valid on regular images and execute live!
        if !ctx.supports_dmabuf_export() {
            let (sampled, acquired, released) = sample_imported_texture_via_shader(&ctx, &tex_a);
            assert!(acquired, "acquire barrier must record on live Vulkan");
            assert!(released, "release barrier must record on live Vulkan");
            assert_eq!(
                sampled,
                vec![0x80_u8; 4 * 4 * 4],
                "WGSL pass bracketed by acquire/release barriers must sample exact pixels"
            );

            let mut encoder =
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("live-barrier-dedup"),
                    });
            assert!(record_foreign_queue_acquire(
                &ctx,
                &mut encoder,
                &[&tex_a, &tex_a, &tex_b]
            ));
            assert!(record_foreign_queue_release(
                &ctx,
                &mut encoder,
                &[&tex_a, &tex_a, &tex_b]
            ));
            let sub = ctx.queue().submit(Some(encoder.finish()));
            ctx.device()
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(sub),
                    timeout: None,
                })
                .expect("poll live barrier submission");
        }

        // GPU_LOST must immediately short-circuit both acquire and release barriers.
        ctx.mark_lost();
        let mut lost_encoder =
            ctx.device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("lost-barrier-noop"),
                });
        assert!(!record_foreign_queue_acquire(
            &ctx,
            &mut lost_encoder,
            &[&tex_a]
        ));
        assert!(!record_foreign_queue_release(
            &ctx,
            &mut lost_encoder,
            &[&tex_a]
        ));
    }

    #[test]
    fn validate_drm_modifier_props_checks_support_sampleable_plane_count_and_disjoint() {
        let tiled_mod = 0x0100_0000_0000_0001_u64;
        let non_sampleable_mod = 0x0100_0000_0000_0002_u64;
        let disjoint_mod = 0x0100_0000_0000_0003_u64;

        let props = [
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(DRM_FORMAT_MOD_LINEAR)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::SAMPLED_IMAGE),
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(tiled_mod)
                .drm_format_modifier_plane_count(2)
                .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::SAMPLED_IMAGE),
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(non_sampleable_mod)
                .drm_format_modifier_plane_count(1)
                .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::COLOR_ATTACHMENT),
            vk::DrmFormatModifierPropertiesEXT::default()
                .drm_format_modifier(disjoint_mod)
                .drm_format_modifier_plane_count(2)
                .drm_format_modifier_tiling_features(
                    vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::DISJOINT,
                ),
        ];

        // Valid linear single-plane.
        assert!(validate_drm_modifier_props(DRM_FORMAT_MOD_LINEAR, 1, false, &props).is_ok());

        // Unsupported modifier rejected.
        assert!(matches!(
            validate_drm_modifier_props(0xDEAD_BEEF, 1, false, &props),
            Err(GpuError::DmabufImport(_))
        ));

        // Non-sampleable modifier rejected.
        assert!(matches!(
            validate_drm_modifier_props(non_sampleable_mod, 1, false, &props),
            Err(GpuError::DmabufImport(_))
        ));

        // Plane count mismatch rejected (driver expects 2, client passes 1 or 3).
        assert!(matches!(
            validate_drm_modifier_props(tiled_mod, 1, false, &props),
            Err(GpuError::DmabufImport(_))
        ));
        assert!(matches!(
            validate_drm_modifier_props(tiled_mod, 3, false, &props),
            Err(GpuError::DmabufImport(_))
        ));

        // Non-disjoint 2-plane tiled succeeds, while disjoint without DISJOINT bit fails.
        assert!(validate_drm_modifier_props(tiled_mod, 2, false, &props).is_ok());
        assert!(matches!(
            validate_drm_modifier_props(tiled_mod, 2, true, &props),
            Err(GpuError::DmabufImport(_))
        ));

        // Disjoint 2-plane with DISJOINT feature bit succeeds.
        assert!(validate_drm_modifier_props(disjoint_mod, 2, true, &props).is_ok());
    }

    #[test]
    fn shm_and_dmabuf_reject_overflow_and_max_texture_dimension_exceeded() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let max_dim = ctx.device().limits().max_texture_dimension_2d;

        let mut shm = ShmTextureCache::new();
        let buf_id = ClientBufferId(500);

        // Dimensions exceeding `max_texture_dimension_2d` must return `InvalidDimensions`, never
        // panic inside `wgpu::Device::create_texture`.
        assert!(matches!(
            shm.upload_full(
                &ctx,
                buf_id,
                max_dim + 1,
                1,
                (max_dim + 1).saturating_mul(4),
                ShmPixelFormat::Abgr8888,
                &[],
            ),
            Err(GpuError::InvalidDimensions { width, height: 1 }) if width == max_dim + 1
        ));
        assert!(matches!(
            shm.upload_full(
                &ctx,
                buf_id,
                1,
                max_dim + 1,
                4,
                ShmPixelFormat::Abgr8888,
                &[],
            ),
            Err(GpuError::InvalidDimensions { width: 1, height }) if height == max_dim + 1
        ));
        assert!(matches!(
            shm.upload_full(
                &ctx,
                buf_id,
                u32::MAX,
                1,
                u32::MAX,
                ShmPixelFormat::Abgr8888,
                &[],
            ),
            Err(GpuError::InvalidDimensions {
                width: u32::MAX,
                height: 1
            })
        ));

        // Integer overflow / huge stride with valid dimensions must return `Err(DmabufImport)`
        // cleanly without panicking.
        assert!(matches!(
            shm.upload_full(
                &ctx,
                buf_id,
                1,
                max_dim,
                u32::MAX,
                ShmPixelFormat::Abgr8888,
                &[0; 16],
            ),
            Err(GpuError::DmabufImport(_))
        ));
        assert!(matches!(
            shm.upload_damage(
                &ctx,
                buf_id,
                2,
                2,
                u32::MAX,
                ShmPixelFormat::Abgr8888,
                &[0; 16],
                &[(0, 0, u32::MAX, u32::MAX)],
            ),
            Err(GpuError::DmabufImport(_))
        ));

        // DmabufImportCache must also enforce `max_texture_dimension_2d`.
        let memfd =
            rustix::fs::memfd_create(c"kylver-maxdim-dmabuf", rustix::fs::MemfdFlags::CLOEXEC)
                .expect("create memfd");
        let plane = DmabufPlaneDesc {
            fd: memfd.as_fd(),
            offset: 0,
            stride: (max_dim + 1).saturating_mul(4),
        };
        let oversized = ClientDmabufDesc {
            width: max_dim + 1,
            height: 16,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[plane],
        };
        let mut dmabuf_cache = DmabufImportCache::new();
        assert!(matches!(
            dmabuf_cache.get_or_import(&ctx, ClientBufferId(501), &oversized),
            Err(GpuError::InvalidDimensions { width, height: 16 }) if width == max_dim + 1
        ));
    }

    #[test]
    fn dmabuf_loopback_export_and_import_preserves_pixels_when_supported() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        if !ctx.supports_dmabuf_export() {
            return;
        }

        let width = 32_u32;
        let height = 16_u32;

        // Verify a non-DMA-BUF FD (regular memfd) is rejected cleanly by Vulkan without leaking
        // the FD or panicking when hardware DMA-BUF import is active.
        let mut cache = DmabufImportCache::new();
        let non_dmabuf_fd =
            rustix::fs::memfd_create(c"kylver-not-a-dmabuf", rustix::fs::MemfdFlags::CLOEXEC)
                .expect("create memfd");
        let bogus_plane = DmabufPlaneDesc {
            fd: non_dmabuf_fd.as_fd(),
            offset: 0,
            stride: width * 4,
        };
        let bogus_desc = ClientDmabufDesc {
            width,
            height,
            fourcc: DRM_FORMAT_ABGR8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &[bogus_plane],
        };
        assert!(matches!(
            cache.get_or_import(&ctx, ClientBufferId(76), &bogus_desc),
            Err(GpuError::DmabufImport(_))
        ));
        assert!(cache.is_empty());

        let target = DmabufPanelTarget::new(&ctx, width, height).expect("create DmabufPanelTarget");

        // Render a deterministic solid color into the exported DMA-BUF target.
        let mut clear_encoder =
            ctx.device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("dmabuf-loopback-clear"),
                });
        {
            let _pass = clear_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("dmabuf-loopback-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target.view(),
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
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
        }
        let sub = ctx.queue().submit(Some(clear_encoder.finish()));
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: None,
            })
            .expect("wait for clear submission");

        let exported = target.export_dmabuf().expect("export DMA-BUF");
        let plane = DmabufPlaneDesc {
            fd: exported.as_fd(),
            offset: exported.offset,
            stride: exported.stride,
        };
        let desc = ClientDmabufDesc {
            width: exported.width,
            height: exported.height,
            fourcc: exported.fourcc,
            modifier: exported.modifier,
            planes: &[plane],
        };

        let buf_id = ClientBufferId(77);
        let gen_1 = {
            let imported = cache
                .get_or_import(&ctx, buf_id, &desc)
                .expect("loopback import DMA-BUF");
            assert_eq!(imported.width(), width);
            assert_eq!(imported.height(), height);
            assert!(imported.is_dmabuf());
            assert!(imported.raw_image().is_some());
            assert_eq!(imported.format().fourcc, exported.fourcc);
            assert_eq!(
                imported.texture().usage(),
                wgpu::TextureUsages::TEXTURE_BINDING
            );

            // Sample the imported DMA-BUF texture through a WGSL shader pass bracketed by live
            // acquire/release queue ownership barriers and verify exact sampled pixels.
            let (pixels, acquired, released) = sample_imported_texture_via_shader(&ctx, imported);
            assert!(acquired, "acquire barrier must record on hardware Vulkan");
            assert!(released, "release barrier must record on hardware Vulkan");
            assert_eq!(pixels.len(), (width * height * 4) as usize);
            // Allow ±1 LSB tolerance for 8-bit UNORM rounding of (0.25, 0.50, 0.75, 1.0).
            for px in pixels.as_chunks::<4>().0 {
                assert!(px[0].abs_diff(64) <= 1, "unexpected R={}", px[0]);
                assert!(px[1].abs_diff(128) <= 1, "unexpected G={}", px[1]);
                assert!(px[2].abs_diff(191) <= 1, "unexpected B={}", px[2]);
                assert_eq!(px[3], 255, "unexpected A={}", px[3]);
            }
            imported.generation()
        };

        // Second lookup for the same ClientBufferId hits the cache without re-importing.
        let gen_2 = cache
            .get_or_import(&ctx, buf_id, &desc)
            .expect("cached DMA-BUF hit")
            .generation();
        assert_eq!(gen_2, gen_1);
        assert_eq!(cache.len(), 1);
        assert!(cache.evict(buf_id));
        assert!(cache.is_empty());
    }

    #[test]
    fn planes_are_disjoint_distinguishes_same_and_distinct_objects() {
        let fd_a = rustix::fs::memfd_create(c"kylver-disjoint-a", rustix::fs::MemfdFlags::CLOEXEC)
            .expect("create memfd a");
        let fd_a_dup = rustix::io::fcntl_dupfd_cloexec(&fd_a, 0).expect("dup memfd a");
        let fd_b = rustix::fs::memfd_create(c"kylver-disjoint-b", rustix::fs::MemfdFlags::CLOEXEC)
            .expect("create memfd b");

        let single = [DmabufPlaneDesc {
            fd: fd_a.as_fd(),
            offset: 0,
            stride: 64,
        }];
        assert!(!planes_are_disjoint(&single).expect("single plane"));

        let same_object = [
            DmabufPlaneDesc {
                fd: fd_a.as_fd(),
                offset: 0,
                stride: 64,
            },
            DmabufPlaneDesc {
                fd: fd_a_dup.as_fd(),
                offset: 4096,
                stride: 64,
            },
        ];
        assert!(
            !planes_are_disjoint(&same_object).expect("dup fd refers to same inode"),
            "duplicated FD for the same kernel buffer must not be classified as disjoint"
        );

        let distinct_objects = [
            DmabufPlaneDesc {
                fd: fd_a.as_fd(),
                offset: 0,
                stride: 64,
            },
            DmabufPlaneDesc {
                fd: fd_b.as_fd(),
                offset: 0,
                stride: 64,
            },
        ];
        assert!(
            planes_are_disjoint(&distinct_objects).expect("distinct memfds"),
            "distinct kernel buffers must be classified as disjoint"
        );
    }

    #[test]
    fn single_pixel_cache_get_or_create_with_evicted_reports_displaced_color() {
        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        let mut cache = SinglePixelTextureCache::with_capacity(2);

        let (_, evicted_0) = cache
            .get_or_create_with_evicted(&ctx, [1, 2, 3, 255])
            .expect("insert color 0");
        assert_eq!(evicted_0, None);
        let (_, evicted_1) = cache
            .get_or_create_with_evicted(&ctx, [4, 5, 6, 255])
            .expect("insert color 1");
        assert_eq!(evicted_1, None);
        // Cache hit must not evict.
        let (_, evicted_hit) = cache
            .get_or_create_with_evicted(&ctx, [1, 2, 3, 255])
            .expect("hit color 0");
        assert_eq!(evicted_hit, None);
        // Third distinct color must displace oldest `[1, 2, 3, 255]`.
        let (_, evicted_2) = cache
            .get_or_create_with_evicted(&ctx, [7, 8, 9, 255])
            .expect("insert color 2");
        assert_eq!(evicted_2, Some([1, 2, 3, 255]));
        assert_eq!(cache.len(), 2);
        assert!(cache.get([1, 2, 3, 255]).is_none());
        assert!(cache.get([7, 8, 9, 255]).is_some());
    }
}
