// SPDX-License-Identifier: MIT

//! Per-window Rune render targets, revision caching, and shared glyph atlas fan-out.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use kylver_core::WindowId;
use rune::render::{OFFSCREEN_FORMAT, Renderer};
use rune::text::{ATLAS_SIZE, Atlas};

use super::{SsdDrawItem, hidpi_ssd_surface_size};
use crate::{GpuError, VulkanHostContext};

pub(super) struct SsdPass<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) encoder: &'a mut wgpu::CommandEncoder,
    pub(super) output_scale: f32,
    pub(super) atlas: &'a mut Atlas,
}

struct SsdSurfaceTarget {
    // Field order is load-bearing: `view` MUST drop before `_texture`.
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    renderer: Renderer,
    width: u32,
    height: u32,
    generation: u64,
    last_content_revision: Option<u64>,
    last_instances_bytes: Vec<u8>,
    needs_render: bool,
    // Per-surface pending dirty row bands per glyph atlas page (`0` = primary page, `1..` = overflow).
    pending_atlas_dirty: Vec<Option<(u32, u32)>>,
    // When true (newly created renderer or after atlas reset), upload all populated CPU atlas rows
    // even if `atlas.dirty` is `None`.
    needs_full_atlas_upload: bool,
}

impl SsdSurfaceTarget {
    fn create_target_texture(
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> (wgpu::TextureView, wgpu::Texture) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-ssd-surface-tex"),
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
        (view, texture)
    }

    fn new(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        generation: u64,
    ) -> Result<Self, GpuError> {
        let renderer =
            Renderer::try_new(device, OFFSCREEN_FORMAT).map_err(GpuError::RendererInit)?;
        let (view, texture) = Self::create_target_texture(device, width, height);
        Ok(Self {
            view,
            _texture: texture,
            renderer,
            width,
            height,
            generation,
            last_content_revision: None,
            last_instances_bytes: Vec::new(),
            needs_render: true,
            pending_atlas_dirty: Vec::new(),
            needs_full_atlas_upload: true,
        })
    }

    fn resize(&mut self, device: &wgpu::Device, (width, height): (u32, u32), generation: u64) {
        let (view, texture) = Self::create_target_texture(device, width, height);
        self.view = view;
        self._texture = texture;
        self.width = width;
        self.height = height;
        self.generation = generation;
        self.last_content_revision = None;
        self.needs_render = true;
    }

    fn record_dirty_rows(&mut self, page: usize, rows: (u32, u32)) {
        if self.needs_full_atlas_upload || rows.0 >= rows.1 {
            return;
        }
        if self.pending_atlas_dirty.len() <= page {
            self.pending_atlas_dirty.resize(page + 1, None);
        }
        self.pending_atlas_dirty[page] = union_row_range(self.pending_atlas_dirty[page], rows);
    }

    fn mark_full_atlas_upload(&mut self) {
        self.needs_full_atlas_upload = true;
        self.pending_atlas_dirty.clear();
        self.last_content_revision = None;
        self.needs_render = true;
    }

    fn stage_atlas(&mut self, atlas: &mut Atlas) {
        if self.needs_full_atlas_upload {
            stage_full_upload(atlas);
            self.pending_atlas_dirty.clear();
            self.needs_full_atlas_upload = false;
            return;
        }
        if let Some(dirty_p0) = self.pending_atlas_dirty.first_mut().and_then(Option::take) {
            atlas.dirty = union_row_range(atlas.dirty, dirty_p0);
        }
        for (page_idx, pending) in self.pending_atlas_dirty.iter_mut().skip(1).enumerate() {
            if let Some(dirty_rows) = pending.take()
                && let Some(page) = atlas.pages.get_mut(page_idx)
            {
                page.dirty = union_row_range(page.dirty, dirty_rows);
            }
        }
        self.pending_atlas_dirty.clear();
    }

    fn encode(&mut self, pass: &mut SsdPass<'_>, item: &SsdDrawItem<'_>) -> bool {
        let content = SurfaceContent::from_item(item);
        if !self.needs_render && content.matches(self) {
            return false;
        }
        // Stage only this surface’s dirty rows immediately before prepare_lists consumes them.
        self.stage_atlas(pass.atlas);
        let _ranges = self.renderer.prepare_lists(
            pass.ctx.device(),
            pass.ctx.queue(),
            pass.atlas,
            &[item.instances],
            (self.width, self.height),
        );
        self.renderer.draw(pass.encoder, &self.view, [0.0; 4]);
        content.record(self);
        self.needs_render = false;
        true
    }
}

// A supplied revision avoids even casting the instance stream, including on a cache hit.
enum SurfaceContent<'a> {
    Revision(u64),
    Instances(&'a [u8]),
}

impl<'a> SurfaceContent<'a> {
    fn from_item(item: &SsdDrawItem<'a>) -> Self {
        match item.content_revision {
            Some(rev) => Self::Revision(rev),
            None => Self::Instances(bytemuck::cast_slice(item.instances)),
        }
    }

    fn matches(&self, slot: &SsdSurfaceTarget) -> bool {
        match self {
            Self::Revision(rev) => slot.last_content_revision == Some(*rev),
            Self::Instances(bytes) => slot.last_instances_bytes.as_slice() == *bytes,
        }
    }

    fn record(self, slot: &mut SsdSurfaceTarget) {
        match self {
            Self::Revision(rev) => {
                slot.last_content_revision = Some(rev);
                if !slot.last_instances_bytes.is_empty() {
                    slot.last_instances_bytes.clear();
                    slot.last_instances_bytes.shrink_to_fit();
                }
            }
            Self::Instances(raw_bytes) => {
                slot.last_content_revision = None;
                slot.last_instances_bytes.clear();
                slot.last_instances_bytes.extend_from_slice(raw_bytes);
            }
        }
    }
}

fn stage_full_upload(atlas: &mut Atlas) {
    atlas.invalidate();
    let p0_rows = populated_page_rows(&atlas.data, atlas.page_rows(0));
    if p0_rows > 0 {
        atlas.dirty = union_row_range(atlas.dirty, (0, p0_rows));
    }
    for page_idx in 0..atlas.pages.len() {
        let shelf_rows = atlas.page_rows(page_idx + 1);
        let rows = populated_page_rows(&atlas.pages[page_idx].data, shelf_rows);
        if rows > 0 {
            atlas.pages[page_idx].dirty = union_row_range(atlas.pages[page_idx].dirty, (0, rows));
        }
    }
}

fn union_row_range(existing: Option<(u32, u32)>, incoming: (u32, u32)) -> Option<(u32, u32)> {
    if incoming.0 >= incoming.1 {
        return existing;
    }
    Some(match existing {
        Some((a0, a1)) => (a0.min(incoming.0), a1.max(incoming.1)),
        None => incoming,
    })
}

fn populated_page_rows(data: &[u8], shelf_rows: u32) -> u32 {
    let data_rows = u32::try_from(data.len() / (ATLAS_SIZE as usize)).unwrap_or(ATLAS_SIZE);
    shelf_rows.max(data_rows).min(ATLAS_SIZE)
}

/// Integrated per-window Rune renderers and pooled offscreen textures for [`super::SceneItem::SsdOverlay`].
///
/// Each window owns an independent [`Renderer`] (matching [`crate::MemfdPanelSurface`]) so multiple
/// dirty SSD overlays can safely encode into a single shared `wgpu::CommandEncoder` without
/// clobbering uniform or instance buffers. Incoming CPU `Atlas` dirty row bands and reset events
/// are fanned out to every tracked surface so no surface misses newly rasterized glyphs.
pub(super) struct SsdGpuHost {
    surfaces: HashMap<WindowId, SsdSurfaceTarget>,
    next_generation: u64,
    last_atlas_resets: Option<u64>,
    rendered_this_frame: HashSet<WindowId>,
}

impl SsdGpuHost {
    pub(super) fn new() -> Self {
        Self {
            surfaces: HashMap::new(),
            next_generation: 1,
            last_atlas_resets: None,
            rendered_this_frame: HashSet::new(),
        }
    }

    pub(super) fn begin_frame(&mut self) {
        self.rendered_this_frame.clear();
    }

    pub(super) fn reset(&mut self) {
        self.surfaces.clear();
        self.last_atlas_resets = None;
        self.rendered_this_frame.clear();
    }

    pub(super) fn evict(&mut self, window_id: WindowId) -> bool {
        self.surfaces.remove(&window_id).is_some()
    }

    pub(super) fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(WindowId) -> bool,
    {
        self.surfaces.retain(|&id, _| predicate(id));
    }

    pub(super) fn len(&self) -> usize {
        self.surfaces.len()
    }

    /// Consumes pending dirty row bands and reset counters from the shared CPU `atlas` and fans
    /// them out to every existing per-window `SsdSurfaceTarget` so each surface's `Renderer`
    /// uploads all newly rasterized glyphs when it next renders.
    pub(super) fn sync_shared_atlas_dirty(&mut self, atlas: &mut Atlas) {
        let current_resets = atlas.resets();
        let atlas_was_reset = self
            .last_atlas_resets
            .is_some_and(|prev| prev != current_resets);
        self.last_atlas_resets = Some(current_resets);

        if atlas_was_reset {
            for slot in self.surfaces.values_mut() {
                slot.mark_full_atlas_upload();
            }
        }

        if atlas.dirty.is_some() || atlas.pages.iter().any(|page| page.dirty.is_some()) {
            self.distribute_dirty_rows(atlas);
        }
    }

    fn distribute_dirty_rows(&mut self, atlas: &mut Atlas) {
        for page in 0..atlas.page_count() {
            let Some((_, y0, _, y1)) = atlas.take_dirty_rect(page) else {
                continue;
            };
            if y0 >= y1 {
                continue;
            }
            for slot in self.surfaces.values_mut() {
                slot.record_dirty_rows(page, (y0, y1));
            }
        }
    }

    /// Ensures the offscreen SSD texture for `item` is up to date, encoding a Rune render pass
    /// into `encoder` only when the window's dimensions, instance stream, or glyph atlas reset
    /// state changed. Guards against rendering the same `WindowId` twice in one `CommandEncoder`.
    pub(super) fn prepare_and_encode(
        &mut self,
        mut pass: SsdPass<'_>,
        item: &SsdDrawItem<'_>,
    ) -> Result<bool, GpuError> {
        // Guard against duplicate `WindowId` entries in the same `CommandEncoder`: calling
        // `prepare_lists` twice on the same `Renderer` before submit would overwrite its buffers.

        if self.rendered_this_frame.contains(&item.window_id)
            && self.surfaces.contains_key(&item.window_id)
        {
            return Ok(false);
        }
        let ctx = pass.ctx;
        let output_scale = pass.output_scale;
        let max_dim = ctx.device().limits().max_texture_dimension_2d.max(1);
        let (width, height) = hidpi_ssd_surface_size(
            item.pose.rect.width,
            item.pose.rect.height,
            output_scale,
            max_dim,
        );

        let slot = self.surface(ctx.device(), item.window_id, (width, height))?;
        if !slot.encode(&mut pass, item) {
            return Ok(false);
        }
        self.rendered_this_frame.insert(item.window_id);
        Ok(true)
    }

    fn surface(
        &mut self,
        device: &wgpu::Device,
        window_id: WindowId,
        (width, height): (u32, u32),
    ) -> Result<&mut SsdSurfaceTarget, GpuError> {
        let mut next_generation = || {
            let generation = self.next_generation;
            self.next_generation = self.next_generation.wrapping_add(1).max(1);

            generation
        };
        Ok(match self.surfaces.entry(window_id) {
            Entry::Occupied(mut occupied) => {
                let existing = occupied.get_mut();
                if existing.width != width || existing.height != height {
                    existing.resize(device, (width, height), next_generation());
                }
                occupied.into_mut()
            }
            Entry::Vacant(vacant) => {
                let created = SsdSurfaceTarget::new(device, width, height, next_generation())?;
                vacant.insert(created)
            }
        })
    }

    pub(super) fn view(&self, window_id: WindowId) -> Option<(&wgpu::TextureView, u64)> {
        self.surfaces
            .get(&window_id)
            .map(|slot| (&slot.view, slot.generation))
    }
}
