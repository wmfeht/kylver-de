// SPDX-License-Identifier: MIT

use kylver_portal::dmabuf_pool::{BufferSlotState, PixelFormat, PoolError, ShmBufferPool};

use super::actions::PoolResizeSpec;

pub struct PoolOps {
    pool: ShmBufferPool,
    slot_states: Vec<BufferSlotState>,
    expected_gen: u64,
}

impl PoolOps {
    pub fn new() -> Result<Self, String> {
        let pool = ShmBufferPool::new(160, 120, PixelFormat::Argb8888, 4)
            .map_err(|e| format!("ShmBufferPool::new failed: {e}"))?;
        Ok(Self {
            slot_states: vec![BufferSlotState::Free; pool.len()],
            expected_gen: pool.generation(),
            pool,
        })
    }

    pub fn generation(&self) -> u64 {
        self.pool.generation()
    }

    pub fn free_count(&self) -> usize {
        self.pool.counts().free
    }

    pub fn acquire(&mut self) -> Result<(), (String, String)> {
        let expected = self
            .slot_states
            .iter()
            .position(|&s| s == BufferSlotState::Free);
        let actual = self.pool.acquire_for_capture();
        if actual != expected {
            return Err((
                "pool-acquire-mismatch".to_owned(),
                format!("expected acquire {expected:?}, got {actual:?}"),
            ));
        }
        if let Some(idx) = actual {
            self.slot_states[idx] = BufferSlotState::Capturing;
            self.verify_slot_roundtrip(idx)?;
        }
        Ok(())
    }

    fn verify_slot_roundtrip(&self, idx: usize) -> Result<(), (String, String)> {
        let geom = self.pool.geometry();
        let sample = vec![0x42_u8; geom.byte_size];
        let slot = self.pool.slot(idx).expect("acquired slot exists");
        slot.write_bytes(&sample)
            .map_err(|e| ("pool-write".to_owned(), e.to_string()))?;
        let rgba = slot
            .read_rgba8()
            .map_err(|e| ("pool-read".to_owned(), e.to_string()))?;
        if rgba.len() != geom.byte_size {
            return Err((
                "pool-read-len".to_owned(),
                format!("expected {} RGBA bytes, got {}", geom.byte_size, rgba.len()),
            ));
        }
        Ok(())
    }

    pub fn queue(&mut self, slot: u8) -> Result<(), (String, String)> {
        let idx = usize::from(slot);
        let res = self.pool.mark_queued_in_pipewire(idx);
        let Some(&state) = self.slot_states.get(idx) else {
            return expect_pool_err(res, "pool-queue-oob", |e| {
                matches!(e, PoolError::InvalidSlotIndex { .. })
            });
        };
        if state == BufferSlotState::Capturing {
            res.map_err(|e| ("pool-queue-valid-failed".to_owned(), e.to_string()))?;
            self.slot_states[idx] = BufferSlotState::QueuedInPipeWire;
            return Ok(());
        }
        expect_pool_err(res, "pool-queue-invalid-accepted", |e| {
            matches!(e, PoolError::InvalidSlotTransition { .. })
        })
    }

    pub fn release(&mut self, slot: u8) -> Result<(), (String, String)> {
        let idx = usize::from(slot);
        let res = self.pool.release_slot(idx);
        let Some(&state) = self.slot_states.get(idx) else {
            return expect_pool_err(res, "pool-release-oob", |e| {
                matches!(e, PoolError::InvalidSlotIndex { .. })
            });
        };
        if state == BufferSlotState::Free {
            return expect_pool_err(res, "pool-double-release", |e| {
                matches!(e, PoolError::InvalidSlotTransition { .. })
            });
        }
        res.map_err(|e| ("pool-release-valid-failed".to_owned(), e.to_string()))?;
        self.slot_states[idx] = BufferSlotState::Free;
        Ok(())
    }

    pub fn resize(&mut self, spec: PoolResizeSpec) -> Result<(), (String, String)> {
        let fmt = if spec.alt_format {
            PixelFormat::Xrgb8888
        } else {
            PixelFormat::Argb8888
        };
        let same = self.pool.geometry().width == spec.width
            && self.pool.geometry().height == spec.height
            && self.pool.format() == fmt;
        self.pool
            .resize(spec.width, spec.height, fmt)
            .map_err(|e| ("pool-resize".to_owned(), e.to_string()))?;
        if !same {
            self.expected_gen += 1;
            self.slot_states.fill(BufferSlotState::Free);
        }
        if self.pool.generation() != self.expected_gen {
            return Err((
                "pool-resize-gen".to_owned(),
                format!(
                    "expected pool generation {}, got {}",
                    self.expected_gen,
                    self.pool.generation()
                ),
            ));
        }
        Ok(())
    }

    pub fn verify_invariants(&self) -> Result<(), (String, String)> {
        let counts = self.pool.counts();
        if counts.free + counts.capturing + counts.queued_in_pipewire != self.pool.len() {
            return Err((
                "pool-slot-count-conservation".to_owned(),
                format!(
                    "slot counts {counts:?} do not sum to len={}",
                    self.pool.len()
                ),
            ));
        }
        for (idx, &expected) in self.slot_states.iter().enumerate() {
            let actual = self.pool.slot(idx).map(|s| s.state());
            if actual != Some(expected) {
                return Err((
                    "pool-slot-state-drift".to_owned(),
                    format!("slot {idx}: expected {expected:?}, actual {actual:?}"),
                ));
            }
        }
        Ok(())
    }
}

fn expect_pool_err(
    res: Result<(), PoolError>,
    label: &str,
    pred: impl FnOnce(&PoolError) -> bool,
) -> Result<(), (String, String)> {
    match res {
        Err(ref err) if pred(err) => Ok(()),
        other => Err((
            label.to_owned(),
            format!("unexpected pool result: {other:?}"),
        )),
    }
}
