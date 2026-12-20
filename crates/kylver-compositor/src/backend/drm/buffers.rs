// SPDX-License-Identifier: MIT

//! Client Direct Scanout framebuffer cache, CPU dumb buffer ring, swapchain import, and panel
//! overlay framebuffer helpers.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use anyhow::Context;
use kylver_gpu::{
    ClientBufferId, DmabufPlaneDesc, GpuError, MAX_DMABUF_PLANES, MemfdPanelHost, PanelId,
    ScanoutDmabufDesc, ScanoutSlot, ScanoutSwapchain, VulkanHostContext,
};
use smithay::{
    backend::{
        allocator::{
            Buffer as AllocatorBuffer, Fourcc, Slot,
            dmabuf::Dmabuf,
            gbm::{GbmBuffer, GbmDevice},
        },
        drm::{
            DrmDeviceFd, DrmNode,
            exporter::{ExportBuffer, ExportFramebuffer, gbm::GbmFramebufferExporter},
            gbm::{GbmFramebuffer, framebuffer_from_dmabuf},
        },
    },
    reexports::{
        drm::control::{Device as ControlDevice, dumbbuffer::DumbBuffer, framebuffer},
        wayland_server::{Resource, protocol::wl_buffer::WlBuffer},
    },
};
use tracing::warn;

use super::{CPU_DUMB_SLOT_COUNT, formats::smithay_dmabuf_from_exported, runtime::CachedOverlayFb};

/// Cached client framebuffer entry for zero-copy Direct Scanout.
struct ClientFbEntry<T> {
    buffer_id: ClientBufferId,
    wl_buffer: Option<WlBuffer>,
    framebuffer: T,
    last_used_seq: u64,
}

/// Bounded cache of DRM framebuffers exported from fullscreen client DMA-BUFs for Direct Scanout.
///
/// Entries are keyed by the unified [`ClientBufferId`] owned by [`crate::state::KylverState`],
/// evicted immediately when [`crate::state::KylverState::take_evicted_client_buffers`] reports a
/// destroyed `wl_buffer`, pruned whenever `!wl_buffer.is_alive()`, and capped at
/// [`super::MAX_CLIENT_FB_CACHE_ENTRIES`] with LRU replacement.
pub(super) struct ClientFramebufferCache<T = Arc<GbmFramebuffer>> {
    entries: Vec<ClientFbEntry<T>>,
    max_entries: usize,
    access_seq: u64,
}

impl<T> ClientFramebufferCache<T> {
    pub(super) fn new(max_entries: usize) -> Self {
        Self {
            entries: Vec::new(),
            max_entries: max_entries.max(1),
            access_seq: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1).max(1);
        self.access_seq
    }

    pub(super) fn get(&mut self, buffer_id: ClientBufferId) -> Option<&T> {
        let seq = self.next_seq();
        let idx = self
            .entries
            .iter()
            .position(|entry| entry.buffer_id == buffer_id)?;
        self.entries[idx].last_used_seq = seq;
        Some(&self.entries[idx].framebuffer)
    }

    pub(super) fn insert(
        &mut self,
        buffer_id: ClientBufferId,
        wl_buffer: Option<WlBuffer>,
        framebuffer: T,
    ) {
        let seq = self.next_seq();
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.buffer_id == buffer_id)
        {
            existing.wl_buffer = wl_buffer;
            existing.framebuffer = framebuffer;
            existing.last_used_seq = seq;
            return;
        }

        self.evict_lru_to_capacity();
        self.entries.push(ClientFbEntry {
            buffer_id,
            wl_buffer,
            framebuffer,
            last_used_seq: seq,
        });
    }

    fn evict_lru_to_capacity(&mut self) {
        while self.entries.len() >= self.max_entries {
            let Some((lru_idx, _)) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.last_used_seq)
            else {
                break;
            };
            let _ = self.entries.swap_remove(lru_idx);
        }
    }

    /// Evicts entries matching any destroyed [`ClientBufferId`] in `ids`.
    pub(super) fn evict(&mut self, ids: &[ClientBufferId]) {
        if ids.is_empty() || self.entries.is_empty() {
            return;
        }
        let id_set: HashSet<ClientBufferId> = ids.iter().copied().collect();
        self.entries
            .retain(|entry| !id_set.contains(&entry.buffer_id));
    }

    /// Prunes entries whose tracked `wl_buffer` is no longer alive, returning their
    /// [`ClientBufferId`]s so [`crate::backend::scene::StageBSceneHost`] can also evict them
    /// immediately.
    pub(super) fn prune_dead(&mut self) -> Vec<ClientBufferId> {
        let mut dead_ids = Vec::new();
        self.entries.retain(|entry| {
            if let Some(ref buf) = entry.wl_buffer
                && !buf.is_alive()
            {
                dead_ids.push(entry.buffer_id);
                return false;
            }
            true
        });
        dead_ids
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A single KMS dumb buffer + DRM framebuffer handle for the software-Vulkan CPU fallback path.
pub(super) struct CpuDumbSlot {
    pub(super) buffer: std::sync::Mutex<DumbBuffer>,
    pub(super) fb: framebuffer::Handle,
    drm_fd: DrmDeviceFd,
}

impl Drop for CpuDumbSlot {
    fn drop(&mut self) {
        if let Err(err) = self.drm_fd.destroy_framebuffer(self.fb) {
            warn!(fb = ?self.fb, error = %err, "failed to destroy CPU fallback DRM framebuffer");
        }
        if let Ok(buffer) = self.buffer.get_mut()
            && let Err(err) = self.drm_fd.destroy_dumb_buffer(*buffer)
        {
            warn!(error = %err, "failed to destroy CPU fallback DRM dumb buffer");
        }
    }
}

/// Lazily allocated triple-buffered KMS dumb buffer ring used only when software Vulkan
/// (`!ctx.supports_dmabuf_export()`) or driver DMA-BUF import rejection falls back to CPU readback.
pub(super) struct CpuDumbRing {
    slots: Vec<Arc<CpuDumbSlot>>,
    size: (u32, u32),
    cursor: usize,
}

impl CpuDumbRing {
    pub(super) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            size: (0, 0),
            cursor: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.slots.clear();
        self.size = (0, 0);
        self.cursor = 0;
    }

    pub(super) fn ensure_allocated(
        &mut self,
        drm_fd: &DrmDeviceFd,
        size: (u32, u32),
    ) -> anyhow::Result<()> {
        if self.size == size && self.slots.len() == CPU_DUMB_SLOT_COUNT {
            return Ok(());
        }
        self.clear();
        for _ in 0..CPU_DUMB_SLOT_COUNT {
            self.slots
                .push(Arc::new(allocate_cpu_dumb_slot(drm_fd, size)?));
        }
        self.size = size;
        self.cursor = 0;
        Ok(())
    }

    pub(super) fn acquire_free_slot(
        &mut self,
        busy_a: Option<usize>,
        busy_b: Option<usize>,
    ) -> Option<(usize, Arc<CpuDumbSlot>)> {
        let idx = select_free_dumb_slot_index(self.slots.len(), self.cursor, busy_a, busy_b)?;
        self.cursor = (idx + 1) % self.slots.len();
        self.slots.get(idx).map(|slot| (idx, Arc::clone(slot)))
    }
}

fn allocate_cpu_dumb_slot(drm_fd: &DrmDeviceFd, size: (u32, u32)) -> anyhow::Result<CpuDumbSlot> {
    let buffer = drm_fd
        .create_dumb_buffer(size, Fourcc::Xrgb8888, 32)
        .context("failed to create KMS dumb buffer for CPU scanout fallback")?;
    let fb = match ControlDevice::add_framebuffer(drm_fd, &buffer, 24, 32) {
        Ok(fb) => fb,
        Err(err) => {
            let _ = drm_fd.destroy_dumb_buffer(buffer);
            return Err(err).context("failed to register KMS dumb framebuffer");
        }
    };
    Ok(CpuDumbSlot {
        buffer: std::sync::Mutex::new(buffer),
        fb,
        drm_fd: drm_fd.clone(),
    })
}

/// Pure round-robin slot selector for [`CpuDumbRing`], skipping any slot currently displayed on
/// the CRTC (`busy_a`) or pending the next VBlank flip (`busy_b`).
pub(super) fn select_free_dumb_slot_index(
    slot_count: usize,
    cursor: usize,
    busy_a: Option<usize>,
    busy_b: Option<usize>,
) -> Option<usize> {
    if slot_count == 0 {
        return None;
    }
    for offset in 0..slot_count {
        let idx = (cursor + offset) % slot_count;
        if busy_a != Some(idx) && busy_b != Some(idx) {
            return Some(idx);
        }
    }
    None
}

pub(super) fn ensure_slot_framebuffer(
    slot: &Slot<GbmBuffer>,
    exporter: &GbmFramebufferExporter<DrmDeviceFd>,
    drm_fd: &DrmDeviceFd,
    use_opaque: bool,
) -> anyhow::Result<framebuffer::Handle> {
    if let Some(fb) = slot.userdata().get::<GbmFramebuffer>() {
        return Ok(*fb.as_ref());
    }
    let fb = exporter
        .add_framebuffer(drm_fd, ExportBuffer::Allocator(slot), use_opaque)
        .map_err(|err| anyhow::anyhow!("GbmFramebufferExporter::add_framebuffer failed: {err}"))?
        .context("GbmFramebufferExporter returned None for allocated GBM buffer")?;
    let handle = *fb.as_ref();
    slot.userdata().insert_if_missing(|| fb);
    Ok(handle)
}

pub(super) fn import_dmabuf_into_scanout_swapchain<'a>(
    swapchain: &'a mut ScanoutSwapchain,
    ctx: &VulkanHostContext,
    slot_key: u64,
    dmabuf: &Dmabuf,
    allow_swap_rb: bool,
) -> Result<&'a ScanoutSlot, GpuError> {
    let size = dmabuf.size();
    let width = u32::try_from(size.w.max(0)).unwrap_or(0);
    let height = u32::try_from(size.h.max(0)).unwrap_or(0);
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);

    let mut planes: Vec<DmabufPlaneDesc<'_>> = Vec::with_capacity(MAX_DMABUF_PLANES);
    for ((fd, offset), stride) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .take(MAX_DMABUF_PLANES)
    {
        planes.push(DmabufPlaneDesc { fd, offset, stride });
    }

    let desc = ScanoutDmabufDesc {
        width,
        height,
        fourcc,
        modifier,
        planes: &planes,
    };
    swapchain.import_slot_with_swap_rb(ctx, slot_key, &desc, allow_swap_rb)
}

pub(super) fn restore_color_attachment_layout(ctx: &VulkanHostContext, view: &wgpu::TextureView) {
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-scanout-restore-color-layout"),
        });
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-scanout-restore-color-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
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
    let _ = ctx.queue().submit([encoder.finish()]);
}

/// Shared DRM/GBM device handles used to import panel overlay DMA-BUFs into KMS framebuffers.
pub(super) struct PanelOverlayFbDevices<'a> {
    pub(super) drm_fd: &'a DrmDeviceFd,
    pub(super) gbm: &'a GbmDevice<DrmDeviceFd>,
    pub(super) render_node: DrmNode,
}

pub(super) fn ensure_panel_overlay_framebuffer(
    devices: PanelOverlayFbDevices<'_>,
    panel_host: &MemfdPanelHost,
    cache: &mut HashMap<PanelId, CachedOverlayFb>,
    panel_id: PanelId,
) -> Option<(Arc<GbmFramebuffer>, u32, u32)> {
    let panel = panel_host.panel(panel_id)?;
    let generation = panel.target_generation();
    if let Some(cached) = cache.get(&panel_id)
        && cached.target_generation == generation
    {
        return Some((Arc::clone(&cached.fb), cached.width, cached.height));
    }

    let exported = panel.exported_dmabuf()?;
    let dmabuf = smithay_dmabuf_from_exported(exported, devices.render_node)?;
    let gbm_fb = framebuffer_from_dmabuf(devices.drm_fd, devices.gbm, &dmabuf, false, true).ok()?;
    let fb_arc = Arc::new(gbm_fb);
    cache.insert(
        panel_id,
        CachedOverlayFb {
            target_generation: generation,
            fb: Arc::clone(&fb_arc),
            width: exported.width,
            height: exported.height,
        },
    );
    Some((fb_arc, exported.width, exported.height))
}
