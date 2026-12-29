// SPDX-License-Identifier: MIT

use std::os::fd::{AsFd, OwnedFd};

use ash::vk;

use super::barriers::{CopyBarrierTargets, SlotCopyBarrierPlan};
use super::blit::{
    RecordedCopySpec, TransferCopyMode, dup_optional_fd, finish_transfer_submit_and_export,
    wait_sync_fd_blocking,
};
use super::context::{
    LinearImageSpec, TransferDmabufDesc, VulkanTransferContext, next_foreign_copy_gen,
};
use super::context_images::{
    allocate_exported_linear_image_with_usage, destroy_image_and_memories,
};
use super::damage::TransferRect;
use super::staging::align_linear_row_pitch;
use crate::dmabuf_bridge::DRM_FORMAT_MOD_LINEAR;
use crate::error::GpuError;
use crate::format_table::fourcc_to_client_format;

const FOREIGN_COPY_WAIT_TIMEOUT_MS: u32 = 500;
pub(super) const FOREIGN_COPY_RING_SLOTS: usize = 3;

pub(super) struct ForeignCopyStagingEntry {
    pub(super) id: u64,
    pub(super) image: vk::Image,
    pub(super) memory: vk::DeviceMemory,
    pub(super) fd: OwnedFd,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fourcc: u32,
    pub(super) row_pitch: u64,
    pub(super) offset: u64,
    pub(super) r_done_sync_fd: Option<OwnedFd>,
}

impl ForeignCopyStagingEntry {
    const fn matches_spec(&self, width: u32, height: u32, fourcc: u32) -> bool {
        self.width == width && self.height == height && self.fourcc == fourcc
    }
}

#[derive(Default)]
pub(super) struct ForeignCopySurfacePool {
    slots: Vec<ForeignCopyStagingEntry>,
    next_slot: usize,
}

impl ForeignCopySurfacePool {
    pub(super) fn slot_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.slots.iter().map(|entry| entry.id)
    }

    pub(super) fn drain_entries(&mut self) -> Vec<ForeignCopyStagingEntry> {
        self.next_slot = 0;
        std::mem::take(&mut self.slots)
    }

    pub(super) fn entry(&self, slot_index: usize) -> Option<&ForeignCopyStagingEntry> {
        self.slots.get(slot_index)
    }

    pub(super) fn entry_mut(&mut self, slot_index: usize) -> Option<&mut ForeignCopyStagingEntry> {
        self.slots.get_mut(slot_index)
    }

    fn advance_after(&mut self, slot_index: usize) {
        self.next_slot = (slot_index + 1) % FOREIGN_COPY_RING_SLOTS;
    }

    fn replace_slot(
        &mut self,
        slot_index: usize,
        entry: ForeignCopyStagingEntry,
    ) -> Option<ForeignCopyStagingEntry> {
        if slot_index < self.slots.len() {
            Some(std::mem::replace(&mut self.slots[slot_index], entry))
        } else {
            self.slots.push(entry);
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RingSlotChoice {
    Reuse(usize),
    AppendNew(usize),
    ReplaceWait(usize),
}

pub(super) fn select_foreign_ring_slot_action(
    slot_states: &[(bool, bool)],
    next_slot: usize,
    max_slots: usize,
) -> RingSlotChoice {
    let len = slot_states.len();
    if len > 0 {
        for offset in 0..len {
            let idx = (next_slot + offset) % len;
            let (matches_spec, ready_now) = slot_states[idx];
            if matches_spec && ready_now {
                return RingSlotChoice::Reuse(idx);
            }
        }
    }
    if len < max_slots {
        return RingSlotChoice::AppendNew(len);
    }
    let idx = next_slot % len;
    if slot_states[idx].0 {
        RingSlotChoice::Reuse(idx)
    } else {
        RingSlotChoice::ReplaceWait(idx)
    }
}

pub(super) fn select_nonblocking_foreign_ring_slot(
    slot_states: &[(bool, bool)],
    next_slot: usize,
    max_slots: usize,
) -> Option<RingSlotChoice> {
    let len = slot_states.len();
    if len > 0 {
        for offset in 0..len {
            let idx = (next_slot + offset) % len;
            let (matches_spec, ready_now) = slot_states[idx];
            if matches_spec && ready_now {
                return Some(RingSlotChoice::Reuse(idx));
            }
        }
    }
    if len < max_slots {
        return Some(RingSlotChoice::AppendNew(len));
    }
    for offset in 0..len {
        let idx = (next_slot + offset) % len;
        if slot_states[idx].1 {
            return Some(RingSlotChoice::ReplaceWait(idx));
        }
    }
    None
}

pub struct ForeignCopyRequest<'a> {
    pub pool_key: u64,
    pub client_key: u64,
    pub client_desc: &'a TransferDmabufDesc<'a>,
    pub client_acquire_sync_fd: Option<OwnedFd>,
}

pub struct ForeignCopyResult {
    pub pool_key: u64,
    pub slot_index: usize,
    pub staging_id: u64,
    pub dmabuf_fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub row_pitch: u64,
    pub offset: u64,
    pub d_copy_done_sync_fd: Option<OwnedFd>,
    pub client_release_sync_fd: Option<OwnedFd>,
    pub evicted_staging_id: Option<u64>,
}

#[derive(Debug)]
pub struct ForeignCopyError {
    pub error: GpuError,
    pub submitted_sync_fd: Option<OwnedFd>,
    pub evicted_staging_id: Option<u64>,
}

impl ForeignCopyError {
    const fn before_submit(error: GpuError, evicted_staging_id: Option<u64>) -> Self {
        Self {
            error,
            submitted_sync_fd: None,
            evicted_staging_id,
        }
    }
}

#[must_use]
pub fn select_foreign_copy_linear_pitch(width: u32, fourcc: u32) -> Option<u64> {
    let info = fourcc_to_client_format(fourcc)?;
    let bpp = info.bytes_per_pixel.max(1);
    Some(align_linear_row_pitch(width.max(1), bpp))
}

impl VulkanTransferContext {
    pub fn copy_foreign_client_to_linear(
        &mut self,
        req: ForeignCopyRequest<'_>,
    ) -> Result<ForeignCopyResult, ForeignCopyError> {
        let (src_image, spec) = self.prepare_foreign_copy(&req)?;
        let staging = self
            .ensure_foreign_copy_staging(req.pool_key, spec)
            .map_err(|err| ForeignCopyError::before_submit(err, None))?;
        self.submit_foreign_copy_into_slot(req, src_image, staging)
    }

    pub fn try_copy_foreign_client_to_linear(
        &mut self,
        req: ForeignCopyRequest<'_>,
    ) -> Result<Option<ForeignCopyResult>, ForeignCopyError> {
        let (src_image, spec) = self.prepare_foreign_copy(&req)?;
        let Some(staging) = self
            .try_ensure_foreign_copy_staging(req.pool_key, spec)
            .map_err(|err| ForeignCopyError::before_submit(err, None))?
        else {
            return Ok(None);
        };
        self.submit_foreign_copy_into_slot(req, src_image, staging)
            .map(Some)
    }

    fn prepare_foreign_copy(
        &mut self,
        req: &ForeignCopyRequest<'_>,
    ) -> Result<(vk::Image, LinearImageSpec), ForeignCopyError> {
        if self.is_device_lost() {
            return Err(ForeignCopyError::before_submit(GpuError::DeviceLost, None));
        }
        let desc = req.client_desc;
        let row_pitch = validate_foreign_copy_spec(desc)
            .map_err(|err| ForeignCopyError::before_submit(err, None))?;
        let src_image = self
            .import_or_get_foreign_client_image(req.client_key, desc)
            .map_err(|err| ForeignCopyError::before_submit(err, None))?;
        Ok((
            src_image,
            LinearImageSpec {
                width: desc.width,
                height: desc.height,
                fourcc: desc.fourcc,
                row_pitch,
            },
        ))
    }

    fn submit_foreign_copy_into_slot(
        &mut self,
        mut req: ForeignCopyRequest<'_>,
        src_image: vk::Image,
        (slot_index, dst_image, evicted_staging_id): (usize, vk::Image, Option<u64>),
    ) -> Result<ForeignCopyResult, ForeignCopyError> {
        let desc = req.client_desc;
        let wait_sem = self
            .import_temporary_wait_sync_fd(req.client_acquire_sync_fd.take())
            .map_err(|err| ForeignCopyError::before_submit(err, evicted_staging_id))?;
        let export_fence = self
            .acquire_fence_or_cleanup_wait(wait_sem)
            .map_err(|err| ForeignCopyError::before_submit(err, evicted_staging_id))?;
        let barriers = SlotCopyBarrierPlan::build(
            CopyBarrierTargets {
                src_image,
                dst_image,
                dst_initialized: false,
            },
            self.external_queue_family(),
            self.queue_family_index(),
        );
        let full_rect = [TransferRect {
            x: 0,
            y: 0,
            width: desc.width,
            height: desc.height,
        }];
        self.record_copy_or_cleanup(
            &RecordedCopySpec {
                src_image,
                dst_image,
                copy_mode: TransferCopyMode::CopyImage,
                rects: &full_rect,
                barriers,
            },
            wait_sem,
            export_fence,
        )
        .map_err(|err| ForeignCopyError::before_submit(err, evicted_staging_id))?;
        let d_copy_done_sync_fd =
            finish_transfer_submit_and_export(self, wait_sem, export_fence, |_| {})
                .map_err(|err| ForeignCopyError::before_submit(err, evicted_staging_id))?;
        self.build_foreign_copy_result(
            (req.pool_key, slot_index),
            d_copy_done_sync_fd,
            evicted_staging_id,
        )
    }

    fn build_foreign_copy_result(
        &self,
        (pool_key, slot_index): (u64, usize),
        d_copy_done_sync_fd: Option<OwnedFd>,
        evicted_staging_id: Option<u64>,
    ) -> Result<ForeignCopyResult, ForeignCopyError> {
        let client_release_sync_fd = match dup_optional_fd(d_copy_done_sync_fd.as_ref()) {
            Ok(fd) => fd,
            Err(error) => {
                return Err(ForeignCopyError {
                    error,
                    submitted_sync_fd: d_copy_done_sync_fd,
                    evicted_staging_id,
                });
            }
        };
        let entry = self
            .foreign_copy_surface(pool_key)
            .and_then(|pool| pool.entry(slot_index))
            .expect("foreign copy staging slot just ensured");
        let dmabuf_fd = match rustix::io::fcntl_dupfd_cloexec(entry.fd.as_fd(), 0) {
            Ok(fd) => fd,
            Err(err) => {
                return Err(ForeignCopyError {
                    error: GpuError::DmabufExport(format!(
                        "failed to dup foreign copy linear fd: {err}"
                    )),
                    submitted_sync_fd: d_copy_done_sync_fd,
                    evicted_staging_id,
                });
            }
        };
        Ok(ForeignCopyResult {
            pool_key,
            slot_index,
            staging_id: entry.id,
            dmabuf_fd,
            width: entry.width,
            height: entry.height,
            fourcc: entry.fourcc,
            modifier: DRM_FORMAT_MOD_LINEAR,
            row_pitch: entry.row_pitch,
            offset: entry.offset,
            d_copy_done_sync_fd,
            client_release_sync_fd,
            evicted_staging_id,
        })
    }

    pub fn store_foreign_copy_r_done_sync_fd(
        &mut self,
        pool_key: u64,
        slot_index: usize,
        r_done_sync_fd: Option<OwnedFd>,
    ) {
        if let Some(entry) = self
            .foreign_copy_surface_mut(pool_key)
            .entry_mut(slot_index)
        {
            entry.r_done_sync_fd = r_done_sync_fd;
        }
    }

    pub fn evict_foreign_copy_surface(&mut self, pool_key: u64) -> Vec<u64> {
        let Some(mut pool) = self.remove_foreign_copy_surface(pool_key) else {
            return Vec::new();
        };
        self.wait_queue_idle_unless_lost();
        let mut evicted_ids = Vec::new();
        for entry in pool.drain_entries() {
            evicted_ids.push(entry.id);
            destroy_image_and_memories(self.device(), entry.image, [entry.memory]);
        }
        evicted_ids
    }

    pub fn clear_foreign_copy_pool(&mut self) -> Vec<u64> {
        self.wait_queue_idle_unless_lost();
        self.drain_foreign_copy_pool()
    }

    #[must_use]
    pub fn foreign_copy_pool_len(&self) -> usize {
        self.foreign_copy_count()
    }

    fn slot_ready_without_wait(entry: &ForeignCopyStagingEntry) -> bool {
        let Some(fd) = entry.r_done_sync_fd.as_ref() else {
            return true;
        };
        matches!(wait_sync_fd_blocking(fd.as_fd(), Some(0)), Ok(true))
    }

    fn try_reuse_slot(&mut self, pool_key: u64, slot_index: usize) -> Option<vk::Image> {
        let pending_fd = self
            .foreign_copy_surface_mut(pool_key)
            .entry_mut(slot_index)
            .and_then(|e| e.r_done_sync_fd.take());
        if let Some(fd) = pending_fd
            && !matches!(
                wait_sync_fd_blocking(fd.as_fd(), Some(FOREIGN_COPY_WAIT_TIMEOUT_MS)),
                Ok(true)
            )
        {
            self.wait_queue_idle_unless_lost();
            return None;
        }
        let pool = self.foreign_copy_surface_mut(pool_key);
        pool.advance_after(slot_index);
        pool.entry(slot_index).map(|entry| entry.image)
    }

    fn ensure_foreign_copy_staging(
        &mut self,
        pool_key: u64,
        spec: LinearImageSpec,
    ) -> Result<(usize, vk::Image, Option<u64>), GpuError> {
        let (slot_states, next_slot) = {
            let pool = self.foreign_copy_surface_mut(pool_key);
            let states: Vec<(bool, bool)> = pool
                .slots
                .iter()
                .map(|entry| {
                    let matches = entry.matches_spec(spec.width, spec.height, spec.fourcc);
                    let ready = matches && Self::slot_ready_without_wait(entry);
                    (matches, ready)
                })
                .collect();
            (states, pool.next_slot)
        };
        let choice =
            select_foreign_ring_slot_action(&slot_states, next_slot, FOREIGN_COPY_RING_SLOTS);
        let slot_index = match choice {
            RingSlotChoice::Reuse(idx) => {
                if let Some(image) = self.try_reuse_slot(pool_key, idx) {
                    return Ok((idx, image, None));
                }
                idx
            }
            RingSlotChoice::AppendNew(idx) | RingSlotChoice::ReplaceWait(idx) => idx,
        };
        self.allocate_and_store_slot(pool_key, slot_index, spec, true)
    }

    fn try_ensure_foreign_copy_staging(
        &mut self,
        pool_key: u64,
        spec: LinearImageSpec,
    ) -> Result<Option<(usize, vk::Image, Option<u64>)>, GpuError> {
        let (slot_states, next_slot) = {
            let pool = self.foreign_copy_surface_mut(pool_key);
            let states: Vec<(bool, bool)> = pool
                .slots
                .iter()
                .map(|entry| {
                    let matches = entry.matches_spec(spec.width, spec.height, spec.fourcc);
                    let ready = Self::slot_ready_without_wait(entry);
                    (matches, ready)
                })
                .collect();
            (states, pool.next_slot)
        };
        let Some(choice) =
            select_nonblocking_foreign_ring_slot(&slot_states, next_slot, FOREIGN_COPY_RING_SLOTS)
        else {
            return Ok(None);
        };
        let slot_index = match choice {
            RingSlotChoice::Reuse(idx) => {
                let pool = self.foreign_copy_surface_mut(pool_key);
                if let Some(entry) = pool.entry_mut(idx) {
                    entry.r_done_sync_fd = None;
                }
                pool.advance_after(idx);
                let Some(image) = pool.entry(idx).map(|entry| entry.image) else {
                    return Ok(None);
                };
                return Ok(Some((idx, image, None)));
            }
            RingSlotChoice::AppendNew(idx) | RingSlotChoice::ReplaceWait(idx) => idx,
        };
        self.allocate_and_store_slot(pool_key, slot_index, spec, false)
            .map(Some)
    }

    fn allocate_and_store_slot(
        &mut self,
        pool_key: u64,
        slot_index: usize,
        spec: LinearImageSpec,
        wait_for_old: bool,
    ) -> Result<(usize, vk::Image, Option<u64>), GpuError> {
        let id = next_foreign_copy_gen();
        let usage = vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC;
        let (exported, image, memory) =
            allocate_exported_linear_image_with_usage(self, spec, id, usage)?;
        let entry = ForeignCopyStagingEntry {
            id: exported.id,
            image,
            memory,
            fd: exported.fd,
            width: exported.width,
            height: exported.height,
            fourcc: exported.fourcc,
            row_pitch: exported.row_pitch,
            offset: exported.offset,
            r_done_sync_fd: None,
        };
        let old = self
            .foreign_copy_surface_mut(pool_key)
            .replace_slot(slot_index, entry);
        self.foreign_copy_surface_mut(pool_key)
            .advance_after(slot_index);
        let evicted_staging_id = old.map(|old_entry| {
            if wait_for_old {
                if let Some(fd) = old_entry.r_done_sync_fd.as_ref() {
                    let _ = wait_sync_fd_blocking(fd.as_fd(), Some(FOREIGN_COPY_WAIT_TIMEOUT_MS));
                }
                self.wait_queue_idle_unless_lost();
            } else if old_entry.r_done_sync_fd.is_none() {
                self.wait_queue_idle_unless_lost();
            }
            destroy_image_and_memories(self.device(), old_entry.image, [old_entry.memory]);
            old_entry.id
        });
        Ok((slot_index, image, evicted_staging_id))
    }
}

fn validate_foreign_copy_spec(desc: &TransferDmabufDesc<'_>) -> Result<u64, GpuError> {
    if desc.width == 0 || desc.height == 0 {
        return Err(GpuError::ScanoutTarget(
            "foreign copy dimensions must be non-zero".to_owned(),
        ));
    }
    select_foreign_copy_linear_pitch(desc.width, desc.fourcc).ok_or_else(|| {
        GpuError::ScanoutTarget(format!(
            "unsupported foreign copy fourcc {:#x}",
            desc.fourcc
        ))
    })
}
