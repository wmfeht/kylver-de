// SPDX-License-Identifier: MIT

//! Internal staging slot state and ring allocation policy.
use super::{AsyncCaptureReadback, CapturePixelFormat, VulkanHostContext, create_staging_buffer};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy)]
pub(super) struct CopyMetadata {
    pub(super) generation: u64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) padded_bytes_per_row: u32,
    pub(super) required_bytes: u64,
    pub(super) pixel_format: CapturePixelFormat,
}

pub(super) type MapOutcomeSlot = Arc<Mutex<Option<Result<(), wgpu::BufferAsyncError>>>>;

pub(super) enum SlotState {
    Idle,
    Encoded(CopyMetadata),
    Mapping {
        meta: CopyMetadata,
        ready: Arc<AtomicBool>,
        outcome: MapOutcomeSlot,
    },
}

impl fmt::Debug for SlotState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Idle => f.write_str("Idle"),
            Self::Encoded(meta) => f.debug_tuple("Encoded").field(meta).finish(),
            Self::Mapping { meta, ready, .. } => f
                .debug_struct("Mapping")
                .field("meta", meta)
                .field("ready", &ready.load(Ordering::Acquire))
                .finish_non_exhaustive(),
        }
    }
}

pub(super) struct StagingSlot {
    pub(super) buffer: Option<wgpu::Buffer>,
    pub(super) capacity_bytes: u64,
    pub(super) state: SlotState,
}

impl fmt::Debug for StagingSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StagingSlot")
            .field("has_buffer", &self.buffer.is_some())
            .field("capacity_bytes", &self.capacity_bytes)
            .field("state", &self.state)
            .finish()
    }
}

impl StagingSlot {
    pub(super) const fn new() -> Self {
        Self {
            buffer: None,
            capacity_bytes: 0,
            state: SlotState::Idle,
        }
    }

    pub(super) const fn is_idle(&self) -> bool {
        matches!(self.state, SlotState::Idle)
    }
}

impl AsyncCaptureReadback {
    pub(super) fn evict_slot(&mut self, slot_index: usize) {
        if let Some(slot) = self.slots.get_mut(slot_index) {
            slot.buffer = None;
            slot.capacity_bytes = 0;
            slot.state = SlotState::Idle;
        }
    }

    pub(super) fn find_idle_slot(&mut self) -> Option<usize> {
        let len = self.slots.len();
        for offset in 0..len {
            let idx = (self.next_slot_cursor + offset) % len;
            if self.slots[idx].is_idle() {
                self.next_slot_cursor = (idx + 1) % len;
                return Some(idx);
            }
        }
        None
    }

    pub(super) fn ensure_slot_capacity(
        &mut self,
        ctx: &VulkanHostContext,
        slot_index: usize,
        required_bytes: u64,
    ) {
        let slot = &mut self.slots[slot_index];
        if slot.buffer.is_some() && slot.capacity_bytes >= required_bytes {
            return;
        }
        slot.buffer = Some(create_staging_buffer(
            ctx,
            required_bytes,
            "kylver-capture-readback-slot",
        ));
        slot.capacity_bytes = required_bytes;
        self.buffer_allocation_count = self.buffer_allocation_count.saturating_add(1);
    }

    pub(super) fn allocate_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        generation
    }
}
