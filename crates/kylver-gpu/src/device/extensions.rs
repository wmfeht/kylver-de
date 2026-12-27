// SPDX-License-Identifier: MIT

use ash::vk;
use std::ffi::CStr;

struct Extensions<F> {
    supports_fn: F,
    vk_1_1: bool,
    names: Vec<&'static CStr>,
}

impl<F: Fn(&'static CStr) -> bool> Extensions<F> {
    fn supports(&self, name: &'static CStr) -> bool {
        (self.supports_fn)(name)
    }

    fn push(&mut self, name: &'static CStr) {
        if !self.names.contains(&name) {
            self.names.push(name);
        }
    }

    // The base external handle extensions became core in Vulkan 1.1.
    fn push_external(&mut self, base: &'static CStr, extension: &'static CStr) {
        if !self.vk_1_1 {
            self.push(base);
        }
        self.push(extension);
    }

    fn add_sync_fd(&mut self, base: &'static CStr, fd: &'static CStr) {
        let available = self.vk_1_1 || self.supports(base);
        if available && self.supports(fd) {
            self.push_external(base, fd);
        }
    }

    fn add_modifiers(&mut self, vk_1_2: bool) {
        let modifier = ash::ext::image_drm_format_modifier::NAME;
        if !self.vk_1_1 || !self.supports(modifier) {
            return;
        }
        if !vk_1_2 {
            let list = ash::khr::image_format_list::NAME;
            if !self.supports(list) {
                return;
            }
            self.push(list);
        }
        self.push(modifier);
    }
}

pub(crate) fn collect_supported_interop_extension_names(
    api_version: u32,
    supports: impl Fn(&'static CStr) -> bool,
) -> Vec<&'static CStr> {
    let is_vk_1_1 = api_version >= vk::API_VERSION_1_1;
    let mut exts = Extensions {
        supports_fn: supports,
        vk_1_1: is_vk_1_1,
        names: Vec::new(),
    };
    let memory = ash::khr::external_memory::NAME;
    let has_memory = is_vk_1_1 || exts.supports(memory);
    if has_memory && exts.supports(ash::khr::external_memory_fd::NAME) {
        exts.push_external(memory, ash::khr::external_memory_fd::NAME);
        if exts.supports(ash::ext::external_memory_dma_buf::NAME) {
            exts.push(ash::ext::external_memory_dma_buf::NAME);
        }
    }
    exts.add_modifiers(api_version >= vk::API_VERSION_1_2);
    if has_memory && exts.supports(ash::ext::queue_family_foreign::NAME) {
        exts.push_external(memory, ash::ext::queue_family_foreign::NAME);
    }
    exts.add_sync_fd(
        ash::khr::external_semaphore::NAME,
        ash::khr::external_semaphore_fd::NAME,
    );
    exts.add_sync_fd(
        ash::khr::external_fence::NAME,
        ash::khr::external_fence_fd::NAME,
    );
    exts.names
}

pub(super) fn collect_supported_interop_extensions(
    hal_adapter: &wgpu_hal::vulkan::Adapter,
) -> Vec<&'static CStr> {
    let caps = hal_adapter.physical_device_capabilities();
    let api_version = caps.properties().api_version;
    collect_supported_interop_extension_names(api_version, |name| caps.supports_extension(name))
}
