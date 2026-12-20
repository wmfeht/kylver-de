// SPDX-License-Identifier: MIT

use rune::text::{ATLAS_SIZE, Atlas};

use crate::atlas_mirror::ATLAS_START_ROWS;

/// Minimum CPU row allocation step matching Rune's `ATLAS_CPU_START_ROWS`.
const ATLAS_CPU_START_ROWS: u32 = 128;

#[derive(Default, PartialEq)]
struct AtlasRevision {
    source: usize,
    rasterized: u64,
    resets: u64,
    page_rows: u32,
    dirty: Option<(u32, u32)>,
}

/// Host-side incremental mirror of an immutable [`rune::text::Atlas`] owned by `kylver-ssd`.
///
/// Tracks `rasterized()` and `resets()` counters plus GPU page-0 texture height so steady-state
/// draws perform zero byte copies and zero GPU uploads while surviving `256 -> 512 -> 1024 -> 2048`
/// texture growth and `GPU_LOST` resets cleanly.
pub(super) struct LocalAtlasSync {
    pub(super) atlas: Atlas,
    pub(super) gpu_atlas_height: u32,
    pub(super) max_seen_row: u32,
    revision: AtlasRevision,
    force_full_upload: bool,
}

impl LocalAtlasSync {
    pub(super) fn new() -> Self {
        Self {
            atlas: Atlas::new(),
            gpu_atlas_height: ATLAS_START_ROWS,
            max_seen_row: 0,
            revision: AtlasRevision::default(),
            force_full_upload: false,
        }
    }

    pub(super) const fn atlas_mut(&mut self) -> &mut Atlas {
        &mut self.atlas
    }

    pub(super) fn invalidate(&mut self) {
        self.atlas.invalidate();
        self.gpu_atlas_height = ATLAS_START_ROWS;
        self.force_full_upload = true;
        self.atlas.dirty = (self.max_seen_row > 0).then_some((0, self.max_seen_row));
    }

    pub(super) fn sync_from(&mut self, src: &Atlas) {
        let revision = AtlasRevision {
            source: std::ptr::from_ref(src) as usize,
            rasterized: src.rasterized(),
            resets: src.resets(),
            page_rows: src.page_rows(0),
            dirty: src.dirty,
        };
        let src_changed = self.revision.source != 0 && self.revision.source != revision.source;
        if !self.force_full_upload && self.revision == revision {
            return;
        }
        let reset_changed = src_changed || self.revision.resets != revision.resets;
        self.revision = revision;
        let available_rows = u32::try_from(src.data.len() / ATLAS_SIZE as usize).unwrap_or(0);
        let used_rows = self.revision.page_rows.min(available_rows).min(ATLAS_SIZE);

        if used_rows == 0 {
            self.sync_empty(reset_changed);
            return;
        }
        self.sync_rows(src, used_rows, reset_changed);
    }

    fn sync_empty(&mut self, reset_changed: bool) {
        if reset_changed {
            if self.max_seen_row > 0 {
                let old_end = ((self.max_seen_row as usize) * (ATLAS_SIZE as usize))
                    .min(self.atlas.data.len());
                self.atlas.data[..old_end].fill(0);
            }
            self.max_seen_row = 0;
            self.atlas.dirty = None;
        }
        self.force_full_upload = false;
    }

    fn sync_rows(&mut self, src: &Atlas, used_rows: u32, reset_changed: bool) {
        let next_max_seen = if reset_changed {
            used_rows
        } else {
            self.max_seen_row.max(used_rows)
        };
        self.ensure_backing_rows(next_max_seen);

        let grows_gpu_texture = next_max_seen > self.gpu_atlas_height;
        let full_upload = reset_changed || self.force_full_upload || grows_gpu_texture;

        if full_upload {
            self.copy_page(src, used_rows, reset_changed);
            self.max_seen_row = next_max_seen;
            if grows_gpu_texture {
                self.gpu_atlas_height = self
                    .max_seen_row
                    .next_power_of_two()
                    .clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            }
            let upload_end = self.max_seen_row.max(used_rows);
            self.atlas.dirty = Some((0, upload_end));
            self.force_full_upload = false;
            return;
        }

        self.copy_changed_rows(src, used_rows, next_max_seen);
    }

    fn copy_page(&mut self, src: &Atlas, used_rows: u32, reset_changed: bool) {
        let copy_bytes = (used_rows as usize) * (ATLAS_SIZE as usize);
        self.atlas.data[..copy_bytes].copy_from_slice(&src.data[..copy_bytes]);

        if reset_changed && used_rows < self.max_seen_row {
            let old_end =
                ((self.max_seen_row as usize) * (ATLAS_SIZE as usize)).min(self.atlas.data.len());
            self.atlas.data[copy_bytes..old_end].fill(0);
        }
    }

    fn copy_changed_rows(&mut self, src: &Atlas, used_rows: u32, next_max_seen: u32) {
        // Incremental steady-state update: diff rows `0..used_rows` and only copy/mark the minimal
        // changed row span dirty.
        let stride = ATLAS_SIZE as usize;
        let mut first_changed: Option<u32> = None;
        let mut last_changed: u32 = 0;
        for row in 0..used_rows {
            let start = (row as usize) * stride;
            let end = start + stride;
            let src_row = &src.data[start..end];
            let dst_row = &mut self.atlas.data[start..end];
            if dst_row != src_row {
                dst_row.copy_from_slice(src_row);
                first_changed.get_or_insert(row);
                last_changed = row + 1;
            }
        }
        self.max_seen_row = next_max_seen;
        self.merge_dirty_rows(first_changed, last_changed);
    }

    fn merge_dirty_rows(&mut self, first_changed: Option<u32>, last_changed: u32) {
        if let Some(y0) = first_changed {
            self.atlas.dirty = Some(match self.atlas.dirty {
                Some((prev0, prev1)) => (prev0.min(y0), prev1.max(last_changed)),
                None => (y0, last_changed),
            });
        }
    }

    fn ensure_backing_rows(&mut self, needed_rows: u32) {
        if needed_rows == 0 {
            return;
        }
        let rows = needed_rows
            .clamp(ATLAS_CPU_START_ROWS, ATLAS_SIZE)
            .next_power_of_two()
            .min(ATLAS_SIZE);
        let bytes = (rows as usize) * (ATLAS_SIZE as usize);
        if self.atlas.data.len() < bytes {
            self.atlas.data.resize(bytes, 0);
        }
    }
}
