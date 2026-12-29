// SPDX-License-Identifier: MIT

use super::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, FrameGeometry, PixelFormat, PoolError,
    compute_frame_geometry,
};
use rustix::fs::{SeekFrom, major, minor, seek};
use std::{
    fs,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

pub const MAX_DMABUF_PLANES: usize = 4;

pub const DEFAULT_DRM_DEVICE_DIR: &str = "/dev/dri";

pub const DEFAULT_SYSFS_DEV_CHAR_DIR: &str = "/sys/dev/char";

#[must_use]
pub fn decode_dmabuf_dev_t(bytes: &[u8]) -> Option<u64> {
    if let Ok(arr) = <[u8; 8]>::try_from(bytes) {
        Some(u64::from_ne_bytes(arr))
    } else if let Ok(arr) = <[u8; 4]>::try_from(bytes) {
        Some(u64::from(u32::from_ne_bytes(arr)))
    } else {
        None
    }
}

#[must_use]
pub fn decode_dmabuf_modifiers(bytes: &[u8]) -> Vec<u64> {
    bytes
        .as_chunks::<8>()
        .0
        .iter()
        .copied()
        .map(u64::from_ne_bytes)
        .collect()
}

#[must_use]
pub fn resolve_render_node_for_dev_t(dev_t: u64) -> Option<PathBuf> {
    resolve_render_node_in_dirs(
        Path::new(DEFAULT_DRM_DEVICE_DIR),
        Path::new(DEFAULT_SYSFS_DEV_CHAR_DIR),
        dev_t,
    )
}

#[must_use]
pub fn resolve_render_node_in_dir(dir: &Path, dev_t: u64) -> Option<PathBuf> {
    resolve_render_node_in_dirs(dir, Path::new(DEFAULT_SYSFS_DEV_CHAR_DIR), dev_t)
}

#[must_use]
pub fn resolve_render_node_in_dirs(
    dev_dir: &Path,
    sysfs_dev_char_dir: &Path,
    dev_t: u64,
) -> Option<PathBuf> {
    let mut card_fallback: Option<PathBuf> = None;
    if let Ok(entries) = fs::read_dir(dev_dir) {
        for entry in entries.flatten() {
            match matching_node(&entry, dev_t) {
                Some(DrmNode::Render) => return Some(entry.path()),
                Some(DrmNode::Card) if card_fallback.is_none() => {
                    card_fallback = Some(entry.path());
                }
                _ => {}
            }
        }
    }

    find_sibling_render_node(dev_dir, sysfs_dev_char_dir, dev_t).or(card_fallback)
}

fn find_sibling_render_node(
    dev_dir: &Path,
    sysfs_dev_char_dir: &Path,
    dev_t: u64,
) -> Option<PathBuf> {
    let drm_dir = sysfs_dev_char_dir
        .join(format!("{}:{}", major(dev_t), minor(dev_t)))
        .join("device")
        .join("drm");
    let entries = fs::read_dir(drm_dir).ok()?;
    let mut candidates: Vec<(u32, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let number = parse_render_node_number(&name)?;
            Some((number, name))
        })
        .collect();
    candidates.sort_by_key(|(number, _)| *number);

    for (_, name) in candidates {
        let candidate = dev_dir.join(name);
        if fs::metadata(&candidate).is_ok_and(|meta| !meta.file_type().is_dir()) {
            return Some(candidate);
        }
    }
    None
}

fn parse_render_node_number(name: &str) -> Option<u32> {
    let suffix = name.strip_prefix("renderD")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<u32>().ok()
}

enum DrmNode {
    Render,
    Card,
}

fn matching_node(entry: &fs::DirEntry, dev_t: u64) -> Option<DrmNode> {
    let file_name = entry.file_name();
    let name = file_name.to_str()?;
    let node = if name.starts_with("renderD") {
        DrmNode::Render
    } else if name.starts_with("card") {
        DrmNode::Card
    } else {
        return None;
    };
    let meta = entry.metadata().ok()?;
    (meta.file_type().is_char_device() && meta.rdev() == dev_t).then_some(node)
}

#[must_use]
pub fn plane_byte_size(fd: BorrowedFd<'_>, offset: u32, stride: u32, height: u32) -> u32 {
    let fallback = stride.saturating_mul(height);
    let prev_pos = seek(fd, SeekFrom::Current(0)).ok();
    let end = seek(fd, SeekFrom::End(0));
    // Restore the cursor so callers using sequential reads on memfds are unaffected.
    if let Some(pos) = prev_pos {
        let _ = seek(fd, SeekFrom::Start(pos));
    }
    let Ok(end) = end else {
        return fallback;
    };
    let available = end.saturating_sub(u64::from(offset));
    if available == 0 {
        fallback
    } else {
        u32::try_from(available).unwrap_or(u32::MAX)
    }
}

#[derive(Debug)]
pub struct DmabufPlane {
    pub fd: OwnedFd,
    pub plane_idx: u32,
    pub offset: u32,
    pub stride: u32,
}

#[derive(Debug)]
pub struct DmabufDescriptor {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub modifier: u64,
    pub planes: Vec<DmabufPlane>,
}

impl DmabufDescriptor {
    pub fn validate(&self) -> Result<FrameGeometry, PoolError> {
        if self.planes.is_empty() {
            return Err(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF descriptor must contain at least one plane",
            ));
        }
        if self.planes.len() > MAX_DMABUF_PLANES {
            return Err(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF descriptor exceeds maximum plane count (4)",
            ));
        }
        let geom = compute_frame_geometry(self.width, self.height, self.format)?;
        let mut seen_planes = [false; MAX_DMABUF_PLANES];
        for plane in &self.planes {
            self.validate_plane(plane, geom, &mut seen_planes)?;
        }
        Ok(geom)
    }

    fn validate_plane(
        &self,
        plane: &DmabufPlane,
        geom: FrameGeometry,
        seen_planes: &mut [bool; MAX_DMABUF_PLANES],
    ) -> Result<(), PoolError> {
        let idx = usize::try_from(plane.plane_idx).unwrap_or(usize::MAX);
        if idx >= MAX_DMABUF_PLANES {
            return Err(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF plane index exceeds maximum plane count",
            ));
        }
        if seen_planes[idx] {
            return Err(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF descriptor contains duplicate plane index",
            ));
        }
        seen_planes[idx] = true;
        if plane.stride == 0 {
            return Err(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF plane stride must be non-zero",
            ));
        }
        if i32::try_from(plane.stride).is_err() {
            return Err(PoolError::ArithmeticOverflow {
                width: self.width,
                height: self.height,
                operation: "DMA-BUF plane stride exceeds i32::MAX",
            });
        }
        // Compressed auxiliary planes and tiled modifiers can have strides smaller than width * bpp.
        let enforce_min_stride = plane.plane_idx == 0
            && matches!(
                self.modifier,
                DRM_FORMAT_MOD_LINEAR | DRM_FORMAT_MOD_INVALID
            );
        if enforce_min_stride && plane.stride < geom.stride {
            return Err(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF plane stride is smaller than minimum row bytes",
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn plane_byte_size_for(&self, plane: &DmabufPlane) -> u32 {
        plane_byte_size(plane.fd.as_fd(), plane.offset, plane.stride, self.height)
    }

    #[must_use]
    pub fn plane_sizes(&self) -> Vec<u32> {
        self.planes
            .iter()
            .map(|plane| self.plane_byte_size_for(plane))
            .collect()
    }

    pub fn dup_primary_plane_fd(&self) -> Result<OwnedFd, PoolError> {
        let primary = self
            .planes
            .first()
            .ok_or(PoolError::InvalidDmabufDescriptor(
                "DMA-BUF descriptor has no primary plane",
            ))?;
        primary.fd.try_clone().map_err(PoolError::FdDup)
    }
}
