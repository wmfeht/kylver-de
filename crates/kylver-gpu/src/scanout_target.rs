// SPDX-License-Identifier: MIT

use crate::wgpu;
mod barriers;
mod import;
#[cfg(test)]
mod render_tests;
mod swapchain;
mod validation;

use std::fmt;
use std::sync::atomic::AtomicBool;

pub use barriers::{
    ScanoutContents, encode_composited_acquire_barriers, encode_composited_release_barriers,
    encode_scanout_acquire, encode_scanout_release, encode_scanout_restore_color_target,
    record_composited_acquire_barriers, record_composited_release_barriers, record_scanout_acquire,
    record_scanout_release, scanout_acquire_barrier, scanout_release_barrier,
    transition_texture_to_color_target,
};
pub use swapchain::ScanoutSwapchain;
pub use validation::validate_scanout_modifier_props;
use validation::{validate_dimensions, validate_nonempty, validate_scanout_desc};

use ash::vk;

use crate::capture_readback::{AsyncCaptureReadback, CaptureCropRect};
use crate::client_import::{DmabufPlaneDesc, MAX_DMABUF_PLANES};
use crate::device::{VulkanHostContext, VulkanInteropHandles};
use crate::dmabuf_bridge::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
};
use crate::error::GpuError;
use crate::format_table::{ClientFormatInfo, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888};

#[derive(Debug, Clone, Copy)]
pub struct ScanoutDmabufDesc<'a> {
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: &'a [DmabufPlaneDesc<'a>],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanoutModifierCaps {
    pub supports_sampled: bool,
    pub supports_transfer_src: bool,
}

pub struct ScanoutSlot {
    // Field order is load-bearing: `view` MUST drop before `texture` so the `wgpu::TextureView`
    // is always released before its parent `wgpu::Texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    slot_key: u64,
    width: u32,
    height: u32,
    format_info: ClientFormatInfo,
    modifier: u64,
    raw_image: vk::Image,
    supports_sampling: bool,
    supports_copy_src: bool,
    swaps_red_blue: bool,
    generation: u64,
    contents_defined: AtomicBool,
}

#[derive(Debug, Default)]
pub struct ScanoutCpuFallback {
    target: Option<CpuFallbackTarget>,
    readback: AsyncCaptureReadback,
}

struct CpuFallbackTarget {
    // Field order is load-bearing: `view` MUST drop before `texture`.
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

impl fmt::Debug for CpuFallbackTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CpuFallbackTarget")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl CpuFallbackTarget {
    fn allocate(
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Self {
        let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-scanout-cpu-fallback"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            view,
            texture,
            width,
            height,
            format,
        }
    }
}

impl ScanoutCpuFallback {
    #[must_use]
    pub fn new() -> Self {
        Self {
            target: None,
            readback: AsyncCaptureReadback::with_slot_count(1),
        }
    }

    pub fn ensure_target(
        &mut self,
        ctx: &VulkanHostContext,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> Result<(&wgpu::Texture, &wgpu::TextureView), GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let max_dim = ctx.device().limits().max_texture_dimension_2d;
        validate_dimensions(width, height, max_dim)?;
        if !matches!(
            format,
            wgpu::TextureFormat::Rgba8Unorm
                | wgpu::TextureFormat::Rgba8UnormSrgb
                | wgpu::TextureFormat::Bgra8Unorm
                | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            return Err(GpuError::ScanoutTarget(format!(
                "CPU scanout fallback requires 8-bit RGBA/BGRA format, got {format:?}"
            )));
        }

        let needs_alloc = self
            .target
            .as_ref()
            .is_none_or(|t| t.width != width || t.height != height || t.format != format);
        if needs_alloc {
            self.target = Some(CpuFallbackTarget::allocate(ctx, width, height, format));
        }

        let target = self.target.as_ref().ok_or_else(|| {
            GpuError::ScanoutTarget("CPU fallback target missing after allocation".to_owned())
        })?;
        Ok((&target.texture, &target.view))
    }

    #[must_use]
    pub fn target_texture(&self) -> Option<&wgpu::Texture> {
        self.target.as_ref().map(|t| &t.texture)
    }

    #[must_use]
    pub fn target_view(&self) -> Option<&wgpu::TextureView> {
        self.target.as_ref().map(|t| &t.view)
    }

    #[must_use]
    pub fn target_format(&self) -> Option<wgpu::TextureFormat> {
        self.target.as_ref().map(|t| t.format)
    }

    #[must_use]
    pub fn target_size(&self) -> Option<(u32, u32)> {
        self.target.as_ref().map(|t| (t.width, t.height))
    }

    pub fn readback_rgba(&mut self, ctx: &VulkanHostContext) -> Result<Vec<u8>, GpuError> {
        let Some(target) = self.target.as_ref() else {
            return Err(GpuError::ScanoutTarget(
                "cannot read back CPU scanout fallback before ensure_target".to_owned(),
            ));
        };
        let crop = CaptureCropRect::full(target.width, target.height);
        let result = self.readback.read_region_sync(
            ctx,
            &target.texture,
            target.format,
            (target.width, target.height),
            crop,
        )?;
        Ok(result.rgba)
    }

    pub fn readback_for_fourcc(
        &mut self,
        ctx: &VulkanHostContext,
        dst_fourcc: u32,
    ) -> Result<Vec<u8>, GpuError> {
        let swap_rb = match dst_fourcc {
            DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 => true,
            DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888 => false,
            other => {
                return Err(GpuError::ScanoutTarget(format!(
                    "unsupported CPU scanout destination FourCC {other:#010x}"
                )));
            }
        };
        let mut pixels = self.readback_rgba(ctx)?;
        if swap_rb {
            for px in pixels.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        Ok(pixels)
    }

    pub fn clear(&mut self) {
        self.target = None;
        self.readback.reset_for_gpu_lost();
    }
}

pub fn copy_packed_pixels_to_strided(
    src: &[u8],
    width: u32,
    height: u32,
    dst: &mut [u8],
    dst_stride: u32,
) -> Result<(), GpuError> {
    validate_nonempty(width, height)?;
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(4))
        .ok_or_else(|| GpuError::ScanoutTarget("scanout row byte size overflow".to_owned()))?;
    let stride = usize::try_from(dst_stride)
        .map_err(|_| GpuError::ScanoutTarget("scanout stride overflows usize".to_owned()))?;
    if stride < row_bytes {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout destination stride {dst_stride} is smaller than row bytes {row_bytes}"
        )));
    }
    let rows = usize::try_from(height)
        .map_err(|_| GpuError::ScanoutTarget("scanout height overflows usize".to_owned()))?;
    let required_src = row_bytes
        .checked_mul(rows)
        .ok_or_else(|| GpuError::ScanoutTarget("scanout source length overflow".to_owned()))?;
    if src.len() < required_src {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout source buffer length {} is smaller than required {required_src}",
            src.len()
        )));
    }
    let required_dst = rows
        .checked_sub(1)
        .and_then(|prefix_rows| prefix_rows.checked_mul(stride))
        .and_then(|prefix| prefix.checked_add(row_bytes))
        .ok_or_else(|| GpuError::ScanoutTarget("scanout destination length overflow".to_owned()))?;
    if dst.len() < required_dst {
        return Err(GpuError::ScanoutTarget(format!(
            "scanout destination buffer length {} is smaller than required {required_dst}",
            dst.len()
        )));
    }

    for row in 0..rows {
        let src_start = row * row_bytes;
        let dst_start = row * stride;
        dst[dst_start..dst_start + row_bytes]
            .copy_from_slice(&src[src_start..src_start + row_bytes]);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
