// SPDX-License-Identifier: MIT

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

use ash::vk;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use tracing::warn;

use super::barriers::{CopyBarrierTargets, SlotCopyBarrierPlan, resolve_external_queue_family};
use super::context::{TransferDmabufDesc, VulkanTransferContext};
use super::damage::TransferRect;
use crate::error::GpuError;
use crate::format_table::fourcc_is_opaque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferCopyMode {
    CopyImage,
    BlitImage,
}

const fn is_unsafe_opaque_to_alpha(src_fourcc: u32, dst_fourcc: u32) -> bool {
    fourcc_is_opaque(src_fourcc) && !fourcc_is_opaque(dst_fourcc)
}

pub fn select_transfer_copy_mode(
    src_fourcc: u32,
    dst_fourcc: u32,
    supports_graphics_blit: bool,
) -> Result<TransferCopyMode, GpuError> {
    if src_fourcc == dst_fourcc {
        return Ok(TransferCopyMode::CopyImage);
    }
    if !supports_graphics_blit {
        return Err(GpuError::ScanoutTarget(format!(
            "cross-GPU format mismatch ({src_fourcc:#x} -> {dst_fourcc:#x}) requires GRAPHICS blit queue"
        )));
    }
    // Blitting opaque XR24/XB24/XR30/XB30 into alpha-bearing formats would leak undefined X bits.
    if is_unsafe_opaque_to_alpha(src_fourcc, dst_fourcc) {
        return Err(GpuError::ScanoutTarget(format!(
            "refusing vkCmdBlitImage from opaque {src_fourcc:#x} to alpha-bearing {dst_fourcc:#x}; target an opaque format"
        )));
    }
    Ok(TransferCopyMode::BlitImage)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporarySemaphoreOutcome {
    ReturnedToPool,
    DestroyedAfterSubmitFailure,
}

pub fn handle_temporary_sync_fd_submit<S, E>(
    submit_result: Result<(), E>,
    semaphore: S,
    destroy: impl FnOnce(S),
    return_to_pool: impl FnOnce(S),
) -> (Result<(), E>, TemporarySemaphoreOutcome) {
    match submit_result {
        Ok(()) => {
            return_to_pool(semaphore);
            (Ok(()), TemporarySemaphoreOutcome::ReturnedToPool)
        }
        Err(err) => {
            // Temporary SYNC_FD payload was not consumed by vkQueueSubmit; destroy rather than pool.
            destroy(semaphore);
            (
                Err(err),
                TemporarySemaphoreOutcome::DestroyedAfterSubmitFailure,
            )
        }
    }
}

pub fn wait_sync_fd_blocking(
    fd: BorrowedFd<'_>,
    timeout_ms: Option<u32>,
) -> Result<bool, GpuError> {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let timeout = timeout_ms.map(|ms| Timespec {
        tv_sec: i64::from(ms / 1000),
        tv_nsec: i64::from(ms % 1000) * 1_000_000,
    });
    let ready = poll(&mut fds, timeout.as_ref())
        .map_err(|err| GpuError::SyncObj(format!("poll on d_done_sync_fd failed: {err}")))?;
    if ready == 0 {
        return Ok(false);
    }
    let revents = fds[0].revents();
    if revents.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
        return Err(GpuError::SyncObj(format!(
            "d_done_sync_fd reported error/hangup flags: {revents:?}"
        )));
    }
    Ok(revents.contains(PollFlags::IN))
}

pub struct CopyExecutionRequest<'a> {
    pub staging_key: u64,
    pub staging_desc: &'a TransferDmabufDesc<'a>,
    pub scanout_slot_key: u64,
    pub scanout_desc: &'a TransferDmabufDesc<'a>,
    pub damage_rects: &'a [TransferRect],
    pub r_done_sync_fd: Option<OwnedFd>,
}

pub(super) struct RecordedCopySpec<'a> {
    pub(super) src_image: vk::Image,
    pub(super) dst_image: vk::Image,
    pub(super) copy_mode: TransferCopyMode,
    pub(super) rects: &'a [TransferRect],
    pub(super) barriers: SlotCopyBarrierPlan,
}

pub(super) fn handle_unsubmitted_copy_cleanup<S, F>(
    wait_sem: Option<S>,
    export_fence: F,
    destroy_sem: impl FnOnce(S),
    return_fence: impl FnOnce(F),
) {
    // TEMPORARY SYNC_FD wait semaphore must be destroyed, never returned to the idle pool.
    if let Some(sem) = wait_sem {
        destroy_sem(sem);
    }
    return_fence(export_fence);
}

impl VulkanTransferContext {
    pub fn execute_copy(
        &mut self,
        mut req: CopyExecutionRequest<'_>,
    ) -> Result<(Option<OwnedFd>, Option<OwnedFd>), GpuError> {
        if self.is_device_lost() {
            return Err(GpuError::DeviceLost);
        }
        let copy_mode = select_transfer_copy_mode(
            req.staging_desc.fourcc,
            req.scanout_desc.fourcc,
            self.supports_graphics_blit(),
        )?;
        let (src_image, dst_image, dst_initialized) = self.prepare_copy_images(&req)?;
        let wait_sem = self.import_temporary_wait_sync_fd(req.r_done_sync_fd.take())?;
        let export_fence = self.acquire_fence_or_cleanup_wait(wait_sem)?;
        let external_qf = self.external_queue_family();
        let barriers = SlotCopyBarrierPlan::build(
            CopyBarrierTargets {
                src_image,
                dst_image,
                dst_initialized,
            },
            external_qf,
            self.queue_family_index(),
        );
        self.record_copy_or_cleanup(
            &RecordedCopySpec {
                src_image,
                dst_image,
                copy_mode,
                rects: req.damage_rects,
                barriers,
            },
            wait_sem,
            export_fence,
        )?;
        self.finish_copy_submit(&req, wait_sem, export_fence)
    }

    pub(super) fn record_copy_or_cleanup(
        &mut self,
        spec: &RecordedCopySpec<'_>,
        wait_sem: Option<vk::Semaphore>,
        export_fence: vk::Fence,
    ) -> Result<(), GpuError> {
        if let Err(err) = self.record_copy_commands(spec) {
            self.cleanup_unsubmitted_copy_sync(wait_sem, export_fence);
            return Err(err);
        }
        Ok(())
    }

    pub(super) fn cleanup_unsubmitted_copy_sync(
        &mut self,
        wait_sem: Option<vk::Semaphore>,
        export_fence: vk::Fence,
    ) {
        let mut destroyed = None;
        let mut returned = None;
        handle_unsubmitted_copy_cleanup(
            wait_sem,
            export_fence,
            |sem| destroyed = Some(sem),
            |fence| returned = Some(fence),
        );
        if let Some(sem) = destroyed {
            self.destroy_semaphore(sem);
        }
        if let Some(fence) = returned {
            self.return_exportable_fence(fence);
        }
    }

    pub(super) fn external_queue_family(&self) -> u32 {
        resolve_external_queue_family(self.supports_queue_family_foreign(), true)
    }

    fn prepare_copy_images(
        &mut self,
        req: &CopyExecutionRequest<'_>,
    ) -> Result<(vk::Image, vk::Image, bool), GpuError> {
        let src_image = self.import_or_get_staging_image(req.staging_key, req.staging_desc)?;
        let dst = self.import_or_get_scanout_image(req.scanout_slot_key, req.scanout_desc)?;
        Ok((src_image, dst.raw_image(), dst.initialized))
    }

    pub(super) fn acquire_fence_or_cleanup_wait(
        &mut self,
        wait_sem: Option<vk::Semaphore>,
    ) -> Result<vk::Fence, GpuError> {
        match self.acquire_exportable_fence() {
            Ok(fence) => Ok(fence),
            Err(err) => {
                if let Some(sem) = wait_sem {
                    self.destroy_semaphore(sem);
                }
                Err(err)
            }
        }
    }

    fn finish_copy_submit(
        &mut self,
        req: &CopyExecutionRequest<'_>,
        wait_sem: Option<vk::Semaphore>,
        export_fence: vk::Fence,
    ) -> Result<(Option<OwnedFd>, Option<OwnedFd>), GpuError> {
        let slot_key = req.scanout_slot_key;
        let d_done_fd = finish_transfer_submit_and_export(self, wait_sem, export_fence, |ctx| {
            ctx.mark_scanout_initialized(slot_key);
        })?;
        let staging_dup = dup_optional_fd(d_done_fd.as_ref())?;
        Ok((d_done_fd, staging_dup))
    }

    #[expect(
        unsafe_code,
        reason = "importing a temporary SYNC_FD semaphore requires unsafe ash call"
    )]
    pub(super) fn import_temporary_wait_sync_fd(
        &mut self,
        r_done_sync_fd: Option<OwnedFd>,
    ) -> Result<Option<vk::Semaphore>, GpuError> {
        let Some(fd) = r_done_sync_fd else {
            return Ok(None);
        };
        let raw_fd = fd.as_raw_fd();
        if raw_fd == -1 {
            return Ok(None);
        }
        if !self.supports_sync_fd_semaphore() {
            let _ = wait_sync_fd_blocking(fd.as_fd(), Some(500))?;
            return Ok(None);
        }
        let sem = self.acquire_idle_semaphore()?;
        let info = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(sem)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .fd(raw_fd);
        // SAFETY: `VK_KHR_external_semaphore_fd` is enabled and `raw_fd` is valid for import.
        if let Err(err) = unsafe { self.ext_sem_fd().import_semaphore_fd(&info) } {
            self.return_idle_semaphore(sem);
            return Err(self.map_vk_err("vkImportSemaphoreFdKHR (transfer wait)", err));
        }
        let _transferred = std::mem::ManuallyDrop::new(fd);
        Ok(Some(sem))
    }

    #[expect(
        unsafe_code,
        reason = "recording transfer barriers and copy/blit commands requires unsafe ash calls"
    )]
    pub(super) fn record_copy_commands(&self, spec: &RecordedCopySpec<'_>) -> Result<(), GpuError> {
        let device = self.device();
        let cmd = self.command_buffer();
        // SAFETY: Command pool has RESET_COMMAND_BUFFER and previous submit completed.
        unsafe { device.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty()) }
            .map_err(|err| self.map_vk_err("vkResetCommandBuffer (transfer)", err))?;
        let begin_info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: `cmd` was just reset and is in initial state.
        unsafe { device.begin_command_buffer(cmd, &begin_info) }
            .map_err(|err| self.map_vk_err("vkBeginCommandBuffer (transfer)", err))?;
        let acq = [spec.barriers.src_acquire, spec.barriers.dst_acquire];
        // SAFETY: `cmd` is recording and both images are alive on `device`.
        unsafe {
            device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &acq,
            );
        }
        record_rects(device, cmd, spec);
        let rel = [spec.barriers.src_release, spec.barriers.dst_release];
        // SAFETY: `cmd` is recording and both images are alive on `device`.
        unsafe {
            device.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &rel,
            );
        }
        // SAFETY: `cmd` is in recording state.
        unsafe { device.end_command_buffer(cmd) }
            .map_err(|err| self.map_vk_err("vkEndCommandBuffer (transfer)", err))
    }

    #[expect(
        unsafe_code,
        reason = "submitting transfer command buffer requires unsafe ash::Device::queue_submit"
    )]
    pub(super) fn submit_copy_command(
        &self,
        wait_sem: Option<vk::Semaphore>,
        export_fence: vk::Fence,
    ) -> Result<(), GpuError> {
        let device = self.device();
        let cmd = self.command_buffer();
        let wait_sems: Vec<vk::Semaphore> = wait_sem.into_iter().collect();
        let wait_stages = vec![vk::PipelineStageFlags::TRANSFER; wait_sems.len()];
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&wait_sems)
            .wait_dst_stage_mask(&wait_stages)
            .command_buffers(std::slice::from_ref(&cmd));
        // SAFETY: `export_fence` is unsignaled and reset before submission.
        let _ = unsafe { device.reset_fences(std::slice::from_ref(&export_fence)) };
        // SAFETY: `cmd` is executable and all referenced handles stay live until fence signals.
        unsafe {
            device.queue_submit(
                self.raw_queue(),
                std::slice::from_ref(&submit),
                export_fence,
            )
        }
        .map_err(|err| self.map_vk_err("vkQueueSubmit (transfer)", err))
    }

    #[expect(
        unsafe_code,
        reason = "exporting SYNC_FD from a Vulkan fence requires unsafe ash call"
    )]
    pub(super) fn export_fence_sync_fd(
        &self,
        fence: vk::Fence,
    ) -> Result<Option<OwnedFd>, GpuError> {
        if !self.supports_sync_fd_fence() {
            // SAFETY: Fall back to waiting on fence when SYNC_FD fence export is unavailable.
            let _ = unsafe { self.device().wait_for_fences(&[fence], true, u64::MAX) };
            return Ok(None);
        }
        let info = vk::FenceGetFdInfoKHR::default()
            .fence(fence)
            .handle_type(vk::ExternalFenceHandleTypeFlags::SYNC_FD);
        // SAFETY: `VK_KHR_external_fence_fd` is enabled and `fence` was created exportable.
        let raw_fd = unsafe { self.ext_fence_fd().get_fence_fd(&info) }
            .map_err(|err| self.map_vk_err("vkGetFenceFdKHR (transfer)", err))?;
        if raw_fd == -1 {
            return Ok(None);
        }
        if raw_fd < -1 {
            warn!(raw_fd, "vkGetFenceFdKHR returned invalid negative fd");
            return Err(GpuError::SyncObj(format!(
                "vkGetFenceFdKHR returned invalid fd {raw_fd}"
            )));
        }
        // SAFETY: `raw_fd` is a freshly exported non-negative caller-owned sync_file FD.
        Ok(Some(unsafe { OwnedFd::from_raw_fd(raw_fd) }))
    }
}

pub(super) const fn should_return_export_fence(is_device_lost: bool) -> bool {
    !is_device_lost
}

pub(super) fn finish_transfer_submit_and_export(
    ctx: &mut VulkanTransferContext,
    wait_sem: Option<vk::Semaphore>,
    export_fence: vk::Fence,
    on_submitted: impl FnOnce(&mut VulkanTransferContext),
) -> Result<Option<OwnedFd>, GpuError> {
    let submit_res = ctx.submit_copy_command(wait_sem, export_fence);
    let res = if let Some(sem) = wait_sem {
        let (res, outcome) = handle_temporary_sync_fd_submit(submit_res, sem, |_| {}, |_| {});
        match outcome {
            TemporarySemaphoreOutcome::ReturnedToPool => ctx.return_idle_semaphore(sem),
            TemporarySemaphoreOutcome::DestroyedAfterSubmitFailure => ctx.destroy_semaphore(sem),
        }
        res
    } else {
        submit_res
    };
    if let Err(err) = res {
        if should_return_export_fence(matches!(err, GpuError::DeviceLost)) {
            ctx.return_exportable_fence(export_fence);
        }
        return Err(err);
    }
    on_submitted(ctx);
    let d_done = ctx.export_fence_sync_fd(export_fence);
    if d_done.is_err() && !matches!(d_done, Err(GpuError::DeviceLost)) {
        ctx.wait_queue_idle_unless_lost();
    }
    if should_return_export_fence(ctx.is_device_lost()) {
        ctx.return_exportable_fence(export_fence);
    }
    d_done
}

pub(super) fn dup_optional_fd(fd: Option<&OwnedFd>) -> Result<Option<OwnedFd>, GpuError> {
    let Some(fd) = fd else {
        return Ok(None);
    };
    rustix::io::fcntl_dupfd_cloexec(fd.as_fd(), 0)
        .map(Some)
        .map_err(|err| GpuError::SyncObj(format!("dup d_done_sync_fd failed: {err}")))
}

fn color_layers() -> vk::ImageSubresourceLayers {
    vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    }
}

fn record_rects(device: &ash::Device, cmd: vk::CommandBuffer, spec: &RecordedCopySpec<'_>) {
    match spec.copy_mode {
        TransferCopyMode::CopyImage => record_copy_image_rects(device, cmd, spec),
        TransferCopyMode::BlitImage => record_blit_image_rects(device, cmd, spec),
    }
}

#[expect(
    unsafe_code,
    reason = "recording vkCmdCopyImage requires unsafe ash call"
)]
fn record_copy_image_rects(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    spec: &RecordedCopySpec<'_>,
) {
    let layers = color_layers();
    let regions: Vec<vk::ImageCopy> = spec
        .rects
        .iter()
        .map(|r| {
            let offset = vk::Offset3D {
                x: i32::try_from(r.x).unwrap_or(0),
                y: i32::try_from(r.y).unwrap_or(0),
                z: 0,
            };
            vk::ImageCopy {
                src_subresource: layers,
                src_offset: offset,
                dst_subresource: layers,
                dst_offset: offset,
                extent: vk::Extent3D {
                    width: r.width,
                    height: r.height,
                    depth: 1,
                },
            }
        })
        .collect();
    // SAFETY: Both images are in TRANSFER_SRC/TRANSFER_DST_OPTIMAL with matching fourcc.
    unsafe {
        device.cmd_copy_image(
            cmd,
            spec.src_image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            spec.dst_image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &regions,
        );
    }
}

#[expect(
    unsafe_code,
    reason = "recording vkCmdBlitImage requires unsafe ash call"
)]
fn record_blit_image_rects(
    device: &ash::Device,
    cmd: vk::CommandBuffer,
    spec: &RecordedCopySpec<'_>,
) {
    let layers = color_layers();
    let regions: Vec<vk::ImageBlit> = spec
        .rects
        .iter()
        .map(|r| {
            let x0 = i32::try_from(r.x).unwrap_or(0);
            let y0 = i32::try_from(r.y).unwrap_or(0);
            let x1 = i32::try_from(r.x.saturating_add(r.width)).unwrap_or(x0);
            let y1 = i32::try_from(r.y.saturating_add(r.height)).unwrap_or(y0);
            let offsets = [
                vk::Offset3D { x: x0, y: y0, z: 0 },
                vk::Offset3D { x: x1, y: y1, z: 1 },
            ];
            vk::ImageBlit {
                src_subresource: layers,
                src_offsets: offsets,
                dst_subresource: layers,
                dst_offsets: offsets,
            }
        })
        .collect();
    // SAFETY: Blit path only runs on a GRAPHICS-capable queue with compatible layouts.
    unsafe {
        device.cmd_blit_image(
            cmd,
            spec.src_image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            spec.dst_image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &regions,
            vk::Filter::NEAREST,
        );
    }
}
