// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::collections::HashMap;

use kylver_core::WindowId;

use super::hdr_uniforms::ScenePipelineMode;
use super::icc_cache::{IccBindTarget, IccCacheStats, IccProfileUpload, IccTextureCache};
use super::pipelines::{PipelineBindings, PipelineKind, SCENE};
use super::{SCENE_HDR_WGSL, SceneTextureKey};
use crate::{GpuError, VulkanHostContext};

const INITIAL_UNIFORM_SLAB_CAPACITY: usize = 64;

pub(super) struct TextureBinding<'a> {
    pub(super) key: BindGroupKey,
    pub(super) generation: u64,
    pub(super) view: &'a wgpu::TextureView,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum BindGroupKey {
    SceneTexture(SceneTextureKey),
    SsdSurface(WindowId),
}

pub(super) struct CachedBindGroupEntry {
    key: BindGroupKey,
    generation: u64,
    bind_group: wgpu::BindGroup,
    pub(super) last_used_frame: u64,
}

pub(super) struct BindGroupCache {
    entries: Vec<CachedBindGroupEntry>,
    index_by_key: HashMap<BindGroupKey, usize>,
}

impl BindGroupCache {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            index_by_key: HashMap::new(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn get_by_index(&self, idx: usize) -> Option<&wgpu::BindGroup> {
        self.entries.get(idx).map(|entry| &entry.bind_group)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.index_by_key.clear();
    }

    pub(super) fn remove(&mut self, key: &BindGroupKey) -> bool {
        let Some(idx) = self.index_by_key.remove(key) else {
            return false;
        };
        let _removed = self.entries.swap_remove(idx);
        if let Some(moved) = self.entries.get(idx) {
            self.index_by_key.insert(moved.key, idx);
        }
        true
    }

    pub(super) fn retain<F>(&mut self, mut keep: F)
    where
        F: FnMut(&BindGroupKey, &CachedBindGroupEntry) -> bool,
    {
        let mut idx = 0_usize;
        while idx < self.entries.len() {
            if keep(&self.entries[idx].key, &self.entries[idx]) {
                idx += 1;
            } else {
                let removed = self.entries.swap_remove(idx);
                self.index_by_key.remove(&removed.key);
                if let Some(moved) = self.entries.get(idx) {
                    self.index_by_key.insert(moved.key, idx);
                }
            }
        }
    }
}

pub(super) struct GpuState {
    // Field order keeps views/bind groups/pipelines dropped ahead of underlying textures/buffers.
    pub(super) pipelines: HashMap<(wgpu::TextureFormat, ScenePipelineMode), wgpu::RenderPipeline>,
    pub(super) clear_pipelines:
        HashMap<(wgpu::TextureFormat, ScenePipelineMode), wgpu::RenderPipeline>,

    bindings: PipelineBindings,
    hdr_pipeline_layout: wgpu::PipelineLayout,
    icc_bind_layout: wgpu::BindGroupLayout,
    icc_sampler: wgpu::Sampler,
    hdr_shader: Option<wgpu::ShaderModule>,
    brushed_metal_shader: Option<wgpu::ShaderModule>,
    pub(super) uniform_bind_group: wgpu::BindGroup,
    pub(super) uniform_buffer: wgpu::Buffer,
    pub(super) uniform_capacity: usize,
    pub(super) solid_bind_group: wgpu::BindGroup,
    _dummy_view: wgpu::TextureView,
    _dummy_texture: wgpu::Texture,
    pub(super) icc_cache: IccTextureCache,
    pub(super) cached_bind_groups: BindGroupCache,
}

impl GpuState {
    pub(super) fn new(ctx: &VulkanHostContext) -> Result<Self, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let device = ctx.device();
        let queue = ctx.queue();

        let uniform_capacity = INITIAL_UNIFORM_SLAB_CAPACITY;
        let bindings = SCENE.bindings(device);
        let (hdr_pipeline_layout, icc_bind_layout, icc_sampler) =
            bindings.create_icc_resources(device);
        let (uniform_buffer, uniform_bind_group) = bindings.uniform_slab(device, uniform_capacity);
        let dummy_texture = white_texture(device, queue);
        let dummy_view = dummy_texture.create_view(&wgpu::TextureViewDescriptor::default());

        let solid_bind_group = bindings.texture_group(device, &dummy_view);
        let icc_cache = IccTextureCache::new(
            device,
            queue,
            IccBindTarget {
                layout: &icc_bind_layout,
                sampler: &icc_sampler,
            },
        );
        Ok(Self {
            pipelines: HashMap::new(),
            clear_pipelines: HashMap::new(),
            bindings,
            hdr_pipeline_layout,
            icc_bind_layout,
            icc_sampler,
            hdr_shader: None,
            brushed_metal_shader: None,
            uniform_bind_group,
            uniform_buffer,
            uniform_capacity,
            solid_bind_group,
            _dummy_view: dummy_view,
            _dummy_texture: dummy_texture,
            icc_cache,
            cached_bind_groups: BindGroupCache::new(),
        })
    }

    pub(super) fn upload_icc_profile(
        &mut self,
        ctx: &VulkanHostContext,
        upload: IccProfileUpload<'_>,
    ) -> Result<bool, GpuError> {
        self.icc_cache.upload(
            ctx,
            IccBindTarget {
                layout: &self.icc_bind_layout,
                sampler: &self.icc_sampler,
            },
            upload,
        )
    }

    pub(super) fn has_icc_profile(&self, digest: [u8; 32]) -> bool {
        self.icc_cache.contains(digest)
    }

    pub(super) fn icc_cache_stats(&self) -> IccCacheStats {
        self.icc_cache.stats()
    }

    pub(super) fn clear_icc_cache(&mut self) {
        self.icc_cache.clear();
    }

    pub(super) fn touch_icc_digest(&mut self, digest: [u8; 32]) -> Option<usize> {
        self.icc_cache.touch_by_digest(digest)
    }

    pub(super) fn uniform_stride(&self) -> u64 {
        self.bindings.stride
    }

    pub(super) fn ensure_pipeline_mode(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        mode: ScenePipelineMode,
        scissored_clear: bool,
    ) {
        let key = (format, mode);
        let needs_scene = !self.pipelines.contains_key(&key);
        let needs_clear = scissored_clear && !self.clear_pipelines.contains_key(&key);
        if !needs_scene && !needs_clear {
            return;
        }
        if mode == ScenePipelineMode::BrushedMetal {
            let shader = self.brushed_metal_shader.get_or_insert_with(|| {
                device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("kylver-brushed-metal-wgsl"),
                    source: wgpu::ShaderSource::Wgsl(
                        super::brushed_metal::BRUSHED_METAL_WGSL.into(),
                    ),
                })
            });
            if needs_scene {
                let pipeline = self.bindings.create_pipeline_with_shader(
                    device,
                    shader,
                    format,
                    PipelineKind::Scene,
                );
                self.pipelines.insert(key, pipeline);
            }
            return;
        }
        if mode.uses_hdr_shader() {
            let shader = self.hdr_shader.get_or_insert_with(|| {
                device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("kylver-scene-hdr-wgsl"),
                    source: wgpu::ShaderSource::Wgsl(SCENE_HDR_WGSL.into()),
                })
            });
            if needs_scene {
                let pipeline = self.bindings.create_pipeline_with_layout(
                    device,
                    shader,
                    &self.hdr_pipeline_layout,
                    format,
                    PipelineKind::Scene,
                );
                self.pipelines.insert(key, pipeline);
            }
            if needs_clear {
                let pipeline = self.bindings.create_pipeline_with_layout(
                    device,
                    shader,
                    &self.hdr_pipeline_layout,
                    format,
                    PipelineKind::Clear,
                );
                self.clear_pipelines.insert(key, pipeline);
            }
            return;
        }
        if needs_scene {
            let pipeline = self
                .bindings
                .create_pipeline(device, format, PipelineKind::Scene);
            self.pipelines.insert(key, pipeline);
        }
        if needs_clear {
            let pipeline = self
                .bindings
                .create_pipeline(device, format, PipelineKind::Clear);
            self.clear_pipelines.insert(key, pipeline);
        }
    }

    pub(super) fn ensure_uniform_capacity(
        &mut self,
        device: &wgpu::Device,
        required_slots: usize,
    ) -> bool {
        if required_slots <= self.uniform_capacity {
            return false;
        }
        let next_cap = required_slots
            .next_power_of_two()
            .max(INITIAL_UNIFORM_SLAB_CAPACITY);

        let (buffer, bind_group) = self.bindings.uniform_slab(device, next_cap);
        self.uniform_buffer = buffer;
        self.uniform_bind_group = bind_group;
        self.uniform_capacity = next_cap;
        true
    }

    pub(super) fn ensure_texture_bind_group(
        &mut self,
        device: &wgpu::Device,
        binding: TextureBinding<'_>,
        frame_index: u64,
    ) -> (usize, bool) {
        let TextureBinding {
            key,
            generation,
            view,
        } = binding;
        if let Some(&idx) = self.cached_bind_groups.index_by_key.get(&key) {
            let entry = &mut self.cached_bind_groups.entries[idx];
            if entry.generation == generation {
                entry.last_used_frame = frame_index;
                return (idx, false);
            }
            let bind_group = self.bindings.texture_group(device, view);
            entry.generation = generation;
            entry.bind_group = bind_group;
            entry.last_used_frame = frame_index;
            return (idx, true);
        }

        let bind_group = self.bindings.texture_group(device, view);
        let idx = self.cached_bind_groups.entries.len();
        self.cached_bind_groups.entries.push(CachedBindGroupEntry {
            key,
            generation,
            bind_group,
            last_used_frame: frame_index,
        });
        self.cached_bind_groups.index_by_key.insert(key, idx);
        (idx, true)
    }
}

// 1x1 opaque white dummy texture bound for `SceneItem::SolidRect` draws so solid and
// textured items share one pipeline & bind-group layout.
fn white_texture(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::Texture {
    let dummy_texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-scene-dummy-1x1-white"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &dummy_texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &[255_u8, 255, 255, 255],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );

    dummy_texture
}
