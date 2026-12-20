// SPDX-License-Identifier: MIT

//! Host-side mirror of a client panel's CPU-rasterized `R8` glyph [`rune::text::Atlas`].
//!
//! # Glyph Atlas Growth Gotcha
//!
//! Rune's GPU `Renderer` starts page 0 of its glyph atlas texture at [`ATLAS_START_ROWS`] (`256`
//! rows × `2048` texels) and grows it in powers of two (`256 → 512 → 1024 → 2048`) whenever
//! `atlas.page_rows(0)` exceeds the current GPU texture height. When growing, `Renderer`
//! allocates a fresh zeroed GPU texture and calls `atlas.resend_page(0)`.
//!
//! Because the host-side mirror [`Atlas`] never runs Rune's internal shelf allocator, its shelf
//! metadata is empty and `resend_page(0)` alone will **not** re-mark previously uploaded rows.
//! [`MirrorAtlas`] solves this by tracking `gpu_atlas_height` and `max_seen_row` explicitly and
//! widening `atlas.dirty` to `0..upload_end` whenever the atlas height grows or
//! [`MirrorAtlas::invalidate`] is called on `gpu_reset`.

use kylver_protocol::shm_ring::{FrameCommitMeta, ShmRingReader};
use rune::text::{ATLAS_SIZE, Atlas};

use crate::error::GpuError;

/// Initial row height of page 0 of Rune's GPU glyph atlas texture (`256` rows).
pub const ATLAS_START_ROWS: u32 = 256;

/// Fixed width in texels of a Rune glyph atlas page (`2048` texels, `R8`).
pub const ATLAS_PAGE_WIDTH: u32 = ATLAS_SIZE;

/// Maximum height in texels of a Rune glyph atlas page (`2048` texels, `R8`).
pub const ATLAS_PAGE_MAX_HEIGHT: u32 = ATLAS_SIZE;

/// Minimum CPU row allocation step matching Rune's `ATLAS_CPU_START_ROWS`.
const ATLAS_CPU_START_ROWS: u32 = 128;

/// Host-side mirror of a single out-of-process panel's `R8` glyph atlas page 0.
pub struct MirrorAtlas {
    atlas: Atlas,
    gpu_atlas_height: u32,
    max_seen_row: u32,
    force_full_upload: bool,
    row_scratch: Vec<u8>,
}

impl std::fmt::Debug for MirrorAtlas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MirrorAtlas")
            .field("gpu_atlas_height", &self.gpu_atlas_height)
            .field("max_seen_row", &self.max_seen_row)
            .field("backing_bytes", &self.atlas.data.len())
            .field("dirty", &self.atlas.dirty)
            .field("force_full_upload", &self.force_full_upload)
            .finish()
    }
}

impl Default for MirrorAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl MirrorAtlas {
    /// Creates an empty [`MirrorAtlas`] synchronized to Rune's initial GPU atlas height
    /// ([`ATLAS_START_ROWS`]).
    #[must_use]
    pub fn new() -> Self {
        Self {
            atlas: Atlas::new(),
            gpu_atlas_height: ATLAS_START_ROWS,
            max_seen_row: 0,
            force_full_upload: false,
            row_scratch: Vec::new(),
        }
    }

    /// Returns the currently tracked GPU texture height for page 0 in rows.
    #[must_use]
    pub const fn gpu_atlas_height(&self) -> u32 {
        self.gpu_atlas_height
    }

    /// Returns the exclusive maximum row index written to this mirror atlas so far.
    #[must_use]
    pub const fn max_seen_row(&self) -> u32 {
        self.max_seen_row
    }

    /// Returns an immutable reference to the underlying [`rune::text::Atlas`].
    #[must_use]
    pub const fn atlas(&self) -> &Atlas {
        &self.atlas
    }

    /// Returns a mutable reference to the underlying [`rune::text::Atlas`] for passing to
    /// `rune::render::Renderer::prepare` / `prepare_lists`.
    pub const fn atlas_mut(&mut self) -> &mut Atlas {
        &mut self.atlas
    }

    /// Marks the entire populated atlas (`0..max_seen_row`) for full re-upload on the next render
    /// pass (for example after a `GPU_LOST` / `gpu_reset` device recreation).
    pub fn invalidate(&mut self) {
        self.atlas.invalidate();
        self.gpu_atlas_height = ATLAS_START_ROWS;
        self.force_full_upload = true;
        self.atlas.dirty = (self.max_seen_row > 0).then_some((0, self.max_seen_row));
    }

    /// Resets the mirror atlas completely, discarding all cached glyph rows (for example when a
    /// panel's `memfd` ring is replaced after a shell client restart).
    pub fn reset(&mut self) {
        self.atlas = Atlas::new();
        self.gpu_atlas_height = ATLAS_START_ROWS;
        self.max_seen_row = 0;
        self.force_full_upload = false;
        self.row_scratch.clear();
    }

    /// Synchronizes dirty `R8` rows (`commit.atlas_dirty_y_start..commit.atlas_dirty_y_end`) from
    /// `reader` into page 0 of the mirror [`Atlas`].
    ///
    /// Automatically grows the CPU backing buffer and widens `atlas.dirty` to `0..upload_end`
    /// whenever `commit.atlas_height` or `max_seen_row` crosses `gpu_atlas_height` (or after
    /// [`Self::invalidate`]), ensuring Rune's `Renderer` repopulates the entire recreated GPU
    /// texture without corrupting previously cached glyphs.
    ///
    /// Returns `Ok(true)` if the mirror atlas now has dirty rows pending GPU upload.
    ///
    /// # Errors
    /// Returns [`GpuError::ShmRing`] if `commit` fails bounds validation or reading from `memfd`
    /// fails, or [`GpuError::AtlasWidthUnsupported`] / [`GpuError::AtlasHeightExceeded`] if the
    /// dimensions exceed Rune's `ATLAS_SIZE × ATLAS_SIZE` page limits.
    pub fn sync_from_ring(
        &mut self,
        reader: &ShmRingReader,
        commit: &FrameCommitMeta,
    ) -> Result<bool, GpuError> {
        reader.layout().validate_commit(commit)?;

        let ring_width = reader.layout().atlas_width();
        Self::validate_width(ring_width)?;
        Self::validate_width(commit.atlas_width)?;
        Self::validate_height(commit.atlas_height)?;
        Self::validate_height(commit.atlas_dirty_y_end)?;
        let y0 = commit.atlas_dirty_y_start;
        let y1 = commit.atlas_dirty_y_end;
        let declared_height = commit.atlas_height;

        let needed_rows = declared_height.max(y1).max(self.max_seen_row);
        self.ensure_backing_rows(needed_rows);

        if y0 < y1 {
            self.read_dirty_rows(reader, commit, ring_width)?;
            self.max_seen_row = self.max_seen_row.max(y1);
            self.atlas.dirty = Some(match self.atlas.dirty {
                Some((prev0, prev1)) => (prev0.min(y0), prev1.max(y1)),
                None => (y0, y1),
            });
        }

        self.schedule_upload(declared_height);
        Ok(self.atlas.dirty.is_some())
    }

    fn validate_width(width: u32) -> Result<(), GpuError> {
        if width > ATLAS_PAGE_WIDTH {
            return Err(GpuError::AtlasWidthUnsupported {
                width,
                max: ATLAS_PAGE_WIDTH,
            });
        }
        Ok(())
    }

    fn validate_height(rows: u32) -> Result<(), GpuError> {
        if rows > ATLAS_PAGE_MAX_HEIGHT {
            return Err(GpuError::AtlasHeightExceeded {
                rows,
                max: ATLAS_PAGE_MAX_HEIGHT,
            });
        }
        Ok(())
    }

    fn read_dirty_rows(
        &mut self,
        reader: &ShmRingReader,
        commit: &FrameCommitMeta,
        ring_width: u32,
    ) -> Result<(), GpuError> {
        let slot_idx = usize::try_from(commit.slot_idx).unwrap_or(0);
        let y0 = commit.atlas_dirty_y_start;
        let y1 = commit.atlas_dirty_y_end;
        let dst_stride = ATLAS_PAGE_WIDTH as usize;
        if ring_width == ATLAS_PAGE_WIDTH {
            let start_byte = (y0 as usize) * dst_stride;
            let end_byte = (y1 as usize) * dst_stride;
            reader.read_slot_atlas_rows_into(
                slot_idx,
                y0,
                y1,
                &mut self.atlas.data[start_byte..end_byte],
            )?;
        } else {
            reader.read_slot_atlas_rows(slot_idx, y0, y1, &mut self.row_scratch)?;
            let src_stride = ring_width as usize;
            for (row_idx, y) in (y0..y1).enumerate() {
                let src_start = row_idx * src_stride;
                let dst_start = (y as usize) * dst_stride;
                self.atlas.data[dst_start..dst_start + src_stride]
                    .copy_from_slice(&self.row_scratch[src_start..src_start + src_stride]);
            }
        }
        Ok(())
    }

    fn schedule_upload(&mut self, declared_height: u32) {
        let current_dirty_end = self.atlas.dirty.map_or(0, |(_, end)| end);
        let effective_rows = declared_height
            .max(self.max_seen_row)
            .max(current_dirty_end);

        if effective_rows > self.gpu_atlas_height {
            // Rune's `Renderer::prepare` will destroy and recreate the page-0 GPU texture at
            // `target_gpu_height`. Mark `0..upload_end` dirty so every previously uploaded row
            // lands in the new texture and `upload_end` triggers the exact same power-of-two step.
            let target_gpu_height = effective_rows
                .next_power_of_two()
                .clamp(ATLAS_START_ROWS, ATLAS_PAGE_MAX_HEIGHT);
            self.ensure_backing_rows(effective_rows);

            let max_seen_matches_step = self.max_seen_row > self.gpu_atlas_height
                && self
                    .max_seen_row
                    .next_power_of_two()
                    .clamp(ATLAS_START_ROWS, ATLAS_PAGE_MAX_HEIGHT)
                    == target_gpu_height;
            let upload_end = if max_seen_matches_step {
                self.max_seen_row
            } else {
                effective_rows
            };

            self.atlas.dirty = Some((0, upload_end));
            self.gpu_atlas_height = target_gpu_height;
            self.force_full_upload = false;
            return;
        }
        if !self.force_full_upload {
            return;
        }
        let end = self.max_seen_row.max(current_dirty_end);
        if end > 0 {
            self.atlas.dirty = Some((0, end));
        }
        self.force_full_upload = false;
    }

    fn ensure_backing_rows(&mut self, needed_rows: u32) {
        if needed_rows == 0 {
            return;
        }
        let rows = needed_rows
            .clamp(ATLAS_CPU_START_ROWS, ATLAS_PAGE_MAX_HEIGHT)
            .next_power_of_two()
            .min(ATLAS_PAGE_MAX_HEIGHT);
        let bytes = (rows as usize) * (ATLAS_PAGE_WIDTH as usize);
        if self.atlas.data.len() < bytes {
            self.atlas.data.resize(bytes, 0);
        }
    }
}
