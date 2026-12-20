// SPDX-License-Identifier: MIT

use super::{
    BatchCompletion, ExportedSyncFd, GpuError, InFlightBatch, TEARDOWN_FENCE_WAIT_TIMEOUT_NS,
    TeardownMode, VulkanSyncBackend, classify_exported_sync_fd,
};
use ash::vk;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use tracing::warn;

fn sync_error(op: &str, err: vk::Result) -> GpuError {
    if err == vk::Result::ERROR_DEVICE_LOST {
        GpuError::DeviceLost
    } else {
        GpuError::SyncObj(format!("{op} failed: {err}"))
    }
}

impl VulkanSyncBackend {
    #[expect(
        unsafe_code,
        reason = "creating a SYNC_FD-exportable VkSemaphore requires unsafe ash::Device::create_semaphore"
    )]
    pub(super) fn create_exportable_semaphore(&self) -> Result<vk::Semaphore, GpuError> {
        let mut export_info = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        let create_info = vk::SemaphoreCreateInfo::default().push_next(&mut export_info);
        // SAFETY: `VK_KHR_external_semaphore_fd` is enabled on `self.device`, `SYNC_FD` support
        // was probed at pool initialization, and `export_info` stays live on the stack across the
        // `vkCreateSemaphore` call.
        unsafe { self.device.create_semaphore(&create_info, None) }
            .map_err(|err| sync_error("vkCreateSemaphore", err))
    }

    #[expect(
        unsafe_code,
        reason = "destroying a VkSemaphore requires unsafe ash::Device::destroy_semaphore"
    )]
    fn destroy_semaphore(&self, semaphore: vk::Semaphore) {
        // SAFETY: `semaphore` was created on `self.device` and is guaranteed not to be referenced
        // by any pending GPU submission (either idle/acquired, drained via fence/device wait, or
        // the device reported `VK_ERROR_DEVICE_LOST`).
        unsafe { self.device.destroy_semaphore(semaphore, None) };
    }

    #[expect(
        unsafe_code,
        reason = "creating a completion-tracking VkFence requires unsafe ash::Device::create_fence"
    )]
    pub(super) fn acquire_completion_fence(&mut self) -> Result<vk::Fence, GpuError> {
        if let Some(fence) = self.idle_fences.pop() {
            return Ok(fence);
        }
        let create_info = vk::FenceCreateInfo::default();
        // SAFETY: `self.device` is live and `create_info` has no dangling pointers.
        unsafe { self.device.create_fence(&create_info, None) }
            .map_err(|err| sync_error("vkCreateFence", err))
    }

    #[expect(
        unsafe_code,
        reason = "creating a SYNC_FD-exportable VkFence requires unsafe ash::Device::create_fence"
    )]
    pub(super) fn acquire_exportable_fence(&mut self) -> Result<vk::Fence, GpuError> {
        if let Some(fence) = self.idle_exportable_fences.pop() {
            return Ok(fence);
        }
        let mut export_info = vk::ExportFenceCreateInfo::default()
            .handle_types(vk::ExternalFenceHandleTypeFlags::SYNC_FD);
        let create_info = vk::FenceCreateInfo::default().push_next(&mut export_info);
        // SAFETY: `VK_KHR_external_fence_fd` is enabled on `self.device`, `SYNC_FD` fence export
        // was verified supported, and `export_info` lives on the stack across `vkCreateFence`.
        unsafe { self.device.create_fence(&create_info, None) }
            .map_err(|err| sync_error("vkCreateFence (exportable)", err))
    }

    #[expect(
        unsafe_code,
        reason = "checking VkFence completion status requires unsafe ash::Device::get_fence_status"
    )]
    pub(super) fn is_fence_signaled(&self, fence: vk::Fence) -> Result<bool, vk::Result> {
        // SAFETY: `fence` is a valid `VkFence` created on `self.device`.
        unsafe { self.device.get_fence_status(fence) }
    }

    #[expect(
        unsafe_code,
        reason = "resetting a completed VkFence for pool reuse requires unsafe ash::Device::reset_fences"
    )]
    pub(super) fn recycle_completion_fence(&mut self, fence: vk::Fence) {
        // SAFETY: `fence` is a valid `VkFence` on `self.device` whose queue submission has
        // already completed.
        if let Err(err) = unsafe { self.device.reset_fences(&[fence]) } {
            warn!(error = %err, "vkResetFences failed; destroying completion fence");
            self.destroy_fence(fence);
        } else {
            self.idle_fences.push(fence);
        }
    }

    #[expect(
        unsafe_code,
        reason = "resetting a completed exportable VkFence for pool reuse requires unsafe ash::Device::reset_fences"
    )]
    pub(super) fn recycle_exportable_fence(&mut self, fence: vk::Fence) {
        // SAFETY: `fence` is a valid `VkFence` on `self.device` whose queue submission has
        // already completed.
        if let Err(err) = unsafe { self.device.reset_fences(&[fence]) } {
            warn!(error = %err, "vkResetFences failed; destroying exportable fence");
            self.destroy_fence(fence);
        } else {
            self.idle_exportable_fences.push(fence);
        }
    }

    #[expect(
        unsafe_code,
        reason = "destroying a VkFence requires unsafe ash::Device::destroy_fence"
    )]
    fn destroy_fence(&self, fence: vk::Fence) {
        // SAFETY: `fence` was created on `self.device` and is guaranteed not to be referenced by
        // any pending GPU submission (either idle, signaled/drained, or `VK_ERROR_DEVICE_LOST`).
        unsafe { self.device.destroy_fence(fence, None) };
    }

    #[expect(
        unsafe_code,
        reason = "waiting on in-flight fences during pool teardown requires unsafe ash::Device::wait_for_fences"
    )]
    fn wait_fences_for_teardown(&self, fences: &[vk::Fence]) -> Result<(), vk::Result> {
        if fences.is_empty() {
            return Ok(());
        }
        // SAFETY: Every fence in `fences` is a valid `VkFence` created on `self.device`.
        unsafe {
            self.device
                .wait_for_fences(fences, true, TEARDOWN_FENCE_WAIT_TIMEOUT_NS)
        }
    }

    #[expect(
        unsafe_code,
        reason = "draining un-fenced in-flight batches during pool teardown requires unsafe ash::Device::device_wait_idle"
    )]
    fn device_wait_idle_for_teardown(&self) -> Result<(), vk::Result> {
        // SAFETY: `self.device` is a live `VkDevice` handle owned by `VulkanHostContext` (which
        // outlives `ExplicitSyncPool` per the drop-order invariant).
        unsafe { self.device.device_wait_idle() }
    }

    #[expect(
        unsafe_code,
        reason = "importing a SYNC_FD into a VkSemaphore requires unsafe vkImportSemaphoreFdKHR and OwnedFd::from_raw_fd on error"
    )]
    pub(super) fn import_sync_fd(
        &self,
        semaphore: vk::Semaphore,
        fd: OwnedFd,
    ) -> Result<(), GpuError> {
        let raw_fd = fd.into_raw_fd();
        let import_info = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(semaphore)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
            .fd(raw_fd);

        // SAFETY: `VK_KHR_external_semaphore_fd` is enabled on `self.device`, `semaphore` is an
        // idle `VkSemaphore` owned by this pool, and `raw_fd` is an open owned file descriptor
        // whose ownership transfers to Vulkan if and only if `vkImportSemaphoreFdKHR` succeeds.
        let result = unsafe { self.ext_sem_fd.import_semaphore_fd(&import_info) };
        if let Err(err) = result {
            // SAFETY: `vkImportSemaphoreFdKHR` failed, so Vulkan did not take ownership of
            // `raw_fd`; re-wrapping it in `OwnedFd` closes the descriptor once on drop without
            // leaking or double-closing.
            let _closed = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            return Err(if err == vk::Result::ERROR_DEVICE_LOST {
                GpuError::DeviceLost
            } else {
                GpuError::SyncObj(format!("vkImportSemaphoreFdKHR failed: {err}"))
            });
        }
        Ok(())
    }

    #[expect(
        unsafe_code,
        reason = "exporting a SYNC_FD from a signaled VkSemaphore requires unsafe vkGetSemaphoreFdKHR and OwnedFd::from_raw_fd"
    )]
    pub(super) fn export_semaphore_sync_fd(
        &self,
        semaphore: vk::Semaphore,
    ) -> Result<Option<OwnedFd>, GpuError> {
        let get_info = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(semaphore)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);

        // SAFETY: `VK_KHR_external_semaphore_fd` is enabled on `self.device`, `semaphore` was
        // created with `ExportSemaphoreCreateInfo(SYNC_FD)`, and a queue submission signaling
        // `semaphore` has just been submitted.
        let raw_fd = unsafe { self.ext_sem_fd.get_semaphore_fd(&get_info) }
            .map_err(|err| sync_error("vkGetSemaphoreFdKHR", err))?;

        match classify_exported_sync_fd(raw_fd, "vkGetSemaphoreFdKHR")? {
            ExportedSyncFd::AlreadySignaled => Ok(None),
            ExportedSyncFd::Fd(valid_fd) => {
                // SAFETY: `valid_fd` is a freshly exported, non-negative, caller-owned Linux
                // `sync_file` descriptor returned by `vkGetSemaphoreFdKHR`.
                Ok(Some(unsafe { OwnedFd::from_raw_fd(valid_fd) }))
            }
        }
    }

    #[expect(
        unsafe_code,
        reason = "exporting a SYNC_FD from a submitted VkFence requires unsafe vkGetFenceFdKHR and OwnedFd::from_raw_fd"
    )]
    pub(super) fn export_fence_sync_fd(
        &self,
        fence: vk::Fence,
    ) -> Result<Option<OwnedFd>, GpuError> {
        let get_info = vk::FenceGetFdInfoKHR::default()
            .fence(fence)
            .handle_type(vk::ExternalFenceHandleTypeFlags::SYNC_FD);

        // SAFETY: `VK_KHR_external_fence_fd` is enabled on `self.device`, `fence` was created
        // with `ExportFenceCreateInfo(SYNC_FD)`, and a queue submission signaling `fence` has
        // just been submitted.
        let raw_fd = unsafe { self.ext_fence_fd.get_fence_fd(&get_info) }
            .map_err(|err| sync_error("vkGetFenceFdKHR", err))?;

        match classify_exported_sync_fd(raw_fd, "vkGetFenceFdKHR")? {
            ExportedSyncFd::AlreadySignaled => Ok(None),
            ExportedSyncFd::Fd(valid_fd) => {
                // SAFETY: `valid_fd` is a freshly exported, non-negative, caller-owned Linux
                // `sync_file` descriptor returned by `vkGetFenceFdKHR`.
                Ok(Some(unsafe { OwnedFd::from_raw_fd(valid_fd) }))
            }
        }
    }

    #[expect(
        unsafe_code,
        reason = "submitting explicit sync wait/signal semaphores and fences requires unsafe ash::Device::queue_submit"
    )]
    pub(super) fn queue_submit(
        &self,
        raw_queue: vk::Queue,
        submits: &[vk::SubmitInfo<'_>],
        fence: vk::Fence,
    ) -> Result<(), GpuError> {
        // SAFETY: `raw_queue` belongs to `self.device`, all semaphores in `submits` and `fence`
        // are valid handles created on `self.device`, and callers externally synchronize queue
        // submissions on the compositor render thread.
        unsafe { self.device.queue_submit(raw_queue, submits, fence) }
            .map_err(|err| sync_error("vkQueueSubmit", err))
    }

    pub(super) fn destroy_slot(&mut self, index: usize) {
        if let Some(sem) = self.semaphores.get_mut(index).and_then(Option::take) {
            self.destroy_semaphore(sem);
        }
    }

    fn destroy_batch_handles(&mut self, batch: &InFlightBatch<BatchCompletion>) {
        match batch.completion {
            BatchCompletion::Immediate
            | BatchCompletion::WgpuSubmission(_)
            | BatchCompletion::Unfenced => {}
            BatchCompletion::VulkanFence(fence) => {
                self.destroy_fence(fence);
            }
            BatchCompletion::ExportedFencePair {
                exported,
                completion,
            } => {
                self.destroy_fence(exported);
                self.destroy_fence(completion);
            }
            BatchCompletion::ExportedFenceUnfenced(exported) => {
                self.destroy_fence(exported);
            }
        }
        for entry in &batch.slots {
            self.destroy_slot(entry.token.index);
        }
    }

    fn fence_safe_to_destroy_nonblocking(&self, fence: vk::Fence) -> bool {
        matches!(
            self.is_fence_signaled(fence),
            Ok(true) | Err(vk::Result::ERROR_DEVICE_LOST)
        )
    }

    pub(super) fn destroy_all(
        &mut self,
        non_in_flight_slots: Vec<usize>,
        in_flight_batches: &[InFlightBatch<BatchCompletion>],
        mode: TeardownMode,
    ) {
        // Step 1: Always destroy idle fences and non-in-flight (`Idle` / `Acquired`) semaphores;
        // none of these are referenced by any pending GPU submission.
        for fence in std::mem::take(&mut self.idle_fences) {
            self.destroy_fence(fence);
        }
        for fence in std::mem::take(&mut self.idle_exportable_fences) {
            self.destroy_fence(fence);
        }
        for idx in non_in_flight_slots {
            self.destroy_slot(idx);
        }
        if !in_flight_batches.is_empty() {
            match mode {
                TeardownMode::DrainAndDestroy => self.drain_batches(in_flight_batches),
                TeardownMode::GpuLostNonBlocking => {
                    let skipped_batches = self.destroy_finished(in_flight_batches);
                    if skipped_batches > 0 {
                        warn!(
                            skipped_batches,
                            "skipped destroying still-in-flight Vulkan sync handles during non-blocking reset_for_gpu_lost"
                        );
                    }
                }
            }
        }
        self.semaphores.clear();
    }

    fn drain_batches(&mut self, batches: &[InFlightBatch<BatchCompletion>]) {
        if batches
            .iter()
            .any(|batch| batch.completion.requires_device_wait())
        {
            match self.device_wait_idle_for_teardown() {
                Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST) => self.destroy_batches(batches),
                Err(err) => {
                    warn!(
                        error = %err,
                        batch_count = batches.len(),
                        "vkDeviceWaitIdle failed during ExplicitSyncPool teardown; skipping destruction of still-in-flight handles"
                    );
                }
            }
            return;
        }
        let wait_fences: Vec<_> = batches
            .iter()
            .filter_map(|batch| batch.completion.fence())
            .collect();
        match self.wait_fences_for_teardown(&wait_fences) {
            Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST) => self.destroy_batches(batches),
            Err(err) => {
                warn!(
                    error = %err,
                    fence_count = wait_fences.len(),
                    "vkWaitForFences did not complete during ExplicitSyncPool teardown; destroying only finished batches"
                );
                self.destroy_finished(batches);
            }
        }
    }

    fn destroy_batches(&mut self, batches: &[InFlightBatch<BatchCompletion>]) {
        for batch in batches {
            self.destroy_batch_handles(batch);
        }
    }

    fn destroy_finished(&mut self, batches: &[InFlightBatch<BatchCompletion>]) -> usize {
        let mut skipped_batches = 0;
        for batch in batches {
            if matches!(batch.completion, BatchCompletion::Immediate)
                || batch
                    .completion
                    .fence()
                    .is_some_and(|fence| self.fence_safe_to_destroy_nonblocking(fence))
            {
                self.destroy_batch_handles(batch);
            } else {
                skipped_batches += 1;
            }
        }
        skipped_batches
    }
}

impl BatchCompletion {
    fn requires_device_wait(&self) -> bool {
        matches!(
            self,
            BatchCompletion::WgpuSubmission(_)
                | BatchCompletion::ExportedFenceUnfenced(_)
                | BatchCompletion::Unfenced
        )
    }

    fn fence(&self) -> Option<vk::Fence> {
        match *self {
            BatchCompletion::VulkanFence(fence) => Some(fence),
            BatchCompletion::ExportedFencePair { completion, .. } => Some(completion),
            BatchCompletion::Immediate
            | BatchCompletion::WgpuSubmission(_)
            | BatchCompletion::ExportedFenceUnfenced(_)
            | BatchCompletion::Unfenced => None,
        }
    }
}
