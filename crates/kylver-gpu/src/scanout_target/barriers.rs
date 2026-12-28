// SPDX-License-Identifier: MIT

use super::{ScanoutSlot, VulkanHostContext};
use crate::client_import::ImportedClientTexture;
#[cfg(test)]
use crate::client_import::{
    build_external_queue_acquire_barrier, build_external_queue_release_barrier,
};
use crate::device::external_image::resolve_external_queue_family;
use crate::wgpu;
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

#[cfg(test)]
#[derive(Debug)]
pub(super) struct CompositedBarrierBatch {
    pub(super) src_stage_mask: vk::PipelineStageFlags,
    pub(super) dst_stage_mask: vk::PipelineStageFlags,
    pub(super) barriers: Vec<vk::ImageMemoryBarrier<'static>>,
}

fn skip_client(img: vk::Image, scanout_img: Option<vk::Image>, seen_client: &[vk::Image]) -> bool {
    img == vk::Image::null() || scanout_img == Some(img) || seen_client.contains(&img)
}

#[cfg(test)]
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

#[cfg(test)]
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
    reason = "recording tracked external/foreign queue-family barriers into Rune's CommandEncoder requires unsafe FFI"
)]
fn record_tracked_barrier(
    encoder: &mut wgpu::CommandEncoder,
    texture: &wgpu::Texture,
    op: wgpu::ExternalBarrierOp,
) {
    // SAFETY: `texture` belongs to `encoder`'s device, is single-mip/single-layer color, and
    // `op` uses valid Vulkan layout/stage/access flags matching its ownership state.
    unsafe {
        encoder.record_external_image_barrier(texture, op);
    }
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
    phase: BarrierPhase,
    external_qf: wgpu::ExternalQueueFamily,
    scanout: Option<(&'a wgpu::Texture, ScanoutContents)>,
    clients: Vec<&'a wgpu::Texture>,
}

impl PreparedBarriers<'_> {
    fn record(&self, encoder: &mut wgpu::CommandEncoder) -> bool {
        if self.scanout.is_none() && self.clients.is_empty() {
            return false;
        }
        match self.phase {
            BarrierPhase::Acquire => {
                if let Some((tex, contents)) = self.scanout {
                    record_tracked_barrier(
                        encoder,
                        tex,
                        wgpu::ExternalBarrierOp::Acquire {
                            src_queue: self.external_qf,
                            old_layout: contents.old_layout().as_raw() as u32,
                            new_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL.as_raw() as u32,
                            dst_stage: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT.as_raw(),
                            dst_access: (vk::AccessFlags::COLOR_ATTACHMENT_READ
                                | vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                                .as_raw(),
                        },
                    );
                }
                let shader_stages = (vk::PipelineStageFlags::FRAGMENT_SHADER
                    | vk::PipelineStageFlags::COMPUTE_SHADER)
                    .as_raw();
                for &tex in &self.clients {
                    record_tracked_barrier(
                        encoder,
                        tex,
                        wgpu::ExternalBarrierOp::Acquire {
                            src_queue: self.external_qf,
                            old_layout: vk::ImageLayout::GENERAL.as_raw() as u32,
                            new_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL.as_raw() as u32,
                            dst_stage: shader_stages,
                            dst_access: vk::AccessFlags::SHADER_READ.as_raw(),
                        },
                    );
                }
            }
            BarrierPhase::Release => {
                let general = vk::ImageLayout::GENERAL.as_raw() as u32;
                for &tex in &self.clients {
                    record_tracked_barrier(
                        encoder,
                        tex,
                        wgpu::ExternalBarrierOp::Release {
                            dst_queue: self.external_qf,
                            new_layout: general,
                        },
                    );
                }
                if let Some((tex, _)) = self.scanout {
                    record_tracked_barrier(
                        encoder,
                        tex,
                        wgpu::ExternalBarrierOp::Release {
                            dst_queue: self.external_qf,
                            new_layout: general,
                        },
                    );
                }
            }
        }
        true
    }
}

#[derive(Clone, Copy)]
enum BarrierPhase {
    Acquire,
    Release,
}

fn collect_unique_client_textures<'a>(
    client_textures: &[&'a ImportedClientTexture],
    scanout_img: Option<vk::Image>,
) -> Vec<&'a wgpu::Texture> {
    let mut seen_client: Vec<vk::Image> = Vec::with_capacity(client_textures.len());
    let mut clients: Vec<&'a wgpu::Texture> = Vec::with_capacity(client_textures.len());
    for &client in client_textures {
        if !client.is_dmabuf() {
            continue;
        }
        let Some(img) = client.raw_image() else {
            continue;
        };
        if skip_client(img, scanout_img, &seen_client) {
            continue;
        }
        seen_client.push(img);
        clients.push(client.texture());
    }
    clients
}

impl BarrierPhase {
    fn prepare<'a>(
        self,
        ctx: &'a VulkanHostContext,
        slot: Option<&'a ScanoutSlot>,
        client_textures: &[&'a ImportedClientTexture],
    ) -> Option<PreparedBarriers<'a>> {
        if ctx.gpu_lost() || ctx.interop().is_none() {
            return None;
        }
        let scanout_slot = slot.filter(|s| s.raw_image() != vk::Image::null());
        let clients = collect_unique_client_textures(
            client_textures,
            scanout_slot.map(ScanoutSlot::raw_image),
        );
        let scanout = scanout_slot.map(|s| (s.texture(), ScanoutContents::of_slot(s)));
        if scanout.is_none() && clients.is_empty() {
            return None;
        }
        Some(PreparedBarriers {
            phase: self,
            external_qf: resolve_external_queue_family(ctx),
            scanout,
            clients,
        })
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
