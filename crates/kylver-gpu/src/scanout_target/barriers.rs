// SPDX-License-Identifier: MIT

use super::{ScanoutSlot, VulkanHostContext, VulkanInteropHandles};
use crate::client_import::{
    ImportedClientTexture, build_external_queue_acquire_barrier,
    build_external_queue_release_barrier, collect_unique_dmabuf_images,
};
use ash::vk;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanoutContents {
    Discard,
    Preserve,
}

impl ScanoutContents {
    const fn old_layout(self) -> vk::ImageLayout {
        match self {
            Self::Discard => vk::ImageLayout::UNDEFINED,
            Self::Preserve => vk::ImageLayout::GENERAL,
        }
    }

    fn of_slot(slot: &ScanoutSlot) -> Self {
        if slot.has_defined_contents() {
            Self::Preserve
        } else {
            Self::Discard
        }
    }
}

pub fn scanout_acquire_barrier(
    image: vk::Image,
    queue_family_index: u32,
    contents: ScanoutContents,
) -> vk::ImageMemoryBarrier<'static> {
    build_scanout_acquire_barrier(
        image,
        vk::QUEUE_FAMILY_FOREIGN_EXT,
        queue_family_index,
        contents,
    )
}

pub fn scanout_release_barrier(
    image: vk::Image,
    queue_family_index: u32,
) -> vk::ImageMemoryBarrier<'static> {
    build_scanout_release_barrier(image, vk::QUEUE_FAMILY_FOREIGN_EXT, queue_family_index)
}

fn scanout_barrier(image: vk::Image, src_qf: u32, dst_qf: u32) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .src_queue_family_index(src_qf)
        .dst_queue_family_index(dst_qf)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })
}

fn acquire_families(external_queue_family: u32, local_queue_family: u32) -> (u32, u32) {
    if external_queue_family == vk::QUEUE_FAMILY_IGNORED {
        (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
    } else {
        (external_queue_family, local_queue_family)
    }
}

pub(super) fn build_scanout_acquire_barrier(
    image: vk::Image,
    external_queue_family: u32,
    local_queue_family: u32,
    contents: ScanoutContents,
) -> vk::ImageMemoryBarrier<'static> {
    let (src_qf, dst_qf) = acquire_families(external_queue_family, local_queue_family);
    scanout_barrier(image, src_qf, dst_qf)
        .src_access_mask(vk::AccessFlags::empty())
        .dst_access_mask(
            vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        )
        .old_layout(contents.old_layout())
        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
}

pub(super) fn build_scanout_release_barrier(
    image: vk::Image,
    external_queue_family: u32,
    local_queue_family: u32,
) -> vk::ImageMemoryBarrier<'static> {
    let (dst_qf, src_qf) = acquire_families(external_queue_family, local_queue_family);
    scanout_barrier(image, src_qf, dst_qf)
        .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
        .dst_access_mask(vk::AccessFlags::empty())
        .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .new_layout(vk::ImageLayout::GENERAL)
}

fn select_external_queue_family(ctx: &VulkanHostContext) -> u32 {
    if ctx.supports_dmabuf_export() {
        if ctx.capabilities().supports_queue_family_foreign {
            vk::QUEUE_FAMILY_FOREIGN_EXT
        } else {
            vk::QUEUE_FAMILY_EXTERNAL
        }
    } else {
        vk::QUEUE_FAMILY_IGNORED
    }
}

#[derive(Debug)]
pub(super) struct CompositedBarrierBatch {
    pub(super) src_stage_mask: vk::PipelineStageFlags,
    pub(super) dst_stage_mask: vk::PipelineStageFlags,
    pub(super) barriers: Vec<vk::ImageMemoryBarrier<'static>>,
}

fn skip_client(img: vk::Image, scanout_img: Option<vk::Image>, seen_client: &[vk::Image]) -> bool {
    img == vk::Image::null() || scanout_img == Some(img) || seen_client.contains(&img)
}

pub(super) fn build_composited_acquire_barriers(
    scanout: Option<(vk::Image, ScanoutContents)>,
    client_images: &[vk::Image],
    external_qf: u32,
    local_qf: u32,
) -> Option<CompositedBarrierBatch> {
    let scanout = scanout.filter(|&(img, _)| img != vk::Image::null());
    let scanout_img = scanout.map(|(img, _)| img);
    let mut dst_stage_mask = vk::PipelineStageFlags::empty();
    let mut barriers = Vec::with_capacity(usize::from(scanout_img.is_some()) + client_images.len());
    let mut seen_client: Vec<vk::Image> = Vec::with_capacity(client_images.len());

    if let Some((img, contents)) = scanout {
        dst_stage_mask |= vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
        barriers.push(build_scanout_acquire_barrier(
            img,
            external_qf,
            local_qf,
            contents,
        ));
    }

    for &img in client_images {
        if skip_client(img, scanout_img, &seen_client) {
            continue;
        }
        seen_client.push(img);
        dst_stage_mask |=
            vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER;
        barriers.push(build_external_queue_acquire_barrier(
            img,
            external_qf,
            local_qf,
        ));
    }

    if barriers.is_empty() {
        return None;
    }

    Some(CompositedBarrierBatch {
        src_stage_mask: vk::PipelineStageFlags::TOP_OF_PIPE,
        dst_stage_mask,
        barriers,
    })
}

pub(super) fn build_composited_release_barriers(
    scanout_image: Option<vk::Image>,
    client_images: &[vk::Image],
    external_qf: u32,
    local_qf: u32,
) -> Option<CompositedBarrierBatch> {
    let scanout_img = scanout_image.filter(|&img| img != vk::Image::null());
    let mut src_stage_mask = vk::PipelineStageFlags::empty();
    let mut barriers = Vec::with_capacity(usize::from(scanout_img.is_some()) + client_images.len());
    let mut seen_client: Vec<vk::Image> = Vec::with_capacity(client_images.len());

    for &img in client_images {
        if skip_client(img, scanout_img, &seen_client) {
            continue;
        }
        seen_client.push(img);
        src_stage_mask |=
            vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER;
        barriers.push(build_external_queue_release_barrier(
            img,
            external_qf,
            local_qf,
        ));
    }

    if let Some(img) = scanout_img {
        src_stage_mask |= vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
        barriers.push(build_scanout_release_barrier(img, external_qf, local_qf));
    }

    if barriers.is_empty() {
        return None;
    }

    Some(CompositedBarrierBatch {
        src_stage_mask,
        dst_stage_mask: vk::PipelineStageFlags::BOTTOM_OF_PIPE,
        barriers,
    })
}

#[expect(
    unsafe_code,
    reason = "recording a batched Vulkan image memory barrier into a wgpu CommandEncoder requires unsafe as_hal_mut, raw_handle, and vkCmdPipelineBarrier"
)]
fn record_barrier_batch(
    interop: &VulkanInteropHandles,
    encoder: &mut wgpu::CommandEncoder,
    batch: &CompositedBarrierBatch,
) -> bool {
    if batch.barriers.is_empty() {
        return false;
    }

    let record = |hal_enc: Option<&mut wgpu_hal::vulkan::CommandEncoder>| -> bool {
        let Some(hal_enc) = hal_enc else {
            return false;
        };
        // SAFETY: `hal_enc` is open in recording state via `wgpu-core`'s `as_hal_mut`; we never
        // manually destroy the returned command buffer.
        let cmd_buf = unsafe { hal_enc.raw_handle() };
        if cmd_buf == vk::CommandBuffer::null() {
            return false;
        }
        // SAFETY: `cmd_buf` is a live recording command buffer on `interop.device()`, all stage
        // masks match the access masks of `batch.barriers`, and every `VkImage` in `batch.barriers`
        // is alive for the duration of this borrow.
        unsafe {
            interop.device().cmd_pipeline_barrier(
                cmd_buf,
                batch.src_stage_mask,
                batch.dst_stage_mask,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &batch.barriers,
            );
        }
        true
    };

    // SAFETY: `encoder` was created on `ctx.device()` and is open for recording. `record` does not
    // destroy or reset the underlying Vulkan command encoder or command buffer.
    unsafe { encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(record) }
}

pub fn record_scanout_acquire(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: &ScanoutSlot,
) -> bool {
    record_composited_acquire_barriers(ctx, encoder, Some(slot), &[])
}

pub fn record_scanout_release(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: &ScanoutSlot,
) -> bool {
    record_composited_release_barriers(ctx, encoder, Some(slot), &[])
}

pub fn record_composited_acquire_barriers(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: Option<&ScanoutSlot>,
    client_textures: &[&ImportedClientTexture],
) -> bool {
    BarrierPhase::Acquire
        .prepare(ctx, slot, client_textures)
        .is_some_and(|prepared| prepared.record(encoder))
}

pub fn record_composited_release_barriers(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: Option<&ScanoutSlot>,
    client_textures: &[&ImportedClientTexture],
) -> bool {
    let recorded = BarrierPhase::Release
        .prepare(ctx, slot, client_textures)
        .is_some_and(|prepared| prepared.record(encoder));
    BarrierPhase::Release.finish(slot, recorded);
    recorded
}

#[must_use]
pub fn encode_composited_acquire_barriers(
    ctx: &VulkanHostContext,
    slot: Option<&ScanoutSlot>,
    client_textures: &[&ImportedClientTexture],
) -> Option<wgpu::CommandBuffer> {
    BarrierPhase::Acquire.encode(ctx, slot, client_textures)
}

#[must_use]
pub fn encode_composited_release_barriers(
    ctx: &VulkanHostContext,
    slot: Option<&ScanoutSlot>,
    client_textures: &[&ImportedClientTexture],
) -> Option<wgpu::CommandBuffer> {
    BarrierPhase::Release.encode(ctx, slot, client_textures)
}

struct PreparedBarriers<'a> {
    interop: &'a VulkanInteropHandles,
    batch: CompositedBarrierBatch,
}

impl PreparedBarriers<'_> {
    fn record(&self, encoder: &mut wgpu::CommandEncoder) -> bool {
        record_barrier_batch(self.interop, encoder, &self.batch)
    }
}

#[derive(Clone, Copy)]
enum BarrierPhase {
    Acquire,
    Release,
}

impl BarrierPhase {
    fn prepare<'a>(
        self,
        ctx: &'a VulkanHostContext,
        slot: Option<&ScanoutSlot>,
        client_textures: &[&ImportedClientTexture],
    ) -> Option<PreparedBarriers<'a>> {
        if ctx.gpu_lost() {
            return None;
        }
        let interop = ctx.interop()?;
        let client_images = collect_unique_dmabuf_images(client_textures);
        let external_qf = select_external_queue_family(ctx);
        let local_qf = interop.queue_family_index();
        let batch = match self {
            Self::Acquire => build_composited_acquire_barriers(
                slot.map(|s| (s.raw_image(), ScanoutContents::of_slot(s))),
                &client_images,
                external_qf,
                local_qf,
            ),
            Self::Release => build_composited_release_barriers(
                slot.map(ScanoutSlot::raw_image),
                &client_images,
                external_qf,
                local_qf,
            ),
        }?;
        Some(PreparedBarriers { interop, batch })
    }

    fn finish(self, slot: Option<&ScanoutSlot>, recorded: bool) {
        if let (Self::Release, true, Some(slot)) = (self, recorded, slot) {
            slot.mark_contents_defined();
        }
    }

    fn encode(
        self,
        ctx: &VulkanHostContext,
        slot: Option<&ScanoutSlot>,
        client_textures: &[&ImportedClientTexture],
    ) -> Option<wgpu::CommandBuffer> {
        let prepared = self.prepare(ctx, slot, client_textures)?;
        let label = match self {
            Self::Acquire => "kylver-composited-acquire-barriers",
            Self::Release => "kylver-composited-release-barriers",
        };
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        let recorded = prepared.record(&mut encoder);
        self.finish(slot, recorded);
        recorded.then(|| encoder.finish())
    }
}

#[must_use]
pub fn encode_scanout_acquire(
    ctx: &VulkanHostContext,
    slot: &ScanoutSlot,
) -> Option<wgpu::CommandBuffer> {
    encode_composited_acquire_barriers(ctx, Some(slot), &[])
}

#[must_use]
pub fn encode_scanout_release(
    ctx: &VulkanHostContext,
    slot: &ScanoutSlot,
) -> Option<wgpu::CommandBuffer> {
    encode_composited_release_barriers(ctx, Some(slot), &[])
}

pub fn transition_texture_to_color_target(
    encoder: &mut wgpu::CommandEncoder,
    texture: &wgpu::Texture,
) {
    if !texture
        .usage()
        .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
    {
        return;
    }
    encoder.transition_resources(
        std::iter::empty(),
        std::iter::once(wgpu::TextureTransition {
            texture,
            selector: None,
            state: wgpu::TextureUses::COLOR_TARGET,
        }),
    );
}

#[must_use]
pub fn encode_scanout_restore_color_target(
    ctx: &VulkanHostContext,
    slot: &ScanoutSlot,
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() {
        return None;
    }
    let texture = slot.texture();
    if !texture
        .usage()
        .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
    {
        return None;
    }
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-scanout-restore-color-layout"),
        });
    transition_texture_to_color_target(&mut encoder, texture);
    Some(encoder.finish())
}
