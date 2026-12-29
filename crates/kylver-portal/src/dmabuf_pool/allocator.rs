// SPDX-License-Identifier: MIT

use std::{
    any::Any,
    collections::HashMap,
    fmt,
    fs::File,
    io,
    os::fd::AsFd,
    path::{Path, PathBuf},
};

use drm_fourcc::{DrmFourcc, DrmModifier};
use gbm::{BufferObject, BufferObjectFlags, Device as GbmDevice};
use rustix::fs::{Mode, OFlags, open};

use super::{
    DEFAULT_DRM_DEVICE_DIR, DEFAULT_SYSFS_DEV_CHAR_DIR, DRM_FORMAT_MOD_INVALID,
    DRM_FORMAT_MOD_LINEAR, DmabufDescriptor, DmabufPlane, MAX_DMABUF_PLANES, PixelFormat,
    PoolError, compute_frame_geometry, plane_byte_size, resolve_render_node_in_dirs,
};

pub struct AllocatedDmabuf {
    pub descriptor: DmabufDescriptor,
    pub plane_sizes: Vec<u32>,
    _backing: Box<dyn Any + Send>,
}

impl AllocatedDmabuf {
    #[must_use]
    pub fn new(
        descriptor: DmabufDescriptor,
        plane_sizes: Vec<u32>,
        backing: Box<dyn Any + Send>,
    ) -> Self {
        Self {
            descriptor,
            plane_sizes,
            _backing: backing,
        }
    }
}

impl fmt::Debug for AllocatedDmabuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AllocatedDmabuf")
            .field("descriptor", &self.descriptor)
            .field("plane_sizes", &self.plane_sizes)
            .finish_non_exhaustive()
    }
}

pub trait DmabufAllocatorBackend {
    fn probe_modifier(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError>;

    fn allocate(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifier: u64,
    ) -> Result<AllocatedDmabuf, PoolError>;
}

pub(super) trait GbmProbeOps {
    fn create_with_modifiers2(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError>;

    fn create_with_modifiers(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError>;

    fn create_linear(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<(u64, usize), PoolError>;

    fn create_implicit(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<(u64, usize), PoolError>;
}

pub(super) fn probe_modifier_with_ops(
    ops: &mut impl GbmProbeOps,
    width: u32,
    height: u32,
    format: PixelFormat,
    modifiers: &[u64],
) -> Result<(u64, usize), PoolError> {
    let mut tiled = Vec::new();
    let mut has_linear = false;
    let mut has_invalid = modifiers.is_empty();
    for &modifier in modifiers {
        match modifier {
            DRM_FORMAT_MOD_INVALID => has_invalid = true,
            DRM_FORMAT_MOD_LINEAR => has_linear = true,
            other if !tiled.contains(&other) => tiled.push(other),
            _ => {}
        }
    }

    let mut last_err = None;
    if !tiled.is_empty() {
        match ops
            .create_with_modifiers2(width, height, format, &tiled)
            .or_else(|_| ops.create_with_modifiers(width, height, format, &tiled))
        {
            Ok(probed) => return Ok(probed),
            Err(err) => last_err = Some(err),
        }
    }
    if has_linear {
        let linear = [DRM_FORMAT_MOD_LINEAR];
        match ops
            .create_with_modifiers2(width, height, format, &linear)
            .or_else(|_| ops.create_with_modifiers(width, height, format, &linear))
            .or_else(|_| ops.create_linear(width, height, format))
        {
            Ok(probed) => return Ok(probed),
            Err(err) => last_err = Some(err),
        }
    }
    if has_invalid {
        match ops.create_implicit(width, height, format) {
            Ok(probed) => return Ok(probed),
            Err(err) => last_err = Some(err),
        }
    }

    Err(last_err.unwrap_or_else(|| PoolError::GbmAllocation {
        format,
        modifier: modifiers.first().copied().unwrap_or(DRM_FORMAT_MOD_INVALID),
        source: io::Error::from_raw_os_error(libc::ENOTSUP),
    }))
}

pub struct GbmAllocator {
    devices: HashMap<u64, GbmDevice<File>>,
    dev_dir: PathBuf,
    sysfs_dev_char_dir: PathBuf,
    active_dev_t: Option<u64>,
}

impl fmt::Debug for GbmAllocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GbmAllocator")
            .field("active_dev_t", &self.active_dev_t)
            .field("cached_devices", &self.devices.len())
            .field("dev_dir", &self.dev_dir)
            .finish()
    }
}

impl Default for GbmAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl GbmAllocator {
    #[must_use]
    pub fn new() -> Self {
        Self::with_dirs(
            PathBuf::from(DEFAULT_DRM_DEVICE_DIR),
            PathBuf::from(DEFAULT_SYSFS_DEV_CHAR_DIR),
        )
    }

    #[must_use]
    pub fn with_dirs(dev_dir: PathBuf, sysfs_dev_char_dir: PathBuf) -> Self {
        Self {
            devices: HashMap::new(),
            dev_dir,
            sysfs_dev_char_dir,
            active_dev_t: None,
        }
    }

    pub fn open_for_dev_t(dev_t: u64) -> Result<Self, PoolError> {
        let mut allocator = Self::new();
        allocator.set_device(dev_t)?;
        Ok(allocator)
    }

    pub fn set_device(&mut self, dev_t: u64) -> Result<(), PoolError> {
        let _ = self.ensure_device(dev_t)?;
        self.active_dev_t = Some(dev_t);
        Ok(())
    }

    #[must_use]
    pub const fn active_dev_t(&self) -> Option<u64> {
        self.active_dev_t
    }

    fn ensure_device(&mut self, dev_t: u64) -> Result<&GbmDevice<File>, PoolError> {
        if !self.devices.contains_key(&dev_t) {
            let path = resolve_render_node_in_dirs(&self.dev_dir, &self.sysfs_dev_char_dir, dev_t)
                .ok_or(PoolError::NoRenderNode { dev_t: Some(dev_t) })?;
            let device = open_gbm_device(&path)?;
            self.devices.insert(dev_t, device);
        }
        self.devices
            .get(&dev_t)
            .ok_or(PoolError::NoRenderNode { dev_t: Some(dev_t) })
    }

    fn active_device(&mut self) -> Result<&GbmDevice<File>, PoolError> {
        let dev_t = self
            .active_dev_t
            .ok_or(PoolError::NoRenderNode { dev_t: None })?;
        self.ensure_device(dev_t)
    }
}

impl DmabufAllocatorBackend for GbmAllocator {
    fn probe_modifier(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError> {
        compute_frame_geometry(width, height, format)?;
        let device = self.active_device()?;
        let mut ops = DeviceProbeOps { device };
        probe_modifier_with_ops(&mut ops, width, height, format, modifiers)
    }

    fn allocate(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifier: u64,
    ) -> Result<AllocatedDmabuf, PoolError> {
        compute_frame_geometry(width, height, format)?;
        let device = self.active_device()?;
        let bo = allocate_bo_for_modifier(device, width, height, format, modifier)?;
        export_allocated_dmabuf(bo, width, height, format)
    }
}

struct DeviceProbeOps<'a> {
    device: &'a GbmDevice<File>,
}

impl GbmProbeOps for DeviceProbeOps<'_> {
    fn create_with_modifiers2(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError> {
        let bo = create_bo_with_modifiers2(self.device, width, height, format, modifiers)?;
        bo_modifier_and_planes(&bo)
    }

    fn create_with_modifiers(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError> {
        let bo = create_bo_with_modifiers(self.device, width, height, format, modifiers)?;
        bo_modifier_and_planes(&bo)
    }

    fn create_linear(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<(u64, usize), PoolError> {
        let bo = create_bo_flags(
            self.device,
            width,
            height,
            format,
            DRM_FORMAT_MOD_LINEAR,
            BufferObjectFlags::RENDERING | BufferObjectFlags::LINEAR,
        )?;
        bo_modifier_and_planes(&bo)
    }

    fn create_implicit(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Result<(u64, usize), PoolError> {
        let bo = create_bo_flags(
            self.device,
            width,
            height,
            format,
            DRM_FORMAT_MOD_INVALID,
            BufferObjectFlags::RENDERING,
        )?;
        bo_modifier_and_planes(&bo)
    }
}

fn open_gbm_device(path: &Path) -> Result<GbmDevice<File>, PoolError> {
    let fd = open(path, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty()).map_err(|err| {
        PoolError::RenderNodeOpen {
            path: path.to_path_buf(),
            source: io::Error::from(err),
        }
    })?;
    GbmDevice::new(File::from(fd)).map_err(|source| PoolError::GbmDeviceCreate {
        path: path.to_path_buf(),
        source,
    })
}

fn to_drm_fourcc(format: PixelFormat) -> Result<DrmFourcc, PoolError> {
    let fourcc = format.to_fourcc();
    DrmFourcc::try_from(fourcc).map_err(|_| PoolError::UnsupportedGbmFormat { fourcc })
}

fn create_bo_with_modifiers2(
    device: &GbmDevice<File>,
    width: u32,
    height: u32,
    format: PixelFormat,
    modifiers: &[u64],
) -> Result<BufferObject<()>, PoolError> {
    let drm_format = to_drm_fourcc(format)?;
    let iter = modifiers.iter().copied().map(DrmModifier::from);
    device
        .create_buffer_object_with_modifiers2::<()>(
            width,
            height,
            drm_format,
            iter,
            BufferObjectFlags::RENDERING,
        )
        .map_err(|source| PoolError::GbmAllocation {
            format,
            modifier: modifiers.first().copied().unwrap_or(DRM_FORMAT_MOD_INVALID),
            source,
        })
}

fn create_bo_with_modifiers(
    device: &GbmDevice<File>,
    width: u32,
    height: u32,
    format: PixelFormat,
    modifiers: &[u64],
) -> Result<BufferObject<()>, PoolError> {
    let drm_format = to_drm_fourcc(format)?;
    let iter = modifiers.iter().copied().map(DrmModifier::from);
    device
        .create_buffer_object_with_modifiers::<()>(width, height, drm_format, iter)
        .map_err(|source| PoolError::GbmAllocation {
            format,
            modifier: modifiers.first().copied().unwrap_or(DRM_FORMAT_MOD_INVALID),
            source,
        })
}

fn create_bo_flags(
    device: &GbmDevice<File>,
    width: u32,
    height: u32,
    format: PixelFormat,
    modifier: u64,
    flags: BufferObjectFlags,
) -> Result<BufferObject<()>, PoolError> {
    let drm_format = to_drm_fourcc(format)?;
    device
        .create_buffer_object::<()>(width, height, drm_format, flags)
        .map_err(|source| PoolError::GbmAllocation {
            format,
            modifier,
            source,
        })
}

fn allocate_bo_for_modifier(
    device: &GbmDevice<File>,
    width: u32,
    height: u32,
    format: PixelFormat,
    modifier: u64,
) -> Result<BufferObject<()>, PoolError> {
    if modifier == DRM_FORMAT_MOD_INVALID {
        return create_bo_flags(
            device,
            width,
            height,
            format,
            modifier,
            BufferObjectFlags::RENDERING,
        );
    }
    let single = [modifier];
    let explicit = create_bo_with_modifiers2(device, width, height, format, &single)
        .or_else(|_| create_bo_with_modifiers(device, width, height, format, &single));
    if modifier == DRM_FORMAT_MOD_LINEAR {
        explicit.or_else(|_| {
            create_bo_flags(
                device,
                width,
                height,
                format,
                modifier,
                BufferObjectFlags::RENDERING | BufferObjectFlags::LINEAR,
            )
        })
    } else {
        explicit
    }
}

fn validated_plane_count(bo: &BufferObject<()>) -> Result<usize, PoolError> {
    // `gbm-0.18` casts `-1` from `gbm_bo_get_plane_count` to `u32::MAX` on error.
    let count = bo.plane_count();
    let count_usize = usize::try_from(count).unwrap_or(usize::MAX);
    if count == 0 || count_usize > MAX_DMABUF_PLANES {
        return Err(PoolError::GbmInvalidPlaneCount { count });
    }
    Ok(count_usize)
}

fn bo_modifier_and_planes(bo: &BufferObject<()>) -> Result<(u64, usize), PoolError> {
    Ok((u64::from(bo.modifier()), validated_plane_count(bo)?))
}

fn export_allocated_dmabuf(
    bo: BufferObject<()>,
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<AllocatedDmabuf, PoolError> {
    let plane_count = validated_plane_count(&bo)?;
    let modifier = u64::from(bo.modifier());
    let mut planes = Vec::with_capacity(plane_count);
    let mut plane_sizes = Vec::with_capacity(plane_count);

    for idx in 0..plane_count {
        let plane_idx = u32::try_from(idx).unwrap_or(u32::MAX);
        let plane_idx_i32 = i32::try_from(idx).unwrap_or(i32::MAX);
        let fd = bo
            .fd_for_plane(plane_idx_i32)
            .or_else(|err| if plane_count == 1 { bo.fd() } else { Err(err) })
            .map_err(|_| PoolError::GbmFdExport { plane_idx })?;
        let offset = bo.offset(plane_idx_i32);
        let raw_stride = bo.stride_for_plane(plane_idx_i32);
        let stride = if raw_stride == 0 && plane_count == 1 {
            bo.stride()
        } else {
            raw_stride
        };
        let size = plane_byte_size(fd.as_fd(), offset, stride, height);
        planes.push(DmabufPlane {
            fd,
            plane_idx,
            offset,
            stride,
        });
        plane_sizes.push(size);
    }

    let descriptor = DmabufDescriptor {
        width,
        height,
        format,
        modifier,
        planes,
    };
    descriptor.validate()?;
    Ok(AllocatedDmabuf::new(descriptor, plane_sizes, Box::new(bo)))
}
