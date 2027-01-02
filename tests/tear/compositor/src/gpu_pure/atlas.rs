// SPDX-License-Identifier: MIT

use super::GpuPureApp;
use kylver_gpu::{ATLAS_PAGE_MAX_HEIGHT, ATLAS_PAGE_WIDTH, ATLAS_START_ROWS};
use kylver_protocol::shm_ring::{FrameCommitMeta, PanelGlassSpec};
use std::ops::Range;

pub(super) struct Update {
    pub(super) rows: Range<u32>,
    pub(super) declared_height: u32,
    pub(super) tag: u8,
}

impl Update {
    fn valid(&self) -> bool {
        self.rows.start <= self.rows.end
            && self.rows.end <= self.declared_height
            && self.declared_height <= ATLAS_PAGE_MAX_HEIGHT
    }

    fn commit(&self, app: &mut GpuPureApp) -> Result<FrameCommitMeta, (String, String)> {
        let (y0, y1) = (self.rows.start, self.rows.end);
        let slot_idx = 0usize;
        if y0 < y1 && y1 <= ATLAS_PAGE_MAX_HEIGHT {
            let row_count = (y1 - y0) as usize;
            let bytes = vec![self.tag; row_count * (app.ring_width as usize)];
            if let Err(e) = app.writer.write_slot_atlas_rows(slot_idx, y0, y1, &bytes) {
                return Err(("write-atlas".to_owned(), format!("{e}")));
            }
        }
        let commit = FrameCommitMeta {
            slot_idx: slot_idx as u32,
            frame_seq: app.frame_seq,
            instance_count: 0,
            atlas_width: app.ring_width,
            atlas_height: self.declared_height,
            atlas_dirty_y_start: y0,
            atlas_dirty_y_end: y1,
            glass: PanelGlassSpec::default(),
            wants_next_frame: false,
        };
        app.frame_seq = app.frame_seq.wrapping_add(1).max(1);
        Ok(commit)
    }
}

impl GpuPureApp {
    pub(super) fn sync_atlas(&mut self, update: Update) -> Result<(), (String, String)> {
        let commit = update.commit(self)?;
        let prev_gpu_h = self.mirror.gpu_atlas_height();
        let res = self.mirror.sync_from_ring(&self.reader, &commit);
        let valid = update.valid();
        let (y0, y1) = (update.rows.start, update.rows.end);
        let declared_height = update.declared_height;
        match (res, valid) {
            (Ok(has_dirty), true) => {
                self.check_sync(update, has_dirty)?;
                self.check_mirror(prev_gpu_h)?;
            }
            (Err(_), false) => {}
            (Ok(_), false) => {
                return Err((
                    "reject-invalid-commit".to_owned(),
                    format!(
                        "accepted invalid commit y0={y0} y1={y1} declared_height={declared_height}"
                    ),
                ));
            }
            (Err(e), true) => {
                return Err((
                    "accept-valid-commit".to_owned(),
                    format!(
                        "rejected valid commit y0={y0} y1={y1} declared_height={declared_height}: {e}"
                    ),
                ));
            }
        }
        Ok(())
    }

    fn check_sync(&mut self, update: Update, has_dirty: bool) -> Result<(), (String, String)> {
        if update.rows.start < update.rows.end {
            for y in update.rows {
                self.row_tags[y as usize] = update.tag;
            }
        }
        if has_dirty != self.mirror.atlas().dirty.is_some() {
            return Err((
                "sync-return-matches-dirty".to_owned(),
                format!(
                    "sync_from_ring returned {has_dirty} but atlas.dirty={:?}",
                    self.mirror.atlas().dirty
                ),
            ));
        }
        Ok(())
    }

    fn check_mirror(&self, prev_gpu_h: u32) -> Result<(), (String, String)> {
        // Verify CPU mirror backing buffer matches ground-truth tags for every seen row.
        let max_seen = self.mirror.max_seen_row();
        let data = &self.mirror.atlas().data;
        for y in 0..max_seen {
            self.check_row(y, data)?;
        }
        // Verify dirty range fits within backing buffer and gpu_atlas_height.
        if let Some(dirty) = self.mirror.atlas().dirty {
            self.check_dirty(dirty, data)?;
        }
        // If gpu_atlas_height grew, dirty MUST start at 0 and cover at least 0..max_seen_row!
        if self.mirror.gpu_atlas_height() > prev_gpu_h {
            match self.mirror.atlas().dirty {
                Some((0, end)) if end >= max_seen && end > prev_gpu_h => {}
                other => {
                    return Err((
                        "growth-widens-dirty".to_owned(),
                        format!(
                            "gpu height grew {prev_gpu_h}->{} (max_seen={max_seen}) but dirty={other:?}",
                            self.mirror.gpu_atlas_height()
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn check_row(&self, y: u32, data: &[u8]) -> Result<(), (String, String)> {
        let row_start = (y as usize) * (ATLAS_PAGE_WIDTH as usize);
        if row_start + (self.ring_width as usize) > data.len() {
            return Err((
                "backing-buffer-large-enough".to_owned(),
                format!("row {y} exceeds atlas.data.len()={}", data.len()),
            ));
        }
        let expected_tag = self.row_tags[y as usize];
        if data[row_start] != expected_tag
            || data[row_start + (self.ring_width as usize) - 1] != expected_tag
        {
            return Err((
                "cpu-mirror-data-matches".to_owned(),
                format!(
                    "row {y}: expected tag {expected_tag}, got first={} last={}",
                    data[row_start],
                    data[row_start + (self.ring_width as usize) - 1]
                ),
            ));
        }
        Ok(())
    }

    fn check_dirty(&self, (d0, d1): (u32, u32), data: &[u8]) -> Result<(), (String, String)> {
        if d0 >= d1 || d1 > self.mirror.gpu_atlas_height() {
            return Err((
                "dirty-range-valid".to_owned(),
                format!(
                    "invalid dirty=({d0},{d1}) with gpu_atlas_height={}",
                    self.mirror.gpu_atlas_height()
                ),
            ));
        }
        let needed_bytes = (d1 as usize) * (ATLAS_PAGE_WIDTH as usize);
        if needed_bytes > data.len() {
            return Err((
                "dirty-fits-backing".to_owned(),
                format!(
                    "dirty end {d1} needs {needed_bytes} bytes, backing has {}",
                    data.len()
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn consume_dirty(&mut self) -> Result<(), (String, String)> {
        // Simulate Rune's Renderer::prepare uploading dirty rows to GPU texture!
        let Some((d0, d1)) = self.mirror.atlas_mut().dirty.take() else {
            return Ok(());
        };
        if d1 > self.gpu_tex_height {
            let new_h = d1
                .next_power_of_two()
                .clamp(ATLAS_START_ROWS, ATLAS_PAGE_MAX_HEIGHT);
            self.gpu_tex_height = new_h;
            self.gpu_row_tags = vec![0u8; new_h as usize];
        }
        let data = &self.mirror.atlas().data;
        for y in d0..d1 {
            let row_start = (y as usize) * (ATLAS_PAGE_WIDTH as usize);
            self.gpu_row_tags[y as usize] = data[row_start];
        }
        self.check_texture(d0..d1)
    }

    fn check_texture(&self, rows: Range<u32>) -> Result<(), (String, String)> {
        let (d0, d1) = (rows.start, rows.end);
        // After consuming dirty, simulated GPU texture MUST match ground-truth for every row 0..max_seen_row!
        for y in 0..self.mirror.max_seen_row() {
            let expected = self.row_tags[y as usize];
            let actual = self.gpu_row_tags.get(y as usize).copied().unwrap_or(0);
            if actual != expected {
                return Err((
                    "gpu-texture-matches-truth".to_owned(),
                    format!(
                        "after ConsumeDirty(d0={d0},d1={d1}): GPU row {y} has tag {actual}, expected {expected} (gpu_tex_height={}, mirror_gpu_h={})",
                        self.gpu_tex_height,
                        self.mirror.gpu_atlas_height()
                    ),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn invalidate_atlas(&mut self) {
        self.mirror.invalidate();
        // GPU loss clears the texture but preserves the expected row tags.
        self.clear_texture();
    }

    pub(super) fn reset_atlas(&mut self) {
        self.mirror.reset();
        self.row_tags.fill(0);
        self.clear_texture();
    }

    fn clear_texture(&mut self) {
        self.gpu_tex_height = ATLAS_START_ROWS;
        self.gpu_row_tags = vec![0u8; ATLAS_START_ROWS as usize];
    }
}
