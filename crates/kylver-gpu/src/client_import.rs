// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};
use std::sync::Arc;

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

#[cfg(test)]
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

pub const MAX_DMABUF_PLANES: usize = 4;

pub const DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClientBufferId(pub u64);

impl fmt::Display for ClientBufferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "buffer#{}", self.0)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DmabufPlaneDesc<'a> {
    pub fd: BorrowedFd<'a>,
    pub offset: u32,
    pub stride: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct ClientDmabufDesc<'a> {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: &'a [DmabufPlaneDesc<'a>],
}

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
    #[must_use]
    pub const fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub const fn format(&self) -> ClientFormatInfo {
        self.format
    }

    #[must_use]
    pub const fn is_dmabuf(&self) -> bool {
        self.is_dmabuf
    }

    #[must_use]
    pub const fn raw_image(&self) -> Option<vk::Image> {
        self.raw_image
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub const fn upload_revision(&self) -> u64 {
        self.upload_revision
    }
}

#[derive(Debug)]
pub struct DmabufImportCache {
    entries: HashMap<ClientBufferId, Arc<ImportedClientTexture>>,
    foreign_staging: HashMap<u64, Arc<ImportedClientTexture>>,
    next_generation: u64,
}

impl Default for DmabufImportCache {
    fn default() -> Self {
        Self::new()
    }
}

impl DmabufImportCache {
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            foreign_staging: HashMap::new(),
            next_generation: 1,
        }
    }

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
            Entry::Occupied(entry) => Ok(&**entry.into_mut()),
            Entry::Vacant(slot) => {
                let max_dim = ctx.device().limits().max_texture_dimension_2d;
                let format_info = validate_dmabuf_desc(desc, max_dim)?;
                let imported = import_dmabuf_texture(ctx, desc, format_info, self.next_generation)?;
                self.next_generation = self.next_generation.wrapping_add(1).max(1);
                Ok(&**slot.insert(Arc::new(imported)))
            }
        }
    }

    pub fn bind_foreign_staging(
        &mut self,
        ctx: &VulkanHostContext,
        (id, staging_gen_key): (ClientBufferId, u64),
        desc: &ClientDmabufDesc<'_>,
    ) -> Result<&ImportedClientTexture, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let tex = match self.foreign_staging.entry(staging_gen_key) {
            Entry::Occupied(entry) => Arc::clone(entry.get()),
            Entry::Vacant(slot) => {
                let max_dim = ctx.device().limits().max_texture_dimension_2d;
                let format_info = validate_dmabuf_desc(desc, max_dim)?;
                let imported = import_dmabuf_texture(ctx, desc, format_info, self.next_generation)?;
                self.next_generation = self.next_generation.wrapping_add(1).max(1);
                Arc::clone(slot.insert(Arc::new(imported)))
            }
        };
        let entry = self.entries.entry(id).insert_entry(tex);
        Ok(&**entry.into_mut())
    }

    pub fn evict_foreign_staging(&mut self, staging_gen_keys: &[u64]) -> usize {
        let mut evicted = 0;
        for key in staging_gen_keys {
            if let Some(removed) = self.foreign_staging.remove(key) {
                self.entries.retain(|_, tex| !Arc::ptr_eq(tex, &removed));
                evicted += 1;
            }
        }
        evicted
    }

    #[must_use]
    pub fn get(&self, id: ClientBufferId) -> Option<&ImportedClientTexture> {
        self.entries.get(&id).map(Arc::as_ref)
    }

    #[must_use]
    pub fn contains(&self, id: ClientBufferId) -> bool {
        self.entries.contains_key(&id)
    }

    pub fn evict(&mut self, id: ClientBufferId) -> bool {
        self.entries.remove(&id).is_some()
    }

    pub fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(ClientBufferId, &ImportedClientTexture) -> bool,
    {
        self.entries.retain(|&id, tex| predicate(id, tex.as_ref()));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.foreign_staging.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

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
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_generation: 1,
        }
    }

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

    #[must_use]
    pub fn get(&self, id: ClientBufferId) -> Option<&ImportedClientTexture> {
        self.entries.get(&id)
    }

    #[must_use]
    pub fn contains(&self, id: ClientBufferId) -> bool {
        self.entries.contains_key(&id)
    }

    pub fn evict(&mut self, id: ClientBufferId) -> bool {
        self.entries.remove(&id).is_some()
    }

    pub fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(ClientBufferId, &ImportedClientTexture) -> bool,
    {
        self.entries.retain(|&id, tex| predicate(id, tex));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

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
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY)
    }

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

    #[must_use]
    pub const fn rgba8_from_wp_u32(r: u32, g: u32, b: u32, a: u32) -> [u8; 4] {
        [
            quantize_u32_to_u8(r),
            quantize_u32_to_u8(g),
            quantize_u32_to_u8(b),
            quantize_u32_to_u8(a),
        ]
    }

    pub fn get_or_create(
        &mut self,
        ctx: &VulkanHostContext,
        rgba: [u8; 4],
    ) -> Result<&ImportedClientTexture, GpuError> {
        self.get_or_create_with_evicted(ctx, rgba)
            .map(|(tex, _evicted)| tex)
    }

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

    #[must_use]
    pub fn get(&self, rgba: [u8; 4]) -> Option<&ImportedClientTexture> {
        self.entries.get(&rgba)
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.max_entries
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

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

const fn quantize_u32_to_u8(value: u32) -> u8 {
    let numerator = (value as u64) * 255 + ((u32::MAX as u64) / 2);
    (numerator / (u32::MAX as u64)) as u8
}

#[cfg(test)]
pub(crate) mod tests;
