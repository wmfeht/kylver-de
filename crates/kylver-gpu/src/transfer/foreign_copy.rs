// SPDX-License-Identifier: MIT

use std::os::fd::{AsFd, OwnedFd};

use ash::vk;

use super::barriers::{CopyBarrierTargets, SlotCopyBarrierPlan};
use super::blit::{
    RecordedCopySpec, TemporarySemaphoreOutcome, TransferCopyMode, dup_optional_fd,
    handle_temporary_sync_fd_submit, wait_sync_fd_blocking,
};
use super::context::{LinearImageSpec, TransferDmabufDesc, VulkanTransferContext};
use super::context_images::{
    allocate_exported_linear_image_with_usage, destroy_image_and_memories,
};
use super::damage::TransferRect;
use super::staging::align_linear_row_pitch;
use crate::dmabuf_bridge::DRM_FORMAT_MOD_LINEAR;
use crate::error::GpuError;
use crate::format_table::fourcc_to_client_format;

const FOREIGN_COPY_WAIT_TIMEOUT_MS: u32 = 500;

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

pub struct ForeignCopyRequest<'a> {
    pub pool_key: u64,
    pub client_key: u64,
    pub client_desc: &'a TransferDmabufDesc<'a>,
    pub client_acquire_sync_fd: Option<OwnedFd>,
}

pub struct ForeignCopyResult {
    pub pool_key: u64,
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
        mut req: ForeignCopyRequest<'_>,
    ) -> Result<ForeignCopyResult, GpuError> {
        if self.is_device_lost() {
            return Err(GpuError::DeviceLost);
        }
        let desc = req.client_desc;
        let row_pitch = validate_foreign_copy_spec(desc)?;

        let src_image = self.import_or_get_staging_image(req.client_key, desc)?;
        let dst_image = self.ensure_foreign_copy_staging(
            req.pool_key,
            LinearImageSpec {
                width: desc.width,
                height: desc.height,
                fourcc: desc.fourcc,
                row_pitch,
            },
        )?;
        let wait_sem = self.import_temporary_wait_sync_fd(req.client_acquire_sync_fd.take())?;
        let export_fence = self.acquire_fence_or_cleanup_wait(wait_sem)?;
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
        self.record_copy_commands(&RecordedCopySpec {
            src_image,
            dst_image,
            copy_mode: TransferCopyMode::CopyImage,
            rects: &full_rect,
            barriers,
        })?;
        let d_copy_done_sync_fd = self.finish_foreign_copy_submit(wait_sem, export_fence)?;
        self.build_foreign_copy_result(req.pool_key, d_copy_done_sync_fd)
    }

    fn build_foreign_copy_result(
        &self,
        pool_key: u64,
        d_copy_done_sync_fd: Option<OwnedFd>,
    ) -> Result<ForeignCopyResult, GpuError> {
        let client_release_sync_fd = dup_optional_fd(d_copy_done_sync_fd.as_ref())?;
        let entry = self
            .foreign_copy_entry(pool_key)
            .expect("foreign copy staging entry just ensured");
        let dmabuf_fd = rustix::io::fcntl_dupfd_cloexec(entry.fd.as_fd(), 0).map_err(|err| {
            GpuError::DmabufExport(format!("failed to dup foreign copy linear fd: {err}"))
        })?;
        Ok(ForeignCopyResult {
            pool_key,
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
        })
    }

    pub fn store_foreign_copy_r_done_sync_fd(
        &mut self,
        pool_key: u64,
        r_done_sync_fd: Option<OwnedFd>,
    ) {
        if let Some(entry) = self.foreign_copy_entry_mut(pool_key) {
            entry.r_done_sync_fd = r_done_sync_fd;
        }
    }

    pub fn evict_foreign_copy_surface(&mut self, pool_key: u64) -> bool {
        let Some(entry) = self.remove_foreign_copy_entry(pool_key) else {
            return false;
        };
        self.wait_queue_idle_unless_lost();
        destroy_image_and_memories(self.device(), entry.image, [entry.memory]);
        true
    }

    pub fn clear_foreign_copy_pool(&mut self) {
        self.wait_queue_idle_unless_lost();
        self.drain_foreign_copy_pool();
    }

    #[must_use]
    pub fn foreign_copy_pool_len(&self) -> usize {
        self.foreign_copy_count()
    }

    fn finish_foreign_copy_submit(
        &mut self,
        wait_sem: Option<vk::Semaphore>,
        export_fence: vk::Fence,
    ) -> Result<Option<OwnedFd>, GpuError> {
        let submit_res = self.submit_copy_command(wait_sem, export_fence);
        if let Some(sem) = wait_sem {
            let (res, outcome) = handle_temporary_sync_fd_submit(submit_res, sem, |_| {}, |_| {});
            match outcome {
                TemporarySemaphoreOutcome::ReturnedToPool => self.return_idle_semaphore(sem),
                TemporarySemaphoreOutcome::DestroyedAfterSubmitFailure => {
                    self.destroy_semaphore(sem);
                }
            }
            res?;
        } else {
            submit_res?;
        }
        let d_done = self.export_fence_sync_fd(export_fence)?;
        self.return_exportable_fence(export_fence);
        Ok(d_done)
    }

    fn try_reuse_foreign_copy_staging(
        &mut self,
        pool_key: u64,
        spec: LinearImageSpec,
    ) -> Option<vk::Image> {
        let matches = self
            .foreign_copy_entry(pool_key)
            .is_some_and(|e| e.matches_spec(spec.width, spec.height, spec.fourcc));
        if !matches {
            return None;
        }
        let pending_fd = self
            .foreign_copy_entry_mut(pool_key)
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
        self.foreign_copy_entry(pool_key).map(|entry| entry.image)
    }

    fn ensure_foreign_copy_staging(
        &mut self,
        pool_key: u64,
        spec: LinearImageSpec,
    ) -> Result<vk::Image, GpuError> {
        if let Some(image) = self.try_reuse_foreign_copy_staging(pool_key, spec) {
            return Ok(image);
        }
        if let Some(old) = self.remove_foreign_copy_entry(pool_key) {
            self.wait_queue_idle_unless_lost();
            destroy_image_and_memories(self.device(), old.image, [old.memory]);
        }
        let id = self.next_linear_id();
        let usage = vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::TRANSFER_SRC;
        let (exported, image, memory) =
            allocate_exported_linear_image_with_usage(self, spec, id, usage)?;
        self.insert_foreign_copy_entry(
            pool_key,
            ForeignCopyStagingEntry {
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
            },
        );
        Ok(image)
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
