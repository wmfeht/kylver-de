// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::fmt;

use crate::{GpuError, VulkanHostContext};

pub const ICC_CACHE_CAPACITY: usize = 16;
pub const ICC_LUT_3D_SIZE: u32 = 33;
pub const ICC_TRC_TABLE_LEN: u32 = 1024;
const DUMMY_TEXEL_RGBA16F: [u8; 8] = [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3c];
const RGBA16F_BYTES_PER_TEXEL: usize = 8;
const NORMAL_F32_BASE: u32 = 0x1000_0000;
const NORMAL_F32_MASK: u32 = 0x0FFF_FFFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IccUniformKey(pub [u32; 4]);

impl IccUniformKey {
    #[must_use]
    pub fn from_digest(digest: [u8; 32]) -> Self {
        let mut words = [0_u32; 4];
        for (i, slot) in words.iter_mut().enumerate() {
            let chunk = u32::from_le_bytes([
                digest[i * 4],
                digest[i * 4 + 1],
                digest[i * 4 + 2],
                digest[i * 4 + 3],
            ]);
            // Encode 28 bits per lane in normal positive f32 range [2^-95, 2^-64)
            // so bit patterns round-trip losslessly and never form NaN/Inf/subnormal/-0.0.
            *slot = NORMAL_F32_BASE | (chunk & NORMAL_F32_MASK);
        }
        Self(words)
    }

    #[must_use]
    pub fn to_f32_params(self) -> [f32; 4] {
        self.0.map(f32::from_bits)
    }

    #[must_use]
    pub fn from_f32_params(params: [f32; 4]) -> Self {
        Self(params.map(f32::to_bits))
    }
}

#[derive(Debug, Clone, Copy)]
pub enum IccProfilePayload<'a> {
    MatrixTrc {
        trc_len: u32,
        trc_rgba16f_bytes: &'a [u8],
    },
    Lut3d {
        lut_size: u32,
        lut_rgba16f_bytes: &'a [u8],
    },
}

#[derive(Debug, Clone, Copy)]
pub struct IccProfileUpload<'a> {
    pub digest: [u8; 32],
    pub payload: IccProfilePayload<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IccCacheStats {
    pub len: usize,
    pub capacity: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

struct CachedIccEntry {
    digest: [u8; 32],
    uniform_key: IccUniformKey,
    _lut_3d_tex: Option<wgpu::Texture>,
    _trc_1d_tex: Option<wgpu::Texture>,
    bind_group: wgpu::BindGroup,
    last_used_tick: u64,
}

struct TextureUploadSpec<'a> {
    extent: wgpu::Extent3d,
    dimension: wgpu::TextureDimension,
    bytes: &'a [u8],
    bytes_per_row: u32,
    rows_per_image: u32,
    label: &'static str,
}

#[derive(Clone, Copy)]
pub(super) struct IccBindTarget<'a> {
    pub(super) layout: &'a wgpu::BindGroupLayout,
    pub(super) sampler: &'a wgpu::Sampler,
}

pub(super) struct IccTextureCache {
    _dummy_lut_3d_tex: wgpu::Texture,
    dummy_lut_3d_view: wgpu::TextureView,
    _dummy_trc_1d_tex: wgpu::Texture,
    dummy_trc_1d_view: wgpu::TextureView,
    dummy_bind_group: wgpu::BindGroup,
    entries: Vec<CachedIccEntry>,
    index_by_digest: HashMap<[u8; 32], usize>,
    digest_by_uniform_key: HashMap<IccUniformKey, [u8; 32]>,
    tick: u64,
    capacity: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl fmt::Debug for IccTextureCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IccTextureCache")
            .field("len", &self.entries.len())
            .field("capacity", &self.capacity)
            .field("hits", &self.hits)
            .field("misses", &self.misses)
            .field("evictions", &self.evictions)
            .finish()
    }
}

impl IccTextureCache {
    pub(super) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: IccBindTarget<'_>,
    ) -> Self {
        let dummy_lut_3d_tex = upload_rgba16f_texture(
            device,
            queue,
            texture_spec(
                wgpu::TextureDimension::D3,
                1,
                &DUMMY_TEXEL_RGBA16F,
                "kylver-icc-dummy-lut-3d",
            ),
        );
        let dummy_lut_3d_view =
            dummy_lut_3d_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_trc_1d_tex = upload_rgba16f_texture(
            device,
            queue,
            texture_spec(
                wgpu::TextureDimension::D2,
                1,
                &DUMMY_TEXEL_RGBA16F,
                "kylver-icc-dummy-trc-1d",
            ),
        );
        let dummy_trc_1d_view =
            dummy_trc_1d_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_bind_group =
            create_icc_bind_group(device, target, &dummy_lut_3d_view, &dummy_trc_1d_view);

        Self {
            _dummy_lut_3d_tex: dummy_lut_3d_tex,
            dummy_lut_3d_view,
            _dummy_trc_1d_tex: dummy_trc_1d_tex,
            dummy_trc_1d_view,
            dummy_bind_group,
            entries: Vec::with_capacity(ICC_CACHE_CAPACITY),
            index_by_digest: HashMap::with_capacity(ICC_CACHE_CAPACITY),
            digest_by_uniform_key: HashMap::with_capacity(ICC_CACHE_CAPACITY),
            tick: 0,
            capacity: ICC_CACHE_CAPACITY,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub(super) const fn dummy_bind_group(&self) -> &wgpu::BindGroup {
        &self.dummy_bind_group
    }

    pub(super) fn get_by_index(&self, idx: usize) -> Option<&wgpu::BindGroup> {
        self.entries.get(idx).map(|entry| &entry.bind_group)
    }

    pub(super) fn contains(&self, digest: [u8; 32]) -> bool {
        self.index_by_digest.contains_key(&digest)
    }

    pub(super) fn stats(&self) -> IccCacheStats {
        IccCacheStats {
            len: self.entries.len(),
            capacity: self.capacity,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.index_by_digest.clear();
        self.digest_by_uniform_key.clear();
    }

    pub(super) fn touch_by_uniform_key(&mut self, key: IccUniformKey) -> Option<usize> {
        let digest = *self.digest_by_uniform_key.get(&key)?;
        let idx = *self.index_by_digest.get(&digest)?;
        self.tick = self.tick.wrapping_add(1);
        self.entries[idx].last_used_tick = self.tick;
        Some(idx)
    }

    pub(super) fn upload(
        &mut self,
        ctx: &VulkanHostContext,
        target: IccBindTarget<'_>,
        upload: IccProfileUpload<'_>,
    ) -> Result<bool, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        validate_upload(upload.payload)?;
        if let Some(&idx) = self.index_by_digest.get(&upload.digest) {
            self.tick = self.tick.wrapping_add(1);
            self.entries[idx].last_used_tick = self.tick;
            self.hits = self.hits.saturating_add(1);
            return Ok(true);
        }

        self.misses = self.misses.saturating_add(1);
        if self.entries.len() >= self.capacity {
            self.evict_lru();
        }
        let entry = self.create_entry(ctx, target, upload);
        let idx = self.entries.len();
        let digest = entry.digest;
        let uniform_key = entry.uniform_key;
        self.entries.push(entry);
        self.index_by_digest.insert(digest, idx);
        self.digest_by_uniform_key.insert(uniform_key, digest);
        Ok(false)
    }

    fn evict_lru(&mut self) {
        let Some((victim_idx, _)) = self
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| entry.last_used_tick)
        else {
            return;
        };
        let removed = self.entries.swap_remove(victim_idx);
        self.index_by_digest.remove(&removed.digest);
        self.digest_by_uniform_key.remove(&removed.uniform_key);
        if let Some(moved) = self.entries.get(victim_idx) {
            self.index_by_digest.insert(moved.digest, victim_idx);
        }
        self.evictions = self.evictions.saturating_add(1);
    }

    fn create_entry(
        &mut self,
        ctx: &VulkanHostContext,
        target: IccBindTarget<'_>,
        upload: IccProfileUpload<'_>,
    ) -> CachedIccEntry {
        let device = ctx.device();
        let queue = ctx.queue();
        let (lut_3d_tex, trc_1d_tex, lut_view_owned, trc_view_owned) = match upload.payload {
            IccProfilePayload::MatrixTrc {
                trc_len,
                trc_rgba16f_bytes,
            } => {
                let tex = upload_rgba16f_texture(
                    device,
                    queue,
                    texture_spec(
                        wgpu::TextureDimension::D2,
                        trc_len,
                        trc_rgba16f_bytes,
                        "kylver-icc-trc-1d",
                    ),
                );
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                (None, Some(tex), None, Some(view))
            }
            IccProfilePayload::Lut3d {
                lut_size,
                lut_rgba16f_bytes,
            } => {
                let tex = upload_rgba16f_texture(
                    device,
                    queue,
                    texture_spec(
                        wgpu::TextureDimension::D3,
                        lut_size,
                        lut_rgba16f_bytes,
                        "kylver-icc-lut-3d",
                    ),
                );
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                (Some(tex), None, Some(view), None)
            }
        };
        let lut_view = lut_view_owned.as_ref().unwrap_or(&self.dummy_lut_3d_view);
        let trc_view = trc_view_owned.as_ref().unwrap_or(&self.dummy_trc_1d_view);
        let bind_group = create_icc_bind_group(device, target, lut_view, trc_view);
        self.tick = self.tick.wrapping_add(1);

        CachedIccEntry {
            digest: upload.digest,
            uniform_key: IccUniformKey::from_digest(upload.digest),
            _lut_3d_tex: lut_3d_tex,
            _trc_1d_tex: trc_1d_tex,
            bind_group,
            last_used_tick: self.tick,
        }
    }
}

fn validate_upload(payload: IccProfilePayload<'_>) -> Result<(), GpuError> {
    match payload {
        IccProfilePayload::MatrixTrc {
            trc_len,
            trc_rgba16f_bytes,
        } => {
            if trc_len == 0 {
                return Err(GpuError::ShaderCompile(
                    "ICC TRC table length must be non-zero".to_owned(),
                ));
            }
            let expected = (trc_len as usize)
                .checked_mul(RGBA16F_BYTES_PER_TEXEL)
                .ok_or_else(|| {
                    GpuError::ShaderCompile("ICC TRC byte size overflowed".to_owned())
                })?;
            if trc_rgba16f_bytes.len() != expected {
                return Err(GpuError::ShaderCompile(format!(
                    "ICC TRC byte length {} does not match expected {expected}",
                    trc_rgba16f_bytes.len()
                )));
            }
        }
        IccProfilePayload::Lut3d {
            lut_size,
            lut_rgba16f_bytes,
        } => {
            if lut_size == 0 {
                return Err(GpuError::ShaderCompile(
                    "ICC 3D LUT dimension must be non-zero".to_owned(),
                ));
            }
            let n = lut_size as usize;
            let expected = n
                .checked_mul(n)
                .and_then(|v| v.checked_mul(n))
                .and_then(|v| v.checked_mul(RGBA16F_BYTES_PER_TEXEL))
                .ok_or_else(|| {
                    GpuError::ShaderCompile("ICC 3D LUT byte size overflowed".to_owned())
                })?;
            if lut_rgba16f_bytes.len() != expected {
                return Err(GpuError::ShaderCompile(format!(
                    "ICC 3D LUT byte length {} does not match expected {expected}",
                    lut_rgba16f_bytes.len()
                )));
            }
        }
    }
    Ok(())
}

fn texture_spec<'a>(
    dimension: wgpu::TextureDimension,
    size: u32,
    bytes: &'a [u8],
    label: &'static str,
) -> TextureUploadSpec<'a> {
    let side = if dimension == wgpu::TextureDimension::D3 {
        size
    } else {
        1
    };
    TextureUploadSpec {
        extent: wgpu::Extent3d {
            width: size,
            height: side,
            depth_or_array_layers: side,
        },
        dimension,
        bytes,
        bytes_per_row: size * RGBA16F_BYTES_PER_TEXEL as u32,
        rows_per_image: side,
        label,
    }
}

fn upload_rgba16f_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    spec: TextureUploadSpec<'_>,
) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(spec.label),
        size: spec.extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: spec.dimension,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        spec.bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(spec.bytes_per_row),
            rows_per_image: Some(spec.rows_per_image),
        },
        spec.extent,
    );
    texture
}

fn create_icc_bind_group(
    device: &wgpu::Device,
    target: IccBindTarget<'_>,
    lut_3d_view: &wgpu::TextureView,
    trc_1d_view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kylver-scene-hdr-icc-bg"),
        layout: target.layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(lut_3d_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(trc_1d_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(target.sampler),
            },
        ],
    })
}
