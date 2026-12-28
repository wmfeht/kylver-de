// SPDX-License-Identifier: MIT

use super::{CaptureTargetAccessMode, ImportedCaptureTarget, VulkanHostContext, vk};
use crate::wgpu;

pub fn capture_dst_acquire_barrier(
    image: vk::Image,
    queue_family_index: u32,
    for_copy_dst: bool,
) -> vk::ImageMemoryBarrier<'static> {
    CaptureBarrier::foreign(queue_family_index, for_copy_dst).acquire(image)
}

pub fn capture_dst_release_barrier(
    image: vk::Image,
    queue_family_index: u32,
    from_copy_dst: bool,
) -> vk::ImageMemoryBarrier<'static> {
    CaptureBarrier::foreign(queue_family_index, from_copy_dst).release(image)
}

struct CaptureBarrier {
    external: u32,
    local: u32,
    access: vk::AccessFlags,
    layout: vk::ImageLayout,
}

impl CaptureBarrier {
    fn foreign(local: u32, copy_dst: bool) -> Self {
        Self::new(vk::QUEUE_FAMILY_FOREIGN_EXT, local, copy_dst)
    }

    fn new(external: u32, local: u32, for_copy_dst: bool) -> Self {
        let local = if external == vk::QUEUE_FAMILY_IGNORED {
            external
        } else {
            local
        };
        let (access, layout) = if for_copy_dst {
            (
                vk::AccessFlags::TRANSFER_WRITE,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            )
        } else {
            (
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            )
        };
        Self {
            external,
            local,
            access,
            layout,
        }
    }

    fn base(image: vk::Image) -> vk::ImageMemoryBarrier<'static> {
        vk::ImageMemoryBarrier::default()
            .image(image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })
    }

    fn acquire(&self, image: vk::Image) -> vk::ImageMemoryBarrier<'static> {
        Self::base(image)
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(self.access)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(self.layout)
            .src_queue_family_index(self.external)
            .dst_queue_family_index(self.local)
    }

    fn release(&self, image: vk::Image) -> vk::ImageMemoryBarrier<'static> {
        Self::base(image)
            .src_access_mask(self.access)
            .dst_access_mask(vk::AccessFlags::empty())
            .old_layout(self.layout)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(self.local)
            .dst_queue_family_index(self.external)
    }
}

#[must_use]
pub(crate) fn record_capture_target_acquire(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    target: &ImportedCaptureTarget,
) -> bool {
    record_capture_barrier(ctx, encoder, target, Transfer::Acquire)
}

#[must_use]
pub(crate) fn record_capture_target_release(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    target: &ImportedCaptureTarget,
) -> bool {
    record_capture_barrier(ctx, encoder, target, Transfer::Release)
}

enum Transfer {
    Acquire,
    Release,
}

#[expect(
    unsafe_code,
    reason = "recording a tracked capture destination barrier into Rune's CommandEncoder requires unsafe FFI"
)]
fn record_capture_barrier(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    target: &ImportedCaptureTarget,
    transfer: Transfer,
) -> bool {
    if ctx.gpu_lost() || target.raw_image == vk::Image::null() {
        return false;
    }
    if ctx.interop().is_none() {
        return false;
    }
    let for_copy_dst = matches!(target.access_mode, CaptureTargetAccessMode::CopyDst);
    let external_qf = crate::device::external_image::resolve_external_queue_family(ctx);
    let op = match transfer {
        Transfer::Acquire => {
            let (new_layout, dst_stage, dst_access) = if for_copy_dst {
                (
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::AccessFlags::TRANSFER_WRITE,
                )
            } else {
                (
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                )
            };
            wgpu::ExternalBarrierOp::Acquire {
                src_queue: external_qf,
                old_layout: vk::ImageLayout::UNDEFINED.as_raw() as u32,
                new_layout: new_layout.as_raw() as u32,
                dst_stage: dst_stage.as_raw(),
                dst_access: dst_access.as_raw(),
            }
        }
        Transfer::Release => wgpu::ExternalBarrierOp::Release {
            dst_queue: external_qf,
            new_layout: vk::ImageLayout::GENERAL.as_raw() as u32,
        },
    };
    // SAFETY: `target.texture()` is an imported external DMA-BUF texture on `ctx.device()` and
    // `op` matches its foreign-queue ownership state.
    unsafe {
        encoder.record_external_image_barrier(target.texture(), op);
    }
    true
}
