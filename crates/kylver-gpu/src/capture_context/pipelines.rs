// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::ffi::CStr;

use ash::vk;
use bytemuck::{Pod, Zeroable};
use rune_wgsl::SpvOptions;

use crate::error::GpuError;
use crate::format_table::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010,
    DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, P010StorageKind,
};

pub const HDR_COMMON_WGSL: &str = include_str!("../shaders/hdr_common.wgsl");
pub const CAPTURE_FUSED_WGSL: &str = include_str!("../shaders/capture_fused.wgsl");

pub const FUSED_COLOR_PASSTHROUGH: u32 = 0;
pub const FUSED_COLOR_HDR_TO_SDR: u32 = 1;
pub const FUSED_COLOR_HDR_TO_PQ10: u32 = 2;

pub const FUSED_FILTER_NEAREST_1TO1: u32 = 0;
pub const FUSED_FILTER_BILINEAR: u32 = 1;
pub const FUSED_FILTER_AREA_DOWNSCALE: u32 = 2;

pub const FUSED_FLAG_SWAP_RB: u32 = 1;
pub const FUSED_FLAG_FORCE_OPAQUE: u32 = 2;
pub const FUSED_FLAG_ENCODE_SRGB: u32 = 4;
pub const FUSED_FLAG_SRC_PQ10: u32 = 8;
pub const FUSED_FLAG_SRC_SWAP_RB: u32 = 16;
pub const FUSED_FLAG_PRESERVE_CONTENTS: u32 = 32;
pub const FUSED_FLAG_FULL_RANGE_YUV: u32 = 64;
pub const FUSED_FLAG_HAS_CURSOR: u32 = 128;
pub const FUSED_FLAG_CURSOR_PREMULTIPLIED: u32 = 256;
pub const FUSED_FLAG_CURSOR_SDR_TO_LINEAR: u32 = 512;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable, PartialEq)]
pub struct FusedCaptureUniforms {
    pub crop_rect: [u32; 4],
    pub damage_rect: [u32; 4],
    pub src_and_dst_size: [u32; 4],
    pub modes: [u32; 4],
    pub cursor_rect: [f32; 4],
    pub hdr_params: [f32; 4],
}

const _: () = {
    assert!(size_of::<FusedCaptureUniforms>() == 96);
    assert!(size_of::<FusedCaptureUniforms>().is_multiple_of(16));
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FusedShaderVariant {
    Rgba8,
    Bgra8,
    Rgb10a2,
    Rgba16Float,
    Nv12,
    P010Uint,
    P010Unorm,
}

impl FusedShaderVariant {
    pub const ALL: [Self; 7] = [
        Self::Rgba8,
        Self::Bgra8,
        Self::Rgb10a2,
        Self::Rgba16Float,
        Self::Nv12,
        Self::P010Uint,
        Self::P010Unorm,
    ];

    #[must_use]
    pub const fn is_planar(self) -> bool {
        matches!(self, Self::Nv12 | Self::P010Uint | Self::P010Unorm)
    }

    #[must_use]
    pub const fn from_fourcc(fourcc: u32, p010_kind: P010StorageKind) -> Option<Self> {
        match fourcc {
            DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888 => Some(Self::Rgba8),
            DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 => Some(Self::Bgra8),
            DRM_FORMAT_ABGR2101010 | DRM_FORMAT_XBGR2101010 => Some(Self::Rgb10a2),
            DRM_FORMAT_ABGR16161616F | DRM_FORMAT_XBGR16161616F => Some(Self::Rgba16Float),
            DRM_FORMAT_NV12 => Some(Self::Nv12),
            DRM_FORMAT_P010 => match p010_kind {
                P010StorageKind::Uint16 => Some(Self::P010Uint),
                P010StorageKind::Unorm16 => Some(Self::P010Unorm),
            },
            _ => None,
        }
    }

    fn epilogue_wgsl(self) -> &'static str {
        match self {
            Self::Rgba8 => PACKED_RGBA8_EPILOGUE,
            Self::Bgra8 => PACKED_BGRA8_EPILOGUE,
            Self::Rgb10a2 => PACKED_RGB10A2_EPILOGUE,
            Self::Rgba16Float => PACKED_RGBA16F_EPILOGUE,
            Self::Nv12 => PLANAR_NV12_EPILOGUE,
            Self::P010Uint => PLANAR_P010_UINT_EPILOGUE,
            Self::P010Unorm => PLANAR_P010_UNORM_EPILOGUE,
        }
    }
}

const PACKED_RGBA8_EPILOGUE: &str = r#"
@group(0) @binding(4)
var dst_tex: texture_storage_2d<rgba8unorm, write>;

fn store_quad(base: vec2<u32>, dst_size: vec2<u32>, preserve: bool, p00: vec4<f32>, p10: vec4<f32>, p01: vec4<f32>, p11: vec4<f32>) {
    let coords = array<vec2<u32>, 4>(base, base + vec2<u32>(1u, 0u), base + vec2<u32>(0u, 1u), base + vec2<u32>(1u, 1u));
    let vals = array<vec4<f32>, 4>(p00, p10, p01, p11);
    for (var i = 0u; i < 4u; i = i + 1u) {
        let c = coords[i];
        if (c.x < dst_size.x && c.y < dst_size.y && in_damage_rect(c, preserve)) {
            textureStore(dst_tex, vec2<i32>(i32(c.x), i32(c.y)), clamp(vals[i], vec4<f32>(0.0), vec4<f32>(1.0)));
        }
    }
}
"#;

const PACKED_BGRA8_EPILOGUE: &str = r#"
@group(0) @binding(4)
var dst_tex: texture_storage_2d<bgra8unorm, write>;

fn store_quad(base: vec2<u32>, dst_size: vec2<u32>, preserve: bool, p00: vec4<f32>, p10: vec4<f32>, p01: vec4<f32>, p11: vec4<f32>) {
    let coords = array<vec2<u32>, 4>(base, base + vec2<u32>(1u, 0u), base + vec2<u32>(0u, 1u), base + vec2<u32>(1u, 1u));
    let vals = array<vec4<f32>, 4>(p00, p10, p01, p11);
    for (var i = 0u; i < 4u; i = i + 1u) {
        let c = coords[i];
        if (c.x < dst_size.x && c.y < dst_size.y && in_damage_rect(c, preserve)) {
            textureStore(dst_tex, vec2<i32>(i32(c.x), i32(c.y)), clamp(vals[i], vec4<f32>(0.0), vec4<f32>(1.0)));
        }
    }
}
"#;

const PACKED_RGB10A2_EPILOGUE: &str = r#"
@group(0) @binding(4)
var dst_tex: texture_storage_2d<rgb10a2unorm, write>;

fn store_quad(base: vec2<u32>, dst_size: vec2<u32>, preserve: bool, p00: vec4<f32>, p10: vec4<f32>, p01: vec4<f32>, p11: vec4<f32>) {
    let coords = array<vec2<u32>, 4>(base, base + vec2<u32>(1u, 0u), base + vec2<u32>(0u, 1u), base + vec2<u32>(1u, 1u));
    let vals = array<vec4<f32>, 4>(p00, p10, p01, p11);
    for (var i = 0u; i < 4u; i = i + 1u) {
        let c = coords[i];
        if (c.x < dst_size.x && c.y < dst_size.y && in_damage_rect(c, preserve)) {
            textureStore(dst_tex, vec2<i32>(i32(c.x), i32(c.y)), clamp(vals[i], vec4<f32>(0.0), vec4<f32>(1.0)));
        }
    }
}
"#;

const PACKED_RGBA16F_EPILOGUE: &str = r#"
@group(0) @binding(4)
var dst_tex: texture_storage_2d<rgba16float, write>;

fn store_quad(base: vec2<u32>, dst_size: vec2<u32>, preserve: bool, p00: vec4<f32>, p10: vec4<f32>, p01: vec4<f32>, p11: vec4<f32>) {
    let coords = array<vec2<u32>, 4>(base, base + vec2<u32>(1u, 0u), base + vec2<u32>(0u, 1u), base + vec2<u32>(1u, 1u));
    let vals = array<vec4<f32>, 4>(p00, p10, p01, p11);
    for (var i = 0u; i < 4u; i = i + 1u) {
        let c = coords[i];
        if (c.x < dst_size.x && c.y < dst_size.y && in_damage_rect(c, preserve)) {
            textureStore(dst_tex, vec2<i32>(i32(c.x), i32(c.y)), vals[i]);
        }
    }
}
"#;

const PLANAR_NV12_EPILOGUE: &str = r#"
@group(0) @binding(4)
var dst_y: texture_storage_2d<r8unorm, write>;

@group(0) @binding(5)
var dst_uv: texture_storage_2d<rg8unorm, write>;

fn store_quad(base: vec2<u32>, dst_size: vec2<u32>, preserve: bool, p00: vec4<f32>, p10: vec4<f32>, p01: vec4<f32>, p11: vec4<f32>) {
    let full_range = (u.modes.z & FUSED_FLAG_FULL_RANGE_YUV) != 0u;
    let dither_scale = select(u.hdr_params.w, 0.0, u.modes.x == FUSED_COLOR_HDR_TO_SDR);
    let coords = array<vec2<u32>, 4>(base, base + vec2<u32>(1u, 0u), base + vec2<u32>(0u, 1u), base + vec2<u32>(1u, 1u));
    let vals = array<vec4<f32>, 4>(p00, p10, p01, p11);
    var any_written = false;
    var uv_accum = vec2<f32>(0.0);
    for (var i = 0u; i < 4u; i = i + 1u) {
        let c = coords[i];
        let yuv = bt709_rgb_to_yuv_norm(vals[i].rgb, full_range, vec2<f32>(f32(c.x), f32(c.y)), dither_scale);
        uv_accum = uv_accum + yuv.yz;
        if (c.x < dst_size.x && c.y < dst_size.y && in_damage_rect(c, preserve)) {
            textureStore(dst_y, vec2<i32>(i32(c.x), i32(c.y)), vec4<f32>(yuv.x, 0.0, 0.0, 1.0));
            any_written = true;
        }
    }
    if (any_written) {
        let uv_c = vec2<i32>(i32(base.x / 2u), i32(base.y / 2u));
        let uv_avg = clamp(uv_accum * 0.25, vec2<f32>(0.0), vec2<f32>(1.0));
        textureStore(dst_uv, uv_c, vec4<f32>(uv_avg.x, uv_avg.y, 0.0, 1.0));
    }
}
"#;

const PLANAR_P010_UINT_EPILOGUE: &str = r#"
@group(0) @binding(4)
var dst_y: texture_storage_2d<r16uint, write>;

@group(0) @binding(5)
var dst_uv: texture_storage_2d<rg16uint, write>;

fn store_quad(base: vec2<u32>, dst_size: vec2<u32>, preserve: bool, p00: vec4<f32>, p10: vec4<f32>, p01: vec4<f32>, p11: vec4<f32>) {
    let coords = array<vec2<u32>, 4>(base, base + vec2<u32>(1u, 0u), base + vec2<u32>(0u, 1u), base + vec2<u32>(1u, 1u));
    let vals = array<vec4<f32>, 4>(p00, p10, p01, p11);
    var any_written = false;
    var avg_pq = vec3<f32>(0.0);
    for (var i = 0u; i < 4u; i = i + 1u) {
        let c = coords[i];
        let pq = clamp(vals[i].rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        avg_pq = avg_pq + pq;
        let codes = bt2020_pq_to_p010_codes(pq);
        if (c.x < dst_size.x && c.y < dst_size.y && in_damage_rect(c, preserve)) {
            textureStore(dst_y, vec2<i32>(i32(c.x), i32(c.y)), vec4<u32>(codes.x, 0u, 0u, 1u));
            any_written = true;
        }
    }
    if (any_written) {
        let uv_codes = bt2020_pq_to_p010_codes(avg_pq * 0.25);
        let uv_c = vec2<i32>(i32(base.x / 2u), i32(base.y / 2u));
        textureStore(dst_uv, uv_c, vec4<u32>(uv_codes.y, uv_codes.z, 0u, 1u));
    }
}
"#;

const PLANAR_P010_UNORM_EPILOGUE: &str = r#"
@group(0) @binding(4)
var dst_y: texture_storage_2d<r16unorm, write>;

@group(0) @binding(5)
var dst_uv: texture_storage_2d<rg16unorm, write>;

fn store_quad(base: vec2<u32>, dst_size: vec2<u32>, preserve: bool, p00: vec4<f32>, p10: vec4<f32>, p01: vec4<f32>, p11: vec4<f32>) {
    let coords = array<vec2<u32>, 4>(base, base + vec2<u32>(1u, 0u), base + vec2<u32>(0u, 1u), base + vec2<u32>(1u, 1u));
    let vals = array<vec4<f32>, 4>(p00, p10, p01, p11);
    var any_written = false;
    var avg_pq = vec3<f32>(0.0);
    for (var i = 0u; i < 4u; i = i + 1u) {
        let c = coords[i];
        let pq = clamp(vals[i].rgb, vec3<f32>(0.0), vec3<f32>(1.0));
        avg_pq = avg_pq + pq;
        let codes = bt2020_pq_to_p010_codes(pq);
        if (c.x < dst_size.x && c.y < dst_size.y && in_damage_rect(c, preserve)) {
            textureStore(dst_y, vec2<i32>(i32(c.x), i32(c.y)), vec4<f32>(f32(codes.x) / 65535.0, 0.0, 0.0, 1.0));
            any_written = true;
        }
    }
    if (any_written) {
        let uv_codes = bt2020_pq_to_p010_codes(avg_pq * 0.25);
        let uv_c = vec2<i32>(i32(base.x / 2u), i32(base.y / 2u));
        textureStore(dst_uv, uv_c, vec4<f32>(f32(uv_codes.y) / 65535.0, f32(uv_codes.z) / 65535.0, 0.0, 1.0));
    }
}
"#;

pub fn build_fused_capture_wgsl(variant: FusedShaderVariant) -> String {
    let epilogue = variant.epilogue_wgsl();
    let mut source = String::with_capacity(
        HDR_COMMON_WGSL.len() + CAPTURE_FUSED_WGSL.len() + epilogue.len() + 2,
    );
    source.push_str(HDR_COMMON_WGSL);
    source.push('\n');
    source.push_str(CAPTURE_FUSED_WGSL);
    source.push('\n');
    source.push_str(epilogue);
    source
}

pub fn compile_fused_capture_spv(variant: FusedShaderVariant) -> Result<Vec<u32>, GpuError> {
    let source = build_fused_capture_wgsl(variant);
    let opts = SpvOptions::default();
    rune_wgsl::compile_to_spv(&source, &opts)
        .map_err(|err| GpuError::ShaderCompile(format!("capture_fused ({variant:?}): {err}")))
}

pub(super) struct FusedPipelineSet {
    packed_layout: vk::DescriptorSetLayout,
    packed_pipeline_layout: vk::PipelineLayout,
    planar_layout: vk::DescriptorSetLayout,
    planar_pipeline_layout: vk::PipelineLayout,
    sampler: vk::Sampler,
    dummy_cursor_image: vk::Image,
    dummy_cursor_memory: vk::DeviceMemory,
    dummy_cursor_view: vk::ImageView,
    dummy_cursor_initialized: bool,
    pipelines: HashMap<FusedShaderVariant, vk::Pipeline>,
}

impl FusedPipelineSet {
    #[expect(
        unsafe_code,
        reason = "creating Vulkan compute descriptor layouts, sampler, and dummy cursor image requires unsafe ash calls"
    )]
    pub(super) fn new(
        device: &ash::Device,
        memory_properties: &vk::PhysicalDeviceMemoryProperties,
    ) -> Result<Self, GpuError> {
        let packed_layout = create_descriptor_set_layout(device, false)?;
        let planar_layout = match create_descriptor_set_layout(device, true) {
            Ok(layout) => layout,
            Err(err) => {
                // SAFETY: `packed_layout` was just created on `device`.
                unsafe { device.destroy_descriptor_set_layout(packed_layout, None) };
                return Err(err);
            }
        };
        let packed_pipeline_layout = create_pipeline_layout(device, packed_layout)?;
        let planar_pipeline_layout = create_pipeline_layout(device, planar_layout)?;
        let sampler = create_linear_sampler(device)?;
        let (dummy_cursor_image, dummy_cursor_memory, dummy_cursor_view) =
            create_dummy_cursor(device, memory_properties)?;
        Ok(Self {
            packed_layout,
            packed_pipeline_layout,
            planar_layout,
            planar_pipeline_layout,
            sampler,
            dummy_cursor_image,
            dummy_cursor_memory,
            dummy_cursor_view,
            dummy_cursor_initialized: false,
            pipelines: HashMap::new(),
        })
    }

    pub(super) const fn sampler(&self) -> vk::Sampler {
        self.sampler
    }

    pub(super) const fn dummy_cursor_view(&self) -> vk::ImageView {
        self.dummy_cursor_view
    }

    #[expect(
        unsafe_code,
        reason = "transitioning and clearing the dummy cursor image to GENERAL layout requires unsafe ash calls"
    )]
    pub(super) fn ensure_dummy_cursor_general(
        &mut self,
        device: &ash::Device,
        command_buffer: vk::CommandBuffer,
    ) {
        if self.dummy_cursor_initialized {
            return;
        }
        let range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        };
        let to_dst = vk::ImageMemoryBarrier::default()
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(self.dummy_cursor_image)
            .subresource_range(range);
        let to_general = vk::ImageMemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(self.dummy_cursor_image)
            .subresource_range(range);
        let clear = vk::ClearColorValue {
            float32: [0.0, 0.0, 0.0, 0.0],
        };
        // SAFETY: `command_buffer` is recording and `self.dummy_cursor_image` is live.
        unsafe {
            device.cmd_pipeline_barrier(
                command_buffer,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_dst],
            );
        }
        // SAFETY: `self.dummy_cursor_image` was just transitioned to TRANSFER_DST_OPTIMAL.
        unsafe {
            device.cmd_clear_color_image(
                command_buffer,
                self.dummy_cursor_image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &clear,
                &[range],
            );
        }
        // SAFETY: Same live recording command buffer and image.
        unsafe {
            device.cmd_pipeline_barrier(
                command_buffer,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_general],
            );
        }
        self.dummy_cursor_initialized = true;
    }

    pub(super) const fn descriptor_layout_for(
        &self,
        variant: FusedShaderVariant,
    ) -> vk::DescriptorSetLayout {
        if variant.is_planar() {
            self.planar_layout
        } else {
            self.packed_layout
        }
    }

    pub(super) const fn pipeline_layout_for(
        &self,
        variant: FusedShaderVariant,
    ) -> vk::PipelineLayout {
        if variant.is_planar() {
            self.planar_pipeline_layout
        } else {
            self.packed_pipeline_layout
        }
    }

    pub(super) fn ensure_pipeline(
        &mut self,
        device: &ash::Device,
        variant: FusedShaderVariant,
    ) -> Result<vk::Pipeline, GpuError> {
        if let Some(&pipeline) = self.pipelines.get(&variant) {
            return Ok(pipeline);
        }
        let spv = compile_fused_capture_spv(variant)?;
        let layout = self.pipeline_layout_for(variant);
        let pipeline = create_compute_pipeline(device, layout, &spv)?;
        self.pipelines.insert(variant, pipeline);
        Ok(pipeline)
    }

    #[expect(
        unsafe_code,
        reason = "destroying Vulkan compute pipelines, layouts, sampler, and dummy cursor requires unsafe ash calls"
    )]
    pub(super) fn destroy(&mut self, device: &ash::Device) {
        for (_, pipeline) in self.pipelines.drain() {
            // SAFETY: All submitted GPU work using `pipeline` has completed or device is lost.
            unsafe { device.destroy_pipeline(pipeline, None) };
        }
        // SAFETY: `dummy_cursor_view` is no longer referenced by live submissions.
        unsafe { device.destroy_image_view(self.dummy_cursor_view, None) };
        // SAFETY: `dummy_cursor_view` was just destroyed.
        unsafe { device.destroy_image(self.dummy_cursor_image, None) };
        // SAFETY: `dummy_cursor_image` was just destroyed.
        unsafe { device.free_memory(self.dummy_cursor_memory, None) };
        // SAFETY: Sampler is no longer referenced by live submissions.
        unsafe { device.destroy_sampler(self.sampler, None) };
        // SAFETY: All pipelines referencing `planar_pipeline_layout` were drained above.
        unsafe { device.destroy_pipeline_layout(self.planar_pipeline_layout, None) };
        // SAFETY: All pipelines referencing `packed_pipeline_layout` were drained above.
        unsafe { device.destroy_pipeline_layout(self.packed_pipeline_layout, None) };
        // SAFETY: All pipeline layouts referencing `planar_layout` were destroyed above.
        unsafe { device.destroy_descriptor_set_layout(self.planar_layout, None) };
        // SAFETY: All pipeline layouts referencing `packed_layout` were destroyed above.
        unsafe { device.destroy_descriptor_set_layout(self.packed_layout, None) };
    }
}

#[expect(
    unsafe_code,
    reason = "creating Vulkan descriptor set layout requires unsafe ash call"
)]
fn create_descriptor_set_layout(
    device: &ash::Device,
    planar: bool,
) -> Result<vk::DescriptorSetLayout, GpuError> {
    let stage = vk::ShaderStageFlags::COMPUTE;
    let mut bindings = vec![
        vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
            .descriptor_count(1)
            .stage_flags(stage),
        vk::DescriptorSetLayoutBinding::default()
            .binding(1)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(1)
            .stage_flags(stage),
        vk::DescriptorSetLayoutBinding::default()
            .binding(2)
            .descriptor_type(vk::DescriptorType::SAMPLER)
            .descriptor_count(1)
            .stage_flags(stage),
        vk::DescriptorSetLayoutBinding::default()
            .binding(3)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(1)
            .stage_flags(stage),
        vk::DescriptorSetLayoutBinding::default()
            .binding(4)
            .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
            .descriptor_count(1)
            .stage_flags(stage),
    ];
    if planar {
        bindings.push(
            vk::DescriptorSetLayoutBinding::default()
                .binding(5)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(1)
                .stage_flags(stage),
        );
    }
    let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
    // SAFETY: `device` is live and `bindings` stays valid across the call.
    unsafe { device.create_descriptor_set_layout(&info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("vkCreateDescriptorSetLayout failed: {err}")))
}

#[expect(
    unsafe_code,
    reason = "creating Vulkan pipeline layout requires unsafe ash call"
)]
fn create_pipeline_layout(
    device: &ash::Device,
    set_layout: vk::DescriptorSetLayout,
) -> Result<vk::PipelineLayout, GpuError> {
    let info =
        vk::PipelineLayoutCreateInfo::default().set_layouts(std::slice::from_ref(&set_layout));
    // SAFETY: `device` and `set_layout` are valid handles.
    unsafe { device.create_pipeline_layout(&info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("vkCreatePipelineLayout failed: {err}")))
}

#[expect(
    unsafe_code,
    reason = "creating Vulkan sampler requires unsafe ash call"
)]
fn create_linear_sampler(device: &ash::Device) -> Result<vk::Sampler, GpuError> {
    let info = vk::SamplerCreateInfo::default()
        .mag_filter(vk::Filter::LINEAR)
        .min_filter(vk::Filter::LINEAR)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST);
    // SAFETY: `device` is live.
    unsafe { device.create_sampler(&info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("vkCreateSampler failed: {err}")))
}

#[expect(
    unsafe_code,
    reason = "creating a 1x1 dummy cursor image for valid descriptor binding requires unsafe ash calls"
)]
fn create_dummy_cursor(
    device: &ash::Device,
    memory_properties: &vk::PhysicalDeviceMemoryProperties,
) -> Result<(vk::Image, vk::DeviceMemory, vk::ImageView), GpuError> {
    let img_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::R8G8B8A8_UNORM)
        .extent(vk::Extent3D {
            width: 1,
            height: 1,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    // SAFETY: `device` is live.
    let image = unsafe { device.create_image(&img_info, None) }
        .map_err(|err| GpuError::DeviceInit(format!("dummy cursor vkCreateImage failed: {err}")))?;
    // SAFETY: `image` was just created on `device`.
    let reqs = unsafe { device.get_image_memory_requirements(image) };
    let mem_idx = find_memory_type_index(
        memory_properties,
        reqs.memory_type_bits,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
    )
    .or_else(|| {
        find_memory_type_index(
            memory_properties,
            reqs.memory_type_bits,
            vk::MemoryPropertyFlags::empty(),
        )
    })
    .ok_or_else(|| GpuError::DeviceInit("no compatible memory type for dummy cursor".to_owned()))?;
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(reqs.size)
        .memory_type_index(mem_idx);
    // SAFETY: `alloc_info` matches `reqs`.
    let memory = unsafe { device.allocate_memory(&alloc_info, None) }.map_err(|err| {
        // SAFETY: `image` has no bound memory yet.
        unsafe { device.destroy_image(image, None) };
        GpuError::DeviceInit(format!("dummy cursor vkAllocateMemory failed: {err}"))
    })?;
    // SAFETY: `memory` matches `reqs` and `image` is unbound.
    if let Err(err) = unsafe { device.bind_image_memory(image, memory, 0) } {
        // SAFETY: `image` has no views and belongs to `device`.
        unsafe { device.destroy_image(image, None) };
        // SAFETY: `image` was just destroyed so `memory` is unused.
        unsafe { device.free_memory(memory, None) };
        return Err(GpuError::DeviceInit(format!(
            "dummy cursor vkBindImageMemory failed: {err}"
        )));
    }
    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk::Format::R8G8B8A8_UNORM)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    // SAFETY: `image` is bound and initialized.
    let view = unsafe { device.create_image_view(&view_info, None) }.map_err(|err| {
        // SAFETY: `image` has no views and belongs to `device`.
        unsafe { device.destroy_image(image, None) };
        // SAFETY: `image` was just destroyed so `memory` is unused.
        unsafe { device.free_memory(memory, None) };
        GpuError::DeviceInit(format!("dummy cursor vkCreateImageView failed: {err}"))
    })?;
    Ok((image, memory, view))
}

#[expect(
    unsafe_code,
    reason = "creating a Vulkan compute pipeline from SPIR-V words requires unsafe ash calls"
)]
fn create_compute_pipeline(
    device: &ash::Device,
    layout: vk::PipelineLayout,
    spv_words: &[u32],
) -> Result<vk::Pipeline, GpuError> {
    let entry: &CStr = c"cs_main";
    let module_info = vk::ShaderModuleCreateInfo::default().code(spv_words);
    // SAFETY: `spv_words` is a valid SPIR-V 1.3 binary emitted by `rune-wgsl::compile_to_spv`.
    let module = unsafe { device.create_shader_module(&module_info, None) }
        .map_err(|err| GpuError::ShaderCompile(format!("vkCreateShaderModule failed: {err}")))?;
    let stage_info = vk::PipelineShaderStageCreateInfo::default()
        .stage(vk::ShaderStageFlags::COMPUTE)
        .module(module)
        .name(entry);
    let pipeline_info = vk::ComputePipelineCreateInfo::default()
        .stage(stage_info)
        .layout(layout);
    // SAFETY: `module`, `layout`, and `entry` are valid for the duration of this call.
    let result = unsafe {
        device.create_compute_pipelines(vk::PipelineCache::null(), &[pipeline_info], None)
    };
    // SAFETY: Shader module is no longer needed once pipeline compilation returns.
    unsafe { device.destroy_shader_module(module, None) };
    match result {
        Ok(pipelines) => pipelines
            .into_iter()
            .next()
            .ok_or_else(|| GpuError::ShaderCompile("empty compute pipeline result".to_owned())),
        Err((_, err)) => Err(GpuError::ShaderCompile(format!(
            "vkCreateComputePipelines failed: {err}"
        ))),
    }
}

pub(super) fn find_memory_type_index(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    flags: vk::MemoryPropertyFlags,
) -> Option<u32> {
    props
        .memory_types_as_slice()
        .iter()
        .enumerate()
        .find_map(|(idx, mem_type)| {
            let bit = 1_u32.checked_shl(u32::try_from(idx).ok()?)?;
            ((type_bits & bit) != 0 && mem_type.property_flags.contains(flags))
                .then(|| u32::try_from(idx).ok())
                .flatten()
        })
}
