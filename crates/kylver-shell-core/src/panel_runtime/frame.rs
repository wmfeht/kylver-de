// SPDX-License-Identifier: MIT

//! Frame sequencing, glyph uploads, and shared ring growth.

use std::os::fd::{BorrowedFd, OwnedFd};

use kylver_protocol::shm_ring::{
    FrameCommitMeta, PanelGlassSpec, RING_SLOTS, RingLayout, ShmRingWriter,
};
use rune::text::ATLAS_SIZE;

use super::images::ImageBytes;
use super::{CpuPanelRuntime, PanelRuntimeError};

/// Compact initial instance capacity per ring slot; rings grow on demand when frames exceed it.
pub const COMPACT_MAX_INSTANCES: u32 = 256;

/// Compact initial glyph atlas row height per ring slot; rings grow on demand when glyphs exceed it.
pub const COMPACT_ATLAS_HEIGHT: u32 = 128;

pub(super) fn compact_ring_layout() -> Result<RingLayout, PanelRuntimeError> {
    Ok(RingLayout::new(
        COMPACT_MAX_INSTANCES,
        ATLAS_SIZE,
        COMPACT_ATLAS_HEIGHT,
    )?)
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[expect(
    unsafe_code,
    reason = "glibc malloc_trim(0) has no safe std wrapper and returns freed heap pages after compacting hidden panels"
)]
pub(crate) fn trim_process_heap() {
    // SAFETY: `malloc_trim(0)` is thread-safe in glibc and takes no pointers.
    unsafe {
        let _ = libc::malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn trim_process_heap() {}

pub(super) fn create_ring(
    panel_id: &str,
    layout: RingLayout,
) -> Result<ShmRingWriter, PanelRuntimeError> {
    let mut name = String::from("kylver-");
    for ch in panel_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':') {
            name.push(ch);
        } else {
            name.push('_');
        }
        if name.len() >= 48 {
            break;
        }
    }
    Ok(ShmRingWriter::create(&name, layout)?)
}

impl<S: 'static> CpuPanelRuntime<S> {
    /// Returns the stable panel identifier.
    #[must_use]
    pub fn panel_id(&self) -> &str {
        &self.panel_id
    }

    /// Returns the current backing [`RingLayout`].
    #[must_use]
    pub const fn ring_layout(&self) -> &RingLayout {
        self.ring.layout()
    }

    /// Returns a borrowed `memfd` file descriptor for `kylver_shell_panel_v1.attach_ring`.
    #[must_use]
    pub fn ring_fd(&self) -> BorrowedFd<'_> {
        self.ring.as_fd()
    }

    /// Duplicates the backing `memfd` descriptor into an owned handle (useful for tests).
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError::ShmRing`] if duplicating the descriptor fails.
    pub fn try_clone_ring_fd(&self) -> Result<OwnedFd, PanelRuntimeError> {
        Ok(self.ring.try_clone_fd()?)
    }

    /// Returns the total byte length of the active `memfd` ring.
    #[must_use]
    pub fn ring_byte_size(&self) -> u32 {
        self.ring.byte_size_u32()
    }

    /// Returns `true` and clears the reattach flag when the `memfd` ring was created or grown and
    /// needs `kylver_shell_panel_v1.attach_ring`.
    pub fn take_ring_reattach(&mut self) -> bool {
        std::mem::replace(&mut self.ring_needs_reattach, false)
    }

    /// Shrinks an oversized `memfd` ring back to the compact initial layout
    /// ([`COMPACT_MAX_INSTANCES`], [`COMPACT_ATLAS_HEIGHT`]) while a panel is hidden.
    ///
    /// Leaves Rune's retained `instances` intact so incremental paint-keep stays valid, and marks
    /// glyph and image atlases for full resync so the next visible frame restores all pixels
    /// without visual or state loss.
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the compact replacement ring fails.
    pub fn compact_hidden_buffers(&mut self) -> Result<bool, PanelRuntimeError> {
        let cur = *self.ring.layout();
        let ring_grown = cur.max_instances() > COMPACT_MAX_INSTANCES
            || cur.atlas_max_height() > COMPACT_ATLAS_HEIGHT
            || cur.image_region_bytes() > 0;
        if !ring_grown {
            return Ok(false);
        }

        let compact = compact_ring_layout()?;
        self.ring = create_ring(self.panel_id(), compact)?;
        self.ring_needs_reattach = true;
        self.force_full_atlas_resync = true;
        self.force_full_image_resync = true;
        self.last_image_pages.clear();
        self.last_image_pages.shrink_to_fit();
        self.next_slot = 0;
        self.in_flight_seq = None;
        self.dirty = true;
        tracing::debug!(
            panel_id = %self.panel_id,
            prev_bytes = cur.total_byte_size(),
            next_bytes = self.ring.byte_size(),
            "compacted hidden panel memfd ring"
        );
        Ok(true)
    }

    /// Returns the last committed monotonic frame sequence number (`0` before the first commit).
    #[must_use]
    pub const fn frame_seq(&self) -> u32 {
        self.frame_seq
    }

    /// Returns the highest page-0 `R8` glyph atlas row observed so far.
    #[must_use]
    pub const fn max_seen_atlas_row(&self) -> u32 {
        self.max_seen_row
    }

    /// Acknowledges compositor completion of `(slot_idx, frame_seq)`.
    pub fn on_frame_done(&mut self, _slot_idx: u32, frame_seq: u32) {
        if self.in_flight_seq == Some(frame_seq) {
            self.in_flight_seq = None;
        }
    }

    /// Returns `true` if a committed frame is awaiting `frame_done` from the compositor.
    #[must_use]
    pub const fn has_frame_in_flight(&self) -> bool {
        self.in_flight_seq.is_some()
    }

    /// Steps Rune by `dt` seconds only when dirty, animating, or resyncing, writes raw 128-byte
    /// instances and dirty `R8` atlas rows into the alternating `memfd` ring slot, and returns
    /// `Ok(Some(meta))` for `kylver_shell_panel_v1.commit_frame` (or `Ok(None)` when idle).
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if growing or writing the `memfd` ring fails.
    pub fn step_frame(
        &mut self,
        dt: f64,
        glass: PanelGlassSpec,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        if !self.needs_frame() {
            return Ok(None);
        }

        let safe_dt = if dt.is_finite() && dt >= 0.0 {
            dt.min(0.1)
        } else {
            0.0
        };
        let animating = self.runtime.frame(safe_dt);

        let instance_count = self.runtime.instances.len();
        let atlas_data_len = self.runtime.text.atlas.data.len();
        let atlas_height = u32::try_from(atlas_data_len / ATLAS_SIZE as usize).map_err(|_| {
            PanelRuntimeError::CapacityOverflow {
                reason: "glyph atlas height overflowed u32",
            }
        })?;

        let image_bytes = self.image_bytes()?;
        self.ensure_ring_capacity(instance_count, atlas_height, image_bytes)?;

        let (atlas_dirty_y_start, atlas_dirty_y_end) = self.take_glyph_rows(atlas_height);
        let slot = self.next_slot;
        self.next_slot = (self.next_slot + 1) % RING_SLOTS;
        self.frame_seq = self.frame_seq.wrapping_add(1).max(1);

        let instance_bytes: &[u8] = bytemuck::cast_slice(&self.runtime.instances);
        let written_instances = self.ring.write_slot_instances(slot, instance_bytes)?;

        self.write_glyph_rows(slot, atlas_dirty_y_start, atlas_dirty_y_end)?;
        self.write_image_delta(slot)?;

        self.dirty = false;
        self.wants_next_frame = animating;
        self.in_flight_seq = Some(self.frame_seq);

        Ok(Some(FrameCommitMeta {
            slot_idx: slot as u32,
            frame_seq: self.frame_seq,
            instance_count: written_instances,
            atlas_dirty_y_start,
            atlas_dirty_y_end,
            atlas_width: ATLAS_SIZE,
            atlas_height,
            glass,
            wants_next_frame: animating,
        }))
    }

    fn take_glyph_rows(&mut self, atlas_height: u32) -> (u32, u32) {
        let current_resets = self.runtime.text.atlas.resets();
        if current_resets != self.last_atlas_resets {
            self.last_atlas_resets = current_resets;
            self.max_seen_row = 0;
            self.force_full_atlas_resync = true;
        }

        let raw_dirty = self.runtime.text.atlas.dirty.take();
        if let Some((_, y1)) = raw_dirty {
            self.max_seen_row = self.max_seen_row.max(y1).min(atlas_height);
        }
        if atlas_height > self.last_atlas_height && self.last_atlas_height > 0 {
            // Resend all previously populated rows when Rune's page-0 atlas grows.
            self.force_full_atlas_resync = true;
        }
        self.last_atlas_height = atlas_height;

        if self.force_full_atlas_resync {
            self.force_full_atlas_resync = false;
            return (0, self.max_seen_row.min(atlas_height));
        }
        let Some((y0, y1)) = raw_dirty else {
            return (0, 0);
        };
        let start = y0.min(atlas_height);
        let end = y1.min(atlas_height);
        if end > start { (start, end) } else { (0, 0) }
    }

    fn write_glyph_rows(
        &mut self,
        slot: usize,
        start: u32,
        end: u32,
    ) -> Result<(), PanelRuntimeError> {
        if end > start {
            let start_byte = (start as usize) * (ATLAS_SIZE as usize);
            let end_byte = (end as usize) * (ATLAS_SIZE as usize);
            let dirty_slice = &self.runtime.text.atlas.data[start_byte..end_byte];
            self.ring
                .write_slot_atlas_rows(slot, start, end, dirty_slice)?;
        }
        Ok(())
    }

    fn ensure_ring_capacity(
        &mut self,
        needed_instances: usize,
        needed_atlas_height: u32,
        image_bytes: ImageBytes,
    ) -> Result<(), PanelRuntimeError> {
        let cur = *self.ring.layout();
        let needs_instances_growth = needed_instances > cur.max_instances() as usize;
        let needs_atlas_growth = needed_atlas_height > cur.atlas_max_height();
        let needs_image_growth = image_bytes.delta > cur.image_region_bytes();
        let needs_growth = needs_instances_growth || needs_atlas_growth || needs_image_growth;
        if !needs_growth {
            return Ok(());
        }

        let next_instances_usize = if needs_instances_growth {
            needed_instances
                .checked_next_power_of_two()
                .ok_or(PanelRuntimeError::CapacityOverflow {
                    reason: "instance capacity overflowed usize",
                })?
                .max(cur.max_instances() as usize)
        } else {
            cur.max_instances() as usize
        };
        let next_instances = u32::try_from(next_instances_usize).map_err(|_| {
            PanelRuntimeError::CapacityOverflow {
                reason: "instance capacity overflowed u32",
            }
        })?;

        let next_atlas_height = if needs_atlas_growth {
            needed_atlas_height
                .checked_next_power_of_two()
                .unwrap_or(ATLAS_SIZE)
                .min(ATLAS_SIZE)
                .max(cur.atlas_max_height())
        } else {
            cur.atlas_max_height()
        };

        let next_image_region_bytes = image_bytes.region_capacity(&cur)?;
        let next_layout = RingLayout::with_image_region(
            next_instances,
            ATLAS_SIZE,
            next_atlas_height,
            next_image_region_bytes,
        )?;
        self.ring = create_ring(self.panel_id(), next_layout)?;
        self.ring_needs_reattach = true;
        self.force_full_atlas_resync = true;
        if next_image_region_bytes > 0 {
            self.force_full_image_resync = true;
        }
        self.next_slot = 0;
        tracing::debug!(
            panel_id = %self.panel_id,
            max_instances = next_instances,
            atlas_max_height = next_atlas_height,
            image_region_bytes = next_image_region_bytes,
            byte_size = self.ring.byte_size(),
            "grew panel memfd ring"
        );
        Ok(())
    }
}
