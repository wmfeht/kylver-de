// SPDX-License-Identifier: MIT

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use ash::vk;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use tracing::warn;

use super::blit::{TransferCopyMode, select_transfer_copy_mode};
use super::context::{LinearImageSpec, TransferDmabufDesc, VulkanTransferContext};
use super::staging_alloc::allocate_staging_slot;
use crate::client_import::DmabufPlaneDesc;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::ExportedDmabuf;
use crate::error::GpuError;
use crate::format_table::{
    ClientFormatInfo, DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888,
    DRM_FORMAT_XRGB2101010, fourcc_to_client_format,
};

pub const STAGING_ROW_PITCH_ALIGN: u64 = 256;
pub const DEFAULT_STAGING_SLOT_COUNT: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StagingAllocationSide {
    RenderLinear,
    DisplayHostVisible,
}

#[must_use]
pub const fn align_linear_row_pitch(width: u32, bytes_per_pixel: u32) -> u64 {
    let min_pitch = (width as u64).saturating_mul(bytes_per_pixel as u64);
    if min_pitch == 0 {
        return STAGING_ROW_PITCH_ALIGN;
    }
    let rem = min_pitch % STAGING_ROW_PITCH_ALIGN;
    if rem == 0 {
        min_pitch
    } else {
        min_pitch.saturating_add(STAGING_ROW_PITCH_ALIGN - rem)
    }
}

pub fn build_linear_staging_plane_layout(row_pitch: u64) -> vk::SubresourceLayout {
    // Vulkan spec requires `pPlaneLayouts[i].size = 0` in `VkImageDrmFormatModifierExplicitCreateInfoEXT`.
    vk::SubresourceLayout {
        offset: 0,
        size: 0,
        row_pitch,
        array_pitch: 0,
        depth_pitch: 0,
    }
}

#[must_use]
pub const fn choose_staging_allocation_side(
    render_explicit_pitch_ok: bool,
) -> StagingAllocationSide {
    if render_explicit_pitch_ok {
        StagingAllocationSide::RenderLinear
    } else {
        StagingAllocationSide::DisplayHostVisible
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StagingFormatRequest<'a> {
    pub render_fourccs: &'a [u32],
    pub display_fourccs: &'a [u32],
    pub hdr_enabled: bool,
    pub supports_graphics_blit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StagingFormatChoice {
    pub render_fourcc: u32,
    pub display_fourcc: u32,
    pub needs_mutable_format: bool,
    pub copy_mode: TransferCopyMode,
}

pub fn select_staging_fourcc(
    req: StagingFormatRequest<'_>,
    has_transfer_src: impl Fn(u32) -> bool,
) -> Option<StagingFormatChoice> {
    let preferred: &[u32] = if req.hdr_enabled {
        // Prefer non-swapped AB30/XB30 before XR30/AR30 to avoid MUTABLE_FORMAT.
        &[
            DRM_FORMAT_XBGR2101010,
            DRM_FORMAT_ABGR2101010,
            DRM_FORMAT_XRGB2101010,
            DRM_FORMAT_ARGB2101010,
        ]
    } else {
        &[
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_ARGB8888,
            DRM_FORMAT_XBGR8888,
            DRM_FORMAT_ABGR8888,
        ]
    };

    if let Some(exact) = find_exact_shared_staging_format(preferred, req, &has_transfer_src) {
        return Some(exact);
    }
    if !req.supports_graphics_blit {
        return None;
    }
    find_blit_staging_format(preferred, req, &has_transfer_src)
}

fn format_passes_transfer_src(fourcc: u32, has_transfer_src: &impl Fn(u32) -> bool) -> bool {
    let Some(info) = fourcc_to_client_format(fourcc) else {
        return false;
    };
    if info.swaps_red_blue() {
        // XR30/AR30 require MUTABLE_FORMAT between A2R10G10B10 and A2B10G10R10; verify
        // TRANSFER_SRC on both formats to satisfy VUID-VkImageViewCreateInfo-usage-02274.
        has_transfer_src(fourcc) && has_transfer_src(DRM_FORMAT_ABGR2101010)
    } else {
        has_transfer_src(fourcc)
    }
}

fn needs_mutable_for_fourcc(fourcc: u32) -> bool {
    fourcc_to_client_format(fourcc).is_some_and(|i| i.swaps_red_blue())
}

fn find_exact_shared_staging_format(
    preferred: &[u32],
    req: StagingFormatRequest<'_>,
    has_transfer_src: &impl Fn(u32) -> bool,
) -> Option<StagingFormatChoice> {
    preferred.iter().copied().find_map(|fourcc| {
        let shared = req.render_fourccs.contains(&fourcc) && req.display_fourccs.contains(&fourcc);
        if !shared || !format_passes_transfer_src(fourcc, has_transfer_src) {
            return None;
        }
        Some(StagingFormatChoice {
            render_fourcc: fourcc,
            display_fourcc: fourcc,
            needs_mutable_format: needs_mutable_for_fourcc(fourcc),
            copy_mode: TransferCopyMode::CopyImage,
        })
    })
}

fn match_blit_display_fourcc(
    r_fourcc: u32,
    preferred: &[u32],
    display_fourccs: &[u32],
) -> Option<StagingFormatChoice> {
    preferred
        .iter()
        .copied()
        .filter(|d| display_fourccs.contains(d))
        .find_map(|d_fourcc| {
            let copy_mode = select_transfer_copy_mode(r_fourcc, d_fourcc, true).ok()?;
            Some(StagingFormatChoice {
                render_fourcc: r_fourcc,
                display_fourcc: d_fourcc,
                needs_mutable_format: needs_mutable_for_fourcc(r_fourcc),
                copy_mode,
            })
        })
}

fn find_blit_staging_format(
    preferred: &[u32],
    req: StagingFormatRequest<'_>,
    has_transfer_src: &impl Fn(u32) -> bool,
) -> Option<StagingFormatChoice> {
    preferred
        .iter()
        .copied()
        .filter(|&r| {
            req.render_fourccs.contains(&r) && format_passes_transfer_src(r, has_transfer_src)
        })
        .find_map(|r| match_blit_display_fourcc(r, preferred, req.display_fourccs))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncFdPollStatus {
    Ready,
    Pending,
    ErrorOrHangup,
}

#[must_use]
pub fn poll_sync_fd_status(fd: BorrowedFd<'_>) -> SyncFdPollStatus {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let Ok(ready_count) = poll(&mut fds, Some(&zero)) else {
        return SyncFdPollStatus::ErrorOrHangup;
    };
    if ready_count == 0 {
        return SyncFdPollStatus::Pending;
    }
    let revents = fds[0].revents();
    if revents.intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
        SyncFdPollStatus::ErrorOrHangup
    } else if revents.contains(PollFlags::IN) {
        SyncFdPollStatus::Ready
    } else {
        SyncFdPollStatus::Pending
    }
}

#[derive(Debug)]
pub enum StagingReuseAction {
    ReadyToOverwrite,
    WaitInExplicitSync(OwnedFd),
    InvalidateSlot,
}

#[must_use]
pub fn evaluate_staging_reuse(
    d_done_sync_fd: Option<OwnedFd>,
    d_device_lost: bool,
) -> StagingReuseAction {
    if d_device_lost {
        return StagingReuseAction::InvalidateSlot;
    }
    let Some(fd) = d_done_sync_fd else {
        return StagingReuseAction::ReadyToOverwrite;
    };
    match poll_sync_fd_status(fd.as_fd()) {
        SyncFdPollStatus::Ready => StagingReuseAction::ReadyToOverwrite,
        SyncFdPollStatus::Pending => StagingReuseAction::WaitInExplicitSync(fd),
        SyncFdPollStatus::ErrorOrHangup => StagingReuseAction::InvalidateSlot,
    }
}

pub struct CrossGpuStagingSlot {
    staging_key: u64,
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    raw_image: vk::Image,
    exported: ExportedDmabuf,
    format_info: ClientFormatInfo,
    row_pitch: u64,
    allocation_side: StagingAllocationSide,
    d_done_sync_fd: Option<OwnedFd>,
    contents_defined: bool,
}

pub(super) struct StagingSlotParts {
    pub(super) staging_key: u64,
    pub(super) view: wgpu::TextureView,
    pub(super) texture: wgpu::Texture,
    pub(super) raw_image: vk::Image,
    pub(super) exported: ExportedDmabuf,
    pub(super) format_info: ClientFormatInfo,
    pub(super) row_pitch: u64,
    pub(super) allocation_side: StagingAllocationSide,
}

impl CrossGpuStagingSlot {
    pub(super) fn from_parts(parts: StagingSlotParts) -> Self {
        Self {
            staging_key: parts.staging_key,
            view: parts.view,
            texture: parts.texture,
            raw_image: parts.raw_image,
            exported: parts.exported,
            format_info: parts.format_info,
            row_pitch: parts.row_pitch,
            allocation_side: parts.allocation_side,
            d_done_sync_fd: None,
            contents_defined: false,
        }
    }

    #[must_use]
    pub const fn staging_key(&self) -> u64 {
        self.staging_key
    }

    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    #[must_use]
    pub const fn texture(&self) -> &wgpu::Texture {
        &self.texture
    }

    #[must_use]
    pub const fn raw_image(&self) -> vk::Image {
        self.raw_image
    }

    #[must_use]
    pub const fn exported_dmabuf(&self) -> &ExportedDmabuf {
        &self.exported
    }

    #[must_use]
    pub const fn format_info(&self) -> ClientFormatInfo {
        self.format_info
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.exported.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.exported.height
    }

    #[must_use]
    pub const fn row_pitch(&self) -> u64 {
        self.row_pitch
    }

    #[must_use]
    pub const fn allocation_side(&self) -> StagingAllocationSide {
        self.allocation_side
    }

    #[must_use]
    pub const fn contents_defined(&self) -> bool {
        self.contents_defined
    }

    pub const fn mark_contents_defined(&mut self) {
        self.contents_defined = true;
    }

    #[must_use]
    pub fn encode_acquire_on_render(
        &self,
        render_ctx: &VulkanHostContext,
    ) -> Option<wgpu::CommandBuffer> {
        super::barriers::encode_staging_acquire_on_render(render_ctx, self.raw_image)
    }

    #[must_use]
    pub fn encode_release_on_render(
        &self,
        render_ctx: &VulkanHostContext,
    ) -> Option<wgpu::CommandBuffer> {
        super::barriers::encode_staging_release_on_render(render_ctx, self.raw_image)
    }

    pub fn with_dmabuf_desc<R>(&self, f: impl FnOnce(&TransferDmabufDesc<'_>) -> R) -> R {
        let planes = [DmabufPlaneDesc {
            fd: self.exported.fd.as_fd(),
            offset: self.exported.offset,
            stride: self.exported.stride,
        }];
        let desc = TransferDmabufDesc {
            width: self.exported.width,
            height: self.exported.height,
            fourcc: self.exported.fourcc,
            modifier: self.exported.modifier,
            planes: &planes,
        };
        f(&desc)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StagingAcquireSpec {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub d_device_lost: bool,
}

pub struct StagingSlotLease {
    pub slot_index: usize,
    pub wait_d_done_fd: Option<OwnedFd>,
    pub invalidated_old_slot: bool,
}

pub struct CrossGpuStagingRing {
    slots: Vec<Option<CrossGpuStagingSlot>>,
    width: u32,
    height: u32,
    fourcc: u32,
    cursor: usize,
}

impl Default for CrossGpuStagingRing {
    fn default() -> Self {
        Self::new(DEFAULT_STAGING_SLOT_COUNT)
    }
}

impl CrossGpuStagingRing {
    #[must_use]
    pub fn new(slot_count: usize) -> Self {
        let count = slot_count.clamp(2, 4);
        let mut slots = Vec::with_capacity(count);
        slots.resize_with(count, || None);
        Self {
            slots,
            width: 0,
            height: 0,
            fourcc: 0,
            cursor: 0,
        }
    }

    #[must_use]
    pub fn slot(&self, index: usize) -> Option<&CrossGpuStagingSlot> {
        self.slots.get(index)?.as_ref()
    }

    #[must_use]
    pub fn slot_mut(&mut self, index: usize) -> Option<&mut CrossGpuStagingSlot> {
        self.slots.get_mut(index)?.as_mut()
    }

    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = None;
        }
        self.width = 0;
        self.height = 0;
        self.fourcc = 0;
        self.cursor = 0;
    }

    pub fn store_d_done_sync_fd(&mut self, index: usize, fd: Option<OwnedFd>) {
        if let Some(slot) = self.slot_mut(index) {
            slot.d_done_sync_fd = fd;
        }
    }

    fn reset_if_reconfigured(&mut self, spec: StagingAcquireSpec) {
        let same_shape =
            self.width == spec.width && self.height == spec.height && self.fourcc == spec.fourcc;
        if same_shape {
            return;
        }
        self.clear();
        self.width = spec.width;
        self.height = spec.height;
        self.fourcc = spec.fourcc;
    }

    fn guard_existing_slot(&mut self, idx: usize, d_device_lost: bool) -> (Option<OwnedFd>, bool) {
        let Some(slot) = self.slots[idx].as_mut() else {
            return (None, false);
        };
        match evaluate_staging_reuse(slot.d_done_sync_fd.take(), d_device_lost) {
            StagingReuseAction::ReadyToOverwrite => (None, false),
            StagingReuseAction::WaitInExplicitSync(fd) => (Some(fd), false),
            StagingReuseAction::InvalidateSlot => {
                warn!(
                    slot_index = idx,
                    staging_key = slot.staging_key,
                    "invalidating cross-GPU staging slot after d_done_sync_fd error/hangup or device lost"
                );
                self.slots[idx] = None;
                (None, true)
            }
        }
    }

    pub fn acquire_slot(
        &mut self,
        render_ctx: &VulkanHostContext,
        spec: StagingAcquireSpec,
        transfer_fallback: Option<&mut VulkanTransferContext>,
    ) -> Result<StagingSlotLease, GpuError> {
        if spec.width == 0 || spec.height == 0 {
            return Err(GpuError::InvalidDimensions {
                width: spec.width,
                height: spec.height,
            });
        }
        self.reset_if_reconfigured(spec);
        let idx = self.cursor % self.slots.len();
        self.cursor = (idx + 1) % self.slots.len();

        let (wait_d_done_fd, invalidated_old_slot) =
            self.guard_existing_slot(idx, spec.d_device_lost);
        if self.slots[idx].is_none() {
            let linear_spec = LinearImageSpec {
                width: spec.width,
                height: spec.height,
                fourcc: spec.fourcc,
                row_pitch: 0,
            };
            self.slots[idx] = Some(allocate_staging_slot(
                render_ctx,
                linear_spec,
                transfer_fallback,
            )?);
        }
        Ok(StagingSlotLease {
            slot_index: idx,
            wait_d_done_fd,
            invalidated_old_slot,
        })
    }
}
