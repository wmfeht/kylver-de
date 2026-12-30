// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicBool, Ordering};

use ash::vk;
use tracing::debug;

use super::panel::{
    VkImageGuard, VkMemoryGuard, allocate_panel_memory, create_exportable_image, export_panel_fd,
    panel_layout,
};
use super::{ExportedDmabuf, wgpu_format_to_vk_and_drm};
use crate::device::VulkanHostContext;
use crate::device::external_image::{
    ExternalVkImage, resolve_external_queue_family, wrap_external_vk_image,
};
use crate::error::GpuError;
use crate::wgpu;

pub const HDR_SCENE_SLOT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

pub struct ExportedHdrSceneSlot {
    // Field order is load-bearing: `view` MUST drop before `texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    raw_image: vk::Image,
    dmabuf: ExportedDmabuf,
    slot_key: u64,
    generation: u64,
    contents_defined: AtomicBool,
}

impl std::fmt::Debug for ExportedHdrSceneSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportedHdrSceneSlot")
            .field("slot_key", &self.slot_key)
            .field("generation", &self.generation)
            .field("width", &self.dmabuf.width)
            .field("height", &self.dmabuf.height)
            .field("modifier", &format_args!("{:#x}", self.dmabuf.modifier))
            .field("contents_defined", &self.has_defined_contents())
            .finish_non_exhaustive()
    }
}

impl ExportedHdrSceneSlot {
    pub fn new(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        slot_key: u64,
        generation: u64,
    ) -> Result<Self, GpuError> {
        if width == 0 || height == 0 {
            return Err(GpuError::InvalidDimensions { width, height });
        }
        if !ctx.supports_dmabuf_export() {
            return Err(GpuError::DmabufExport(
                "active VulkanHostContext does not support HDR scene DMA-BUF export".to_owned(),
            ));
        }
        let interop = ctx.interop().ok_or_else(|| {
            GpuError::DmabufExport("Vulkan interop handles are unavailable".to_owned())
        })?;
        let (vk_format, fourcc) = wgpu_format_to_vk_and_drm(HDR_SCENE_SLOT_FORMAT)?;
        let (vk_image, used_drm_modifier) =
            create_exportable_image(interop, width, height, vk_format)?;

        // Declare `memory_guard` BEFORE `image_guard` so unwind destroys `VkImage` before freeing `VkDeviceMemory`.
        let mut memory_guard = VkMemoryGuard::empty(interop.device());
        let mut image_guard = VkImageGuard::new(interop.device(), vk_image);

        let vk_memory = allocate_panel_memory(interop, vk_image, &mut memory_guard)?;
        let (modifier, stride, offset) =
            panel_layout(interop, vk_image, used_drm_modifier, width, 8)?;
        let fd = export_panel_fd(interop, vk_memory)?;
        let wgpu_desc = wgpu::TextureDescriptor {
            label: Some("kylver-hdr-scene-ring-dmabuf"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: HDR_SCENE_SLOT_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let owned_image = image_guard.disarm();
        let owned_memory = memory_guard.disarm();
        let texture = wrap_external_vk_image(
            ctx,
            ExternalVkImage {
                drop_device: interop.device().clone(),
                image: owned_image,
                memories: vec![owned_memory],
                desc: &wgpu_desc,
                initial_layout: vk::ImageLayout::UNDEFINED,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let dmabuf = ExportedDmabuf {
            fd,
            width,
            height,
            stride,
            offset,
            fourcc,
            modifier,
        };
        debug!(
            slot_key,
            generation,
            width,
            height,
            stride = dmabuf.stride,
            modifier = format_args!("{:#x}", dmabuf.modifier),
            "allocated exported Rgba16Float HDR scene ring slot"
        );
        Ok(Self {
            view,
            texture,
            raw_image: owned_image,
            dmabuf,
            slot_key,
            generation,
            contents_defined: AtomicBool::new(false),
        })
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
    pub const fn dmabuf(&self) -> &ExportedDmabuf {
        &self.dmabuf
    }

    pub fn export_dmabuf(&self) -> Result<ExportedDmabuf, GpuError> {
        self.dmabuf.try_clone()
    }

    #[must_use]
    pub const fn width(&self) -> u32 {
        self.dmabuf.width
    }

    #[must_use]
    pub const fn height(&self) -> u32 {
        self.dmabuf.height
    }

    #[must_use]
    pub const fn format(&self) -> wgpu::TextureFormat {
        HDR_SCENE_SLOT_FORMAT
    }

    #[must_use]
    pub const fn slot_key(&self) -> u64 {
        self.slot_key
    }

    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub const fn matches(&self, width: u32, height: u32) -> bool {
        self.dmabuf.width == width && self.dmabuf.height == height
    }

    #[must_use]
    pub fn has_defined_contents(&self) -> bool {
        self.contents_defined.load(Ordering::Acquire)
    }

    pub fn mark_contents_defined(&self) {
        self.contents_defined.store(true, Ordering::Release);
    }

    pub fn rollback_contents_defined(&self, was_defined: bool) {
        self.contents_defined.store(was_defined, Ordering::Release);
    }
}

#[expect(
    unsafe_code,
    reason = "recording tracked foreign queue-family barriers for HDR scene ring slots requires unsafe FFI"
)]
fn record_hdr_barrier(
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

pub fn record_hdr_scene_acquire(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: &ExportedHdrSceneSlot,
) -> bool {
    if ctx.gpu_lost() || ctx.interop().is_none() || slot.raw_image() == vk::Image::null() {
        return false;
    }
    let old_layout = if slot.has_defined_contents() {
        vk::ImageLayout::GENERAL
    } else {
        vk::ImageLayout::UNDEFINED
    };
    record_hdr_barrier(
        encoder,
        slot.texture(),
        wgpu::ExternalBarrierOp::Acquire {
            src_queue: resolve_external_queue_family(ctx),
            old_layout: old_layout.as_raw() as u32,
            new_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL.as_raw() as u32,
            dst_stage: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT.as_raw(),
            dst_access: (vk::AccessFlags::COLOR_ATTACHMENT_READ
                | vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .as_raw(),
        },
    );
    true
}

pub fn record_hdr_scene_release(
    ctx: &VulkanHostContext,
    encoder: &mut wgpu::CommandEncoder,
    slot: &ExportedHdrSceneSlot,
) -> bool {
    if ctx.gpu_lost() || ctx.interop().is_none() || slot.raw_image() == vk::Image::null() {
        return false;
    }
    record_hdr_barrier(
        encoder,
        slot.texture(),
        wgpu::ExternalBarrierOp::Release {
            dst_queue: resolve_external_queue_family(ctx),
            new_layout: vk::ImageLayout::GENERAL.as_raw() as u32,
        },
    );
    slot.mark_contents_defined();
    true
}

#[must_use]
pub fn encode_hdr_scene_acquire(
    ctx: &VulkanHostContext,
    slot: &ExportedHdrSceneSlot,
) -> Option<wgpu::CommandBuffer> {
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-hdr-scene-acquire"),
        });
    record_hdr_scene_acquire(ctx, &mut encoder, slot).then(|| encoder.finish())
}

#[must_use]
pub fn encode_hdr_scene_release(
    ctx: &VulkanHostContext,
    slot: &ExportedHdrSceneSlot,
) -> Option<wgpu::CommandBuffer> {
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-hdr-scene-release"),
        });
    record_hdr_scene_release(ctx, &mut encoder, slot).then(|| encoder.finish())
}
