// SPDX-License-Identifier: MIT

//! DMA-BUF device discovery and plane descriptor validation.

use super::{FrameGeometry, PixelFormat, PoolError, compute_frame_geometry};
use std::{
    fs,
    os::{
        fd::OwnedFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

/// Maximum number of DMA-BUF memory planes accepted by `zwp_linux_dmabuf_v1`.
pub const MAX_DMABUF_PLANES: usize = 4;

/// Default DRM render-node directory scanned when resolving a `dmabuf_device` `dev_t`.
pub const DEFAULT_DRM_DEVICE_DIR: &str = "/dev/dri";

/// Decodes a native-endian Linux `dev_t` payload received from
/// `ext_image_copy_capture_session_v1::dmabuf_device`.
///
/// Accepts both 8-byte (`u64`, Linux x86_64/aarch64 glibc/musl) and 4-byte (`u32`) `dev_t` arrays.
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

/// Decodes a native-endian array of 64-bit DRM format modifiers from
/// `ext_image_copy_capture_session_v1::dmabuf_format`.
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

/// Resolves `/dev/dri/renderD*` (or `card*` fallback) matching the given `dev_t` from
/// `ext_image_copy_capture_session_v1::dmabuf_device`.
#[must_use]
pub fn resolve_render_node_for_dev_t(dev_t: u64) -> Option<PathBuf> {
    resolve_render_node_in_dir(Path::new(DEFAULT_DRM_DEVICE_DIR), dev_t)
}

/// Resolves a DRM render node inside `dir` whose `st_rdev` matches `dev_t`.
///
/// Prefers `renderD*` entries over `card*` entries when both exist.
#[must_use]
pub fn resolve_render_node_in_dir(dir: &Path, dev_t: u64) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut card_fallback: Option<PathBuf> = None;

    for entry in entries.flatten() {
        match matching_node(&entry, dev_t) {
            Some(DrmNode::Render) => return Some(entry.path()),
            Some(DrmNode::Card) if card_fallback.is_none() => card_fallback = Some(entry.path()),
            _ => {}
        }
    }

    card_fallback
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

/// Single memory plane of an externally allocated DMA-BUF object.
#[derive(Debug)]
pub struct DmabufPlane {
    /// Prime DMA-BUF file descriptor (`CLOEXEC`).
    pub fd: OwnedFd,
    /// Zero-based plane index (`0..MAX_DMABUF_PLANES`).
    pub plane_idx: u32,
    /// Byte offset of this plane within `fd`.
    pub offset: u32,
    /// Row stride of this plane in bytes.
    pub stride: u32,
}

/// Descriptor for an externally allocated DMA-BUF ready for `zwp_linux_dmabuf_v1` import and
/// PipeWire `SPA_DATA_DmaBuf` sharing.
#[derive(Debug)]
pub struct DmabufDescriptor {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixel format matching the DRM FourCC of the DMA-BUF.
    pub format: PixelFormat,
    /// 64-bit DRM format modifier.
    pub modifier: u64,
    /// Ordered plane descriptors (`1..=MAX_DMABUF_PLANES`).
    pub planes: Vec<DmabufPlane>,
}

impl DmabufDescriptor {
    /// Validates descriptor dimensions, plane count, unique plane indices, and per-plane stride
    /// bounds.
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
            if i32::try_from(plane.stride).is_err() {
                return Err(PoolError::ArithmeticOverflow {
                    width: self.width,
                    height: self.height,
                    operation: "DMA-BUF plane stride exceeds i32::MAX",
                });
            }
            if plane.stride < geom.stride {
                return Err(PoolError::InvalidDmabufDescriptor(
                    "DMA-BUF plane stride is smaller than minimum row bytes",
                ));
            }
        }
        Ok(geom)
    }

    /// Duplicates plane 0's FD with `CLOEXEC` for sharing into PipeWire `SPA_DATA_DmaBuf`.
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
