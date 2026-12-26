// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::{FrameCommitMeta, ShmRingReader};
use rune::text::{ATLAS_SIZE, Atlas};

use crate::error::GpuError;

pub const ATLAS_START_ROWS: u32 = 256;

pub const ATLAS_PAGE_WIDTH: u32 = ATLAS_SIZE;

pub const ATLAS_PAGE_MAX_HEIGHT: u32 = ATLAS_SIZE;

const ATLAS_CPU_START_ROWS: u32 = 128;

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

    #[must_use]
    pub const fn gpu_atlas_height(&self) -> u32 {
        self.gpu_atlas_height
    }

    #[must_use]
    pub const fn max_seen_row(&self) -> u32 {
        self.max_seen_row
    }

    #[must_use]
    pub const fn atlas(&self) -> &Atlas {
        &self.atlas
    }

    pub const fn atlas_mut(&mut self) -> &mut Atlas {
        &mut self.atlas
    }

    pub fn invalidate(&mut self) {
        self.atlas.invalidate();
        self.gpu_atlas_height = ATLAS_START_ROWS;
        self.force_full_upload = true;
        self.atlas.dirty = (self.max_seen_row > 0).then_some((0, self.max_seen_row));
    }

    pub fn reset(&mut self) {
        self.atlas = Atlas::new();
        self.gpu_atlas_height = ATLAS_START_ROWS;
        self.max_seen_row = 0;
        self.force_full_upload = false;
        self.row_scratch.clear();
    }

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
