// SPDX-License-Identifier: MIT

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

mod barriers;
mod dmabuf;
mod shm;

pub(crate) use barriers::{
    build_external_queue_acquire_barrier, build_external_queue_release_barrier,
    collect_unique_dmabuf_images,
};
pub use barriers::{
    encode_foreign_queue_acquire, encode_foreign_queue_release, foreign_queue_acquire_barrier,
    foreign_queue_release_barrier, record_foreign_queue_acquire, record_foreign_queue_release,
};
use dmabuf::import_dmabuf_texture;
#[cfg(test)]
use dmabuf::{planes_are_disjoint, validate_drm_modifier_props};
use shm::ShmUpload;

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
        let upload = ShmUpload::new((width, height), stride, format, pixels);
        let (entry, _recreated) = self.prepare_upload(ctx, id, &upload)?;
        upload.write_full(ctx.queue(), entry);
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
        let upload = ShmUpload::new((width, height), stride, format, pixels);
        let (entry, recreated) = self.prepare_upload(ctx, id, &upload)?;
        if recreated {
            upload.write_full(ctx.queue(), entry);
        } else {
            upload.write_damage(ctx, entry, damage);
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

fn validate_dimensions(width: u32, height: u32, max_dim: u32) -> Result<(), GpuError> {
    let empty = width == 0 || height == 0;
    if empty || exceeds_limit(width, height, max_dim) {
        return Err(GpuError::InvalidDimensions { width, height });
    }
    Ok(())
}
fn exceeds_limit(width: u32, height: u32, max_dim: u32) -> bool {
    width > max_dim || height > max_dim
}

/// Validates a [`ClientDmabufDesc`] purely on the CPU before touching Vulkan.
fn validate_dmabuf_desc(
    desc: &ClientDmabufDesc<'_>,
    max_texture_dimension_2d: u32,
) -> Result<ClientFormatInfo, GpuError> {
    validate_dimensions(desc.width, desc.height, max_texture_dimension_2d)?;

    let format_info = fourcc_to_client_format(desc.fourcc).ok_or_else(|| {
        GpuError::DmabufImport(format!(
            "unsupported DRM FourCC {:#010x} ({:?})",
            desc.fourcc,
            desc.fourcc.to_le_bytes()
        ))
    })?;

    validate_planes(desc, format_info.bytes_per_pixel)?;
    Ok(format_info)
}
fn validate_planes(desc: &ClientDmabufDesc<'_>, bytes_per_pixel: u32) -> Result<(), GpuError> {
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
        .checked_mul(bytes_per_pixel)
        .ok_or_else(|| GpuError::DmabufImport("DMA-BUF row byte size overflow".to_owned()))?;
    let check_stride =
        desc.modifier == DRM_FORMAT_MOD_LINEAR || desc.modifier == DRM_FORMAT_MOD_INVALID;
    if check_stride && desc.planes[0].stride < min_row_bytes {
        return Err(GpuError::DmabufImport(format!(
            "DMA-BUF plane 0 stride {} is smaller than width * bpp ({min_row_bytes})",
            desc.planes[0].stride
        )));
    }

    Ok(())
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

#[cfg(test)]
pub(crate) mod tests;
