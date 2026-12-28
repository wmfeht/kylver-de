// SPDX-License-Identifier: MIT

use ash::vk::{self, Handle};

use super::VulkanHostContext;
use crate::wgpu;

#[must_use]
pub(crate) fn resolve_external_queue_family(ctx: &VulkanHostContext) -> wgpu::ExternalQueueFamily {
    if !ctx.supports_dmabuf_export() {
        return wgpu::ExternalQueueFamily::Ignored;
    }
    if ctx.capabilities().supports_queue_family_foreign {
        wgpu::ExternalQueueFamily::Foreign
    } else {
        wgpu::ExternalQueueFamily::External
    }
}

pub(crate) struct ExternalVkImage<'a> {
    pub(crate) drop_device: ash::Device,
    pub(crate) image: vk::Image,
    pub(crate) memories: Vec<vk::DeviceMemory>,
    pub(crate) desc: &'a wgpu::TextureDescriptor<'a>,
    pub(crate) initial_layout: vk::ImageLayout,
}

#[expect(
    unsafe_code,
    reason = "wrapping an external VkImage into Rune's direct Vulkan backend and deferring image/memory destruction requires unsafe FFI calls"
)]
pub(crate) fn wrap_external_vk_image(
    ctx: &VulkanHostContext,
    spec: ExternalVkImage<'_>,
) -> wgpu::Texture {
    let ExternalVkImage {
        drop_device,
        image: owned_image,
        memories: owned_memories,
        desc,
        initial_layout,
    } = spec;
    let drop_callback: Box<dyn FnOnce() + Send + Sync> = Box::new(move || {
        // SAFETY: Rune invokes `drop_callback` strictly after all GPU submissions referencing
        // `owned_image` have completed. Destroy the image before freeing bound plane memories.
        unsafe { drop_device.destroy_image(owned_image, None) };
        for memory in owned_memories {
            // SAFETY: `owned_image` was just destroyed and `memory` was bound exclusively to it
            // on `drop_device`.
            unsafe { drop_device.free_memory(memory, None) };
        }
    });
    let rune_image = wgpu::vk::Image::from_raw(owned_image.as_raw());
    let rune_layout = wgpu::vk::ImageLayout::from_raw(initial_layout.as_raw());

    // SAFETY: `owned_image` and `owned_memories` belong to `ctx.device()`'s underlying `VkDevice`,
    // match `desc` and `initial_layout`, and are released by `drop_callback` after GPU retirement.
    unsafe {
        ctx.device().texture_from_vk_image_with_components(
            rune_image,
            desc,
            Some(drop_callback),
            wgpu::vk::ComponentMapping::default(),
            rune_layout,
        )
    }
}

#[cfg(test)]
#[expect(
    unsafe_code,
    reason = "allocating a real external VkImage for live Vulkan barrier tests requires unsafe ash calls"
)]
pub(crate) fn create_test_external_texture(
    ctx: &VulkanHostContext,
    desc: &wgpu::TextureDescriptor<'_>,
    vk_usage: vk::ImageUsageFlags,
) -> (wgpu::Texture, Option<vk::Image>) {
    let Some(interop) = ctx.interop() else {
        return (ctx.device().create_texture(desc), None);
    };
    let mut ext_mem_ci = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut img_ci = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::R8G8B8A8_UNORM)
        .extent(vk::Extent3D {
            width: desc.size.width,
            height: desc.size.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk_usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    if ctx.supports_dmabuf_export() {
        img_ci = img_ci.push_next(&mut ext_mem_ci);
    }
    // SAFETY: `interop.device()` is live and `img_ci` is valid.
    let raw_img = unsafe { interop.device().create_image(&img_ci, None) }
        .expect("create test external VkImage");
    // SAFETY: `raw_img` was just created on `interop.device()`.
    let reqs = unsafe { interop.device().get_image_memory_requirements(raw_img) };
    let mem_type = interop
        .find_memory_type_index(reqs.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|| {
            interop.find_memory_type_index(reqs.memory_type_bits, vk::MemoryPropertyFlags::empty())
        })
        .expect("find memory type for test external image");
    let alloc_ci = vk::MemoryAllocateInfo::default()
        .allocation_size(reqs.size)
        .memory_type_index(mem_type);
    // SAFETY: `alloc_ci` uses a valid memory type index and size from `reqs`.
    let raw_mem = unsafe { interop.device().allocate_memory(&alloc_ci, None) }
        .expect("allocate test external image memory");
    // SAFETY: `raw_img` and `raw_mem` belong to `interop.device()` and are unbound.
    unsafe { interop.device().bind_image_memory(raw_img, raw_mem, 0) }
        .expect("bind test external image memory");
    let tex = wrap_external_vk_image(
        ctx,
        ExternalVkImage {
            drop_device: interop.device().clone(),
            image: raw_img,
            memories: vec![raw_mem],
            desc,
            initial_layout: vk::ImageLayout::UNDEFINED,
        },
    );
    (tex, Some(raw_img))
}
