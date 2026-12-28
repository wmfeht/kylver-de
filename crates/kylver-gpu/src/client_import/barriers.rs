// SPDX-License-Identifier: MIT

use super::{ImportedClientTexture, VulkanHostContext, vk};
use crate::device::external_image::resolve_external_queue_family;
use crate::wgpu;

pub fn foreign_queue_acquire_barrier(
    image: vk::Image,
    queue_family_index: u32,
) -> vk::ImageMemoryBarrier<'static> {
    build_external_queue_acquire_barrier(image, vk::QUEUE_FAMILY_FOREIGN_EXT, queue_family_index)
}

pub fn foreign_queue_release_barrier(
    image: vk::Image,
    queue_family_index: u32,
) -> vk::ImageMemoryBarrier<'static> {
    build_external_queue_release_barrier(image, vk::QUEUE_FAMILY_FOREIGN_EXT, queue_family_index)
}

pub(crate) fn build_external_queue_acquire_barrier(
    image: vk::Image,
    external_queue_family: u32,
    local_queue_family: u32,
) -> vk::ImageMemoryBarrier<'static> {
    Transfer::Acquire.barrier(image, external_queue_family, local_queue_family)
}

pub(crate) fn build_external_queue_release_barrier(
    image: vk::Image,
    external_queue_family: u32,
    local_queue_family: u32,
) -> vk::ImageMemoryBarrier<'static> {
    Transfer::Release.barrier(image, external_queue_family, local_queue_family)
}

impl Transfer {
    fn barrier(
        &self,
        image: vk::Image,
        external: u32,
        local: u32,
    ) -> vk::ImageMemoryBarrier<'static> {
        let local = if external == vk::QUEUE_FAMILY_IGNORED {
            external
        } else {
            local
        };
        let barrier = vk::ImageMemoryBarrier::default()
            .image(image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            });
        match self {
            Self::Acquire => barrier
                .src_queue_family_index(external)
                .dst_queue_family_index(local)
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::SHADER_READ)
                .old_layout(vk::ImageLayout::GENERAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
            Self::Release => barrier
                .src_queue_family_index(local)
                .dst_queue_family_index(external)
                .src_access_mask(vk::AccessFlags::SHADER_READ)
                .dst_access_mask(vk::AccessFlags::empty())
                .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .new_layout(vk::ImageLayout::GENERAL),
        }
    }
}

#[cfg(test)]
pub(crate) fn collect_unique_dmabuf_images(textures: &[&ImportedClientTexture]) -> Vec<vk::Image> {
    let mut unique = Vec::with_capacity(textures.len());
    for tex in textures {
        if !tex.is_dmabuf() {
            continue;
        }
        let Some(image) = tex.raw_image() else {
            continue;
        };
        if image != vk::Image::null() && !unique.contains(&image) {
            unique.push(image);
        }
    }
    unique
}

fn collect_unique_dmabuf_textures<'a>(
    textures: &[&'a ImportedClientTexture],
) -> Vec<&'a wgpu::Texture> {
    let mut seen: Vec<vk::Image> = Vec::with_capacity(textures.len());
    let mut unique: Vec<&'a wgpu::Texture> = Vec::with_capacity(textures.len());
    for &tex in textures {
        if !tex.is_dmabuf() {
            continue;
        }
        let Some(image) = tex.raw_image() else {
            continue;
        };
        if image != vk::Image::null() && !seen.contains(&image) {
            seen.push(image);
            unique.push(tex.texture());
        }
    }
    unique
}

enum Transfer {
    Acquire,
    Release,
}

struct QueueTransfer<'a> {
    ctx: &'a VulkanHostContext,
    direction: Transfer,
}

impl<'a> QueueTransfer<'a> {
    fn new(ctx: &'a VulkanHostContext, direction: Transfer) -> Option<Self> {
        if ctx.gpu_lost() || ctx.interop().is_none() {
            return None;
        }
        Some(Self { ctx, direction })
    }

    fn record(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        textures: &[&ImportedClientTexture],
    ) -> bool {
        let unique = collect_unique_dmabuf_textures(textures);
        self.record_textures(encoder, &unique)
    }

    fn encode(&self, textures: &[&ImportedClientTexture]) -> Option<wgpu::CommandBuffer> {
        let unique = collect_unique_dmabuf_textures(textures);
        if unique.is_empty() {
            return None;
        }
        let mut encoder =
            self.ctx
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some(match self.direction {
                        Transfer::Acquire => "kylver-dmabuf-acquire-barriers",
                        Transfer::Release => "kylver-dmabuf-release-barriers",
                    }),
                });
        if self.record_textures(&mut encoder, &unique) {
            Some(encoder.finish())
        } else {
            None
        }
    }

    #[expect(
        unsafe_code,
        reason = "recording tracked DMA-BUF acquire/release barriers into Rune's CommandEncoder requires unsafe FFI"
    )]
    fn record_textures(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        unique: &[&wgpu::Texture],
    ) -> bool {
        if unique.is_empty() {
            return false;
        }
        let external_qf = resolve_external_queue_family(self.ctx);
        let shader_stages = (vk::PipelineStageFlags::FRAGMENT_SHADER
            | vk::PipelineStageFlags::COMPUTE_SHADER)
            .as_raw();
        let op = match self.direction {
            Transfer::Acquire => wgpu::ExternalBarrierOp::Acquire {
                src_queue: external_qf,
                old_layout: vk::ImageLayout::GENERAL.as_raw() as u32,
                new_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL.as_raw() as u32,
                dst_stage: shader_stages,
                dst_access: vk::AccessFlags::SHADER_READ.as_raw(),
            },
            Transfer::Release => wgpu::ExternalBarrierOp::Release {
                dst_queue: external_qf,
                new_layout: vk::ImageLayout::GENERAL.as_raw() as u32,
            },
        };
        for &texture in unique {
            // SAFETY: Each `texture` is a live imported external DMA-BUF texture on `ctx.device()`
            // and `op` matches its foreign-queue ownership state.
            unsafe {
                encoder.record_external_image_barrier(texture, op);
            }
        }
        true
    }
}

pub fn record_foreign_queue_acquire(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    textures: &[&ImportedClientTexture],
) -> bool {
    QueueTransfer::new(ctx, Transfer::Acquire)
        .is_some_and(|transfer| transfer.record(encoder, textures))
}

pub fn record_foreign_queue_release(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    textures: &[&ImportedClientTexture],
) -> bool {
    QueueTransfer::new(ctx, Transfer::Release)
        .is_some_and(|transfer| transfer.record(encoder, textures))
}

#[must_use]
pub fn encode_foreign_queue_acquire(
    ctx: &VulkanHostContext,
    textures: &[&ImportedClientTexture],
) -> Option<wgpu::CommandBuffer> {
    QueueTransfer::new(ctx, Transfer::Acquire)?.encode(textures)
}

#[must_use]
pub fn encode_foreign_queue_release(
    ctx: &VulkanHostContext,
    textures: &[&ImportedClientTexture],
) -> Option<wgpu::CommandBuffer> {
    QueueTransfer::new(ctx, Transfer::Release)?.encode(textures)
}
