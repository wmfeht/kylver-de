// SPDX-License-Identifier: MIT

use super::{FrameGeometry, PixelFormat, PoolError, compute_frame_geometry};
use std::{
    fs,
    os::{
        fd::OwnedFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
};

pub const MAX_DMABUF_PLANES: usize = 4;

pub const DEFAULT_DRM_DEVICE_DIR: &str = "/dev/dri";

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
    resolve_render_node_in_dir(Path::new(DEFAULT_DRM_DEVICE_DIR), dev_t)
}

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
