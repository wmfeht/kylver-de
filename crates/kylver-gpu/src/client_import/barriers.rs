// SPDX-License-Identifier: MIT

use super::{ImportedClientTexture, VulkanHostContext, VulkanInteropHandles, vk};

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

enum Transfer {
    Acquire,
    Release,
}

struct QueueTransfer<'a> {
    ctx: &'a VulkanHostContext,
    interop: &'a VulkanInteropHandles,
    direction: Transfer,
}

impl<'a> QueueTransfer<'a> {
    fn new(ctx: &'a VulkanHostContext, direction: Transfer) -> Option<Self> {
        if ctx.gpu_lost() {
            return None;
        }
        Some(Self {
            ctx,
            interop: ctx.interop()?,
            direction,
        })
    }

    fn record(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        textures: &[&ImportedClientTexture],
    ) -> bool {
        let unique_images = collect_unique_dmabuf_images(textures);
        self.record_images(encoder, &unique_images)
    }

    fn encode(&self, textures: &[&ImportedClientTexture]) -> Option<wgpu::CommandBuffer> {
        let ctx = self.ctx;
        let unique_images = collect_unique_dmabuf_images(textures);
        if unique_images.is_empty() {
            return None;
        }
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some(match self.direction {
                    Transfer::Acquire => "kylver-dmabuf-acquire-barriers",
                    Transfer::Release => "kylver-dmabuf-release-barriers",
                }),
            });
        if self.record_images(&mut encoder, &unique_images) {
            Some(encoder.finish())
        } else {
            None
        }
    }

    #[expect(
        unsafe_code,
        reason = "recording a DMA-BUF barrier into a wgpu CommandEncoder requires unsafe as_hal_mut, raw_handle, and vkCmdPipelineBarrier"
    )]
    fn record_images(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        unique_images: &[vk::Image],
    ) -> bool {
        let ctx = self.ctx;
        let interop = self.interop;
        if unique_images.is_empty() {
            return false;
        }

        let external_qf = select_external_queue_family(ctx);
        let local_qf = interop.queue_family_index();
        let shader_stages =
            vk::PipelineStageFlags::FRAGMENT_SHADER | vk::PipelineStageFlags::COMPUTE_SHADER;
        let (src_stage, dst_stage) = match self.direction {
            Transfer::Acquire => (vk::PipelineStageFlags::TOP_OF_PIPE, shader_stages),
            Transfer::Release => (shader_stages, vk::PipelineStageFlags::BOTTOM_OF_PIPE),
        };
        let barriers: Vec<vk::ImageMemoryBarrier<'_>> = unique_images
            .iter()
            .map(|&image| self.direction.barrier(image, external_qf, local_qf))
            .collect();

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
            // SAFETY: `cmd_buf` is a live recording command buffer on `interop.device()`,
            // `external_qf` was selected against `ctx.capabilities()`, and every unique `VkImage` in
            // `barriers` is alive for the duration of this borrow.
            unsafe {
                interop.device().cmd_pipeline_barrier(
                    cmd_buf,
                    src_stage,
                    dst_stage,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &barriers,
                );
            }
            true
        };

        // SAFETY: `encoder` was created on `ctx.device()` and is open for recording. `record` does not
        // destroy or reset the underlying Vulkan command encoder or command buffer.
        unsafe { encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(record) }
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
