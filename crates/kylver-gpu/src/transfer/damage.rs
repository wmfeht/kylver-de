// SPDX-License-Identifier: MIT

use std::collections::{HashMap, VecDeque};

const MAX_DAMAGE_HISTORY: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl TransferRect {
    #[must_use]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    #[must_use]
    pub fn clamp_to(self, max_w: u32, max_h: u32) -> Option<Self> {
        let within_bounds = self.x < max_w && self.y < max_h;
        if !within_bounds {
            return None;
        }
        let width = self.width.min(max_w - self.x);
        let height = self.height.min(max_h - self.y);
        if width == 0 || height == 0 {
            return None;
        }
        Some(Self {
            x: self.x,
            y: self.y,
            width,
            height,
        })
    }

    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self
            .x
            .saturating_add(self.width)
            .max(other.x.saturating_add(other.width));
        let y1 = self
            .y
            .saturating_add(self.height)
            .max(other.y.saturating_add(other.height));
        Self {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }
}

#[derive(Debug, Default)]
pub struct DamageAgeTracker {
    current_seq: u64,
    last_written_seq: HashMap<u64, u64>,
    history: VecDeque<(u64, Vec<TransferRect>)>,
}

impl DamageAgeTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate_slot(&mut self, slot_key: u64) {
        self.last_written_seq.remove(&slot_key);
    }

    pub fn invalidate_all(&mut self) {
        self.last_written_seq.clear();
        self.history.clear();
    }

    fn valid_last_seq(&self, slot_key: u64) -> Option<u64> {
        let last_seq = *self.last_written_seq.get(&slot_key)?;
        if let Some((oldest, _)) = self.history.front()
            && last_seq.saturating_add(1) < *oldest
        {
            return None;
        }
        if self.history.is_empty() && last_seq < self.current_seq {
            return None;
        }
        Some(last_seq)
    }

    fn merge_rects(
        acc: Option<TransferRect>,
        rects: &[TransferRect],
        extent: (u32, u32),
    ) -> Option<TransferRect> {
        rects.iter().copied().fold(acc, |current, rect| {
            rect.clamp_to(extent.0, extent.1)
                .map_or(current, |clamped| {
                    Some(current.map_or(clamped, |prev| prev.union(clamped)))
                })
        })
    }

    #[must_use]
    pub fn plan_copy_rects(
        &self,
        slot: (u64, bool),
        frame_damage: &[TransferRect],
        extent: (u32, u32),
    ) -> (bool, Vec<TransferRect>) {
        let (slot_key, initialized) = slot;
        let full = TransferRect::full(extent.0, extent.1);
        if !initialized || frame_damage.is_empty() {
            return (true, vec![full]);
        }
        let Some(last_seq) = self.valid_last_seq(slot_key) else {
            return (true, vec![full]);
        };
        let missed = self
            .history
            .iter()
            .filter(|(seq, _)| *seq > last_seq)
            .fold(None, |acc, (_, rects)| {
                Self::merge_rects(acc, rects, extent)
            });
        let merged = Self::merge_rects(missed, frame_damage, extent);
        match merged {
            Some(rect) => (rect == full, vec![rect]),
            None => (true, vec![full]),
        }
    }

    pub fn record_write(
        &mut self,
        slot_key: u64,
        frame_damage: &[TransferRect],
        extent: (u32, u32),
    ) {
        self.current_seq = self.current_seq.saturating_add(1);
        self.last_written_seq.insert(slot_key, self.current_seq);
        // Empty frame_damage signifies a full-frame redraw, so record the full extent
        // for other already-initialized swapchain slots.
        let recorded = if frame_damage.is_empty() {
            vec![TransferRect::full(extent.0, extent.1)]
        } else {
            frame_damage.to_vec()
        };
        self.history.push_back((self.current_seq, recorded));
        while self.history.len() > MAX_DAMAGE_HISTORY {
            let _ = self.history.pop_front();
        }
    }
}
