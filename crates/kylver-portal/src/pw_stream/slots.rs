// SPDX-License-Identifier: MIT

use std::{
    fs::File,
    io,
    os::fd::{AsFd, OwnedFd},
};

use rustix::fs::{MemfdFlags, ftruncate, memfd_create};

use crate::dmabuf_pool::{
    AllocatedDmabuf, BufferAllocationKind, DmabufAllocatorBackend, DmabufDescriptor, DmabufPlane,
    PixelFormat, PoolError, compute_frame_geometry,
};

pub const MAX_OUTSTANDING_LEASES: usize = 1;

#[derive(Debug)]
pub enum PwBufferExport {
    Dmabuf(DmabufDescriptor),
    MemFd {
        fd: OwnedFd,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        byte_size: usize,
    },
}

#[derive(Debug)]
pub(super) enum SlotBacking {
    Dmabuf(AllocatedDmabuf),
    MemFd {
        file: File,
        width: u32,
        height: u32,
        stride: u32,
        format: PixelFormat,
        byte_size: usize,
    },
}

impl SlotBacking {
    pub(super) fn export_for_wayland(&self) -> Result<PwBufferExport, PoolError> {
        match self {
            Self::Dmabuf(alloc) => {
                let mut planes = Vec::with_capacity(alloc.descriptor.planes.len());
                for plane in &alloc.descriptor.planes {
                    planes.push(DmabufPlane {
                        fd: plane.fd.try_clone().map_err(PoolError::FdDup)?,
                        plane_idx: plane.plane_idx,
                        offset: plane.offset,
                        stride: plane.stride,
                    });
                }
                Ok(PwBufferExport::Dmabuf(DmabufDescriptor {
                    width: alloc.descriptor.width,
                    height: alloc.descriptor.height,
                    format: alloc.descriptor.format,
                    modifier: alloc.descriptor.modifier,
                    planes,
                }))
            }
            Self::MemFd {
                file,
                width,
                height,
                stride,
                format,
                byte_size,
            } => Ok(PwBufferExport::MemFd {
                fd: file
                    .as_fd()
                    .try_clone_to_owned()
                    .map_err(PoolError::FdDup)?,
                width: *width,
                height: *height,
                stride: *stride,
                format: *format,
                byte_size: *byte_size,
            }),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SlotOwnership {
    PipeWireOwned,
    LeasedToWayland,
}

#[derive(Debug)]
pub(super) struct SlotEntry {
    pub(super) slot_id: u64,
    pub(super) pool_generation: u64,
    pub(super) raw_ptr: usize,
    pub(super) ownership: SlotOwnership,
    pub(super) has_cursor_meta: bool,
    pub(super) backing: SlotBacking,
}

#[derive(Debug, Default)]
pub(super) struct SlotTable {
    entries: Vec<SlotEntry>,
    next_slot_id: u64,
}

impl SlotTable {
    pub(super) fn new() -> Self {
        Self {
            entries: Vec::new(),
            next_slot_id: 1,
        }
    }

    pub(super) fn insert(
        &mut self,
        pool_generation: u64,
        raw_ptr: usize,
        backing: SlotBacking,
        has_cursor_meta: bool,
    ) -> u64 {
        let slot_id = self.next_slot_id;
        self.next_slot_id = self.next_slot_id.saturating_add(1).max(1);
        self.entries.push(SlotEntry {
            slot_id,
            pool_generation,
            raw_ptr,
            ownership: SlotOwnership::PipeWireOwned,
            has_cursor_meta,
            backing,
        });
        slot_id
    }

    pub(super) fn remove_by_raw_ptr(&mut self, raw_ptr: usize) -> Option<SlotEntry> {
        let pos = self.entries.iter().position(|e| e.raw_ptr == raw_ptr)?;
        Some(self.entries.swap_remove(pos))
    }

    pub(super) fn find_by_raw_ptr(&self, raw_ptr: usize) -> Option<&SlotEntry> {
        self.entries.iter().find(|e| e.raw_ptr == raw_ptr)
    }

    pub(super) fn find_by_slot_id_mut(
        &mut self,
        pool_generation: u64,
        slot_id: u64,
    ) -> Option<&mut SlotEntry> {
        self.entries
            .iter_mut()
            .find(|e| e.pool_generation == pool_generation && e.slot_id == slot_id)
    }

    pub(super) fn leased_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.ownership == SlotOwnership::LeasedToWayland)
            .count()
    }

    pub(super) fn can_lease(&self) -> bool {
        self.leased_count() < MAX_OUTSTANDING_LEASES
    }

    pub(super) fn try_mark_leased(&mut self, raw_ptr: usize) -> Option<(u64, u64)> {
        if !self.can_lease() {
            return None;
        }
        let entry = self.entries.iter_mut().find(|e| e.raw_ptr == raw_ptr)?;
        if entry.ownership != SlotOwnership::PipeWireOwned {
            return None;
        }
        entry.ownership = SlotOwnership::LeasedToWayland;
        Some((entry.pool_generation, entry.slot_id))
    }

    pub(super) fn mark_returned(&mut self, pool_generation: u64, slot_id: u64) -> Option<usize> {
        let entry = self.find_by_slot_id_mut(pool_generation, slot_id)?;
        if entry.ownership != SlotOwnership::LeasedToWayland {
            return None;
        }
        entry.ownership = SlotOwnership::PipeWireOwned;
        Some(entry.raw_ptr)
    }

    pub(super) fn any_cursor_meta(&self) -> bool {
        self.entries.iter().any(|e| e.has_cursor_meta)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

pub(super) fn allocate_slot_backing(
    allocator: &mut dyn DmabufAllocatorBackend,
    width: u32,
    height: u32,
    format: PixelFormat,
    allocation: BufferAllocationKind,
    slot_hint: u64,
) -> Result<SlotBacking, PoolError> {
    match allocation {
        BufferAllocationKind::Dmabuf { modifier } => {
            let alloc = allocator.allocate(width, height, format, modifier)?;
            Ok(SlotBacking::Dmabuf(alloc))
        }
        BufferAllocationKind::MemFd => allocate_memfd_backing(slot_hint, width, height, format),
    }
}

pub(super) fn allocate_memfd_backing(
    slot_hint: u64,
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<SlotBacking, PoolError> {
    let geometry = compute_frame_geometry(width, height, format)?;
    let name = format!("kylver-pw-memfd-{slot_hint}");
    let owned_fd = memfd_create(name, MemfdFlags::CLOEXEC)
        .map_err(|err| PoolError::MemfdCreate(io::Error::from(err)))?;
    let byte_size_u64 =
        u64::try_from(geometry.byte_size).map_err(|_| PoolError::ArithmeticOverflow {
            width,
            height,
            operation: "memfd byte_size to u64",
        })?;
    ftruncate(&owned_fd, byte_size_u64)
        .map_err(|err| PoolError::MemfdTruncate(io::Error::from(err)))?;
    Ok(SlotBacking::MemFd {
        file: File::from(owned_fd),
        width,
        height,
        stride: geometry.stride,
        format,
        byte_size: geometry.byte_size,
    })
}
