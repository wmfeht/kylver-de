// SPDX-License-Identifier: MIT

//! Host-side mirror of a client panel's CPU-rasterized RGBA8 [`rune::image::pixels::ImageAtlas`].
//!
//! Receives per-slot [`ImageAtlasDelta`] records decoded from a v2 `memfd` [`ShmRingReader`],
//! maintains exact page-index and texel-coordinate parity with the client's `ImageAtlas` (since
//! Rune's `KIND_IMAGE` shader samples via integer `textureLoad(images, t, 0)`), and exposes a
//! host-side [`ImageAtlas`] ready for [`rune::render::Renderer::upload_images`].

use kylver_protocol::shm_ring::{
    FrameCommitMeta, ImageAtlasDelta, OwnedImagePageUpdate, ShmRingError, ShmRingReader,
};
use rune::Pixels;
use rune::image::pixels::{IMAGE_ATLAS_SIZE, ImageAtlas};

use crate::error::GpuError;

mod validation;
#[derive(Debug, Default)]
struct MirrorImagePage {
    active: bool,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    dirty: Option<(u32, u32)>,
}

impl MirrorImagePage {
    fn inactive() -> Self {
        Self::default()
    }

    fn copy_dirty_rows(&mut self, rec: &OwnedImagePageUpdate) -> Result<bool, GpuError> {
        if rec.dirty_y_end <= rec.dirty_y_start {
            return Ok(false);
        }
        let row_bytes = checked_rgba_bytes(rec.width, 1)?;
        let start = (rec.dirty_y_start as usize)
            .checked_mul(row_bytes)
            .ok_or(GpuError::ShmRing(ShmRingError::Overflow))?;
        let end = (rec.dirty_y_end as usize)
            .checked_mul(row_bytes)
            .ok_or(GpuError::ShmRing(ShmRingError::Overflow))?;
        if end <= self.rgba.len() && rec.rgba.len() == end - start {
            self.rgba[start..end].copy_from_slice(&rec.rgba);
            self.dirty = Some(match self.dirty {
                Some((prev0, prev1)) => (prev0.min(rec.dirty_y_start), prev1.max(rec.dirty_y_end)),
                None => (rec.dirty_y_start, rec.dirty_y_end),
            });
            return Ok(true);
        }
        Ok(false)
    }

    fn update_pixels(&mut self, px: &Pixels, (pw, ph): (u32, u32)) {
        if !self.active {
            return;
        }
        let Some((y0, y1)) = self.dirty.take() else {
            return;
        };
        if y1 <= y0 {
            return;
        }
        if pw == self.width && ph == self.height {
            px.update_rects(pw, ph, &self.rgba, &[[0, y0, pw, y1 - y0]]);
        } else {
            let padded = self.padded_rgba(pw, ph);
            px.update_rects(pw, ph, &padded, &[[0, y0, self.width, y1 - y0]]);
        }
    }

    fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    fn fits_shelf(&self) -> bool {
        self.width <= IMAGE_ATLAS_SIZE && self.height <= IMAGE_ATLAS_SIZE
    }

    fn padded_rgba(&self, dst_w: u32, dst_h: u32) -> Vec<u8> {
        let Some(total_bytes) = (dst_w as usize)
            .checked_mul(dst_h as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return Vec::new();
        };
        let Some(src_stride) = (self.width as usize).checked_mul(4) else {
            return vec![0_u8; total_bytes];
        };
        let Some(dst_stride) = (dst_w as usize).checked_mul(4) else {
            return vec![0_u8; total_bytes];
        };
        let mut out = vec![0_u8; total_bytes];
        let copy_bytes = src_stride.min(dst_stride);
        let rows = (self.height as usize).min(dst_h as usize);
        for y in 0..rows {
            let (Some(s0), Some(d0)) = (y.checked_mul(src_stride), y.checked_mul(dst_stride))
            else {
                break;
            };
            if s0.saturating_add(copy_bytes) <= self.rgba.len()
                && d0.saturating_add(copy_bytes) <= out.len()
            {
                out[d0..d0 + copy_bytes].copy_from_slice(&self.rgba[s0..s0 + copy_bytes]);
            }
        }
        out
    }
}

/// Host-side mirror of an out-of-process panel's RGBA8 [`ImageAtlas`].
pub struct MirrorImageAtlas {
    pages: Vec<MirrorImagePage>,
    placed_pixels: Vec<Option<Pixels>>,
    placed_dims: Vec<(u32, u32)>,
    atlas: ImageAtlas,
    needs_rebuild: bool,
    needs_invalidate: bool,
}

impl std::fmt::Debug for MirrorImageAtlas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MirrorImageAtlas")
            .field("page_count", &self.pages.len())
            .field("active_pages", &self.active_page_count())
            .field("cpu_bytes", &self.cpu_bytes())
            .field("needs_rebuild", &self.needs_rebuild)
            .field("needs_invalidate", &self.needs_invalidate)
            .finish_non_exhaustive()
    }
}

impl Default for MirrorImageAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl MirrorImageAtlas {
    /// Creates an empty [`MirrorImageAtlas`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            pages: Vec::new(),
            placed_pixels: Vec::new(),
            placed_dims: Vec::new(),
            atlas: ImageAtlas::default(),
            needs_rebuild: false,
            needs_invalidate: false,
        }
    }

    /// Returns the number of tracked image atlas pages (including any inactive holes).
    #[must_use]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Returns the number of currently active image atlas pages.
    #[must_use]
    pub fn active_page_count(&self) -> usize {
        self.pages.iter().filter(|p| p.active).count()
    }

    /// Returns the total CPU byte footprint of retained page RGBA8 buffers.
    #[must_use]
    pub fn cpu_bytes(&self) -> usize {
        self.pages.iter().map(|p| p.rgba.len()).sum()
    }

    /// Marks every live page for full re-upload on the next [`Self::prepare_for_upload`] (for
    /// example after `GPU_LOST` / `gpu_reset` or when checking out a recycled [`rune::render::Renderer`]).
    pub fn invalidate(&mut self) {
        self.needs_rebuild = true;
        self.needs_invalidate = true;
    }

    /// Resets the mirror completely, discarding all cached RGBA8 page buffers (for example when a
    /// panel's `memfd` ring is replaced).
    pub fn reset(&mut self) {
        self.pages.clear();
        self.placed_pixels.clear();
        self.placed_dims.clear();
        let _ = self.atlas.clear();
        self.needs_rebuild = false;
        self.needs_invalidate = false;
    }

    /// Reads and applies any RGBA8 image atlas delta stored in `commit.slot_idx` of `reader`.
    ///
    /// Returns `Ok(true)` if the mirror's image state changed and requires GPU upload.
    ///
    /// # Errors
    /// Returns [`GpuError::ShmRing`] if reading or validating the image delta fails or if the
    /// resulting pages would exceed [`kylver_protocol::shm_ring::MAX_IMAGE_MIRROR_CPU_BYTES`].
    pub fn sync_from_ring(
        &mut self,
        reader: &ShmRingReader,
        commit: &FrameCommitMeta,
    ) -> Result<bool, GpuError> {
        let slot_idx = usize::try_from(commit.slot_idx).map_err(|_| ShmRingError::Overflow)?;
        let Some(delta) = reader.read_slot_image_delta(slot_idx)? else {
            return Ok(false);
        };
        self.apply_delta(delta)
    }

    /// Validates and applies a decoded [`ImageAtlasDelta`] to the mirror's CPU shadow pages.
    ///
    /// Validates all page bounds and the projected cumulative CPU byte footprint before mutating
    /// or allocating so malformed or oversized deltas leave existing state intact.
    ///
    /// # Errors
    /// Returns [`GpuError::ShmRing`] if `page_count`, `updates.len()`, any page dimension, dirty
    /// row range, or the cumulative CPU byte budget exceeds protocol bounds.
    pub fn apply_delta(&mut self, delta: ImageAtlasDelta) -> Result<bool, GpuError> {
        let target_len = self.validate_delta(&delta)?;
        let mut changed = false;
        if delta.full_resync {
            self.pages.clear();
            self.pages
                .resize_with(target_len, MirrorImagePage::inactive);
            self.needs_rebuild = true;
            changed = true;
        } else if self.pages.len() != target_len {
            self.pages
                .resize_with(target_len, MirrorImagePage::inactive);
            self.needs_rebuild = true;
            changed = true;
        }

        for rec in delta.updates {
            if self.apply_update(&rec)? {
                changed = true;
            }
        }
        Ok(changed)
    }

    fn apply_update(&mut self, rec: &OwnedImagePageUpdate) -> Result<bool, GpuError> {
        let Some(page) = self.pages.get_mut(rec.page_idx as usize) else {
            return Ok(false);
        };
        if !rec.active {
            if page.active {
                *page = MirrorImagePage::inactive();
                self.needs_rebuild = true;
                return Ok(true);
            }
            return Ok(false);
        }
        let dims_changed = !page.active || page.width != rec.width || page.height != rec.height;
        if dims_changed {
            let total_bytes = checked_rgba_bytes(rec.width, rec.height)?;
            page.active = true;
            page.width = rec.width;
            page.height = rec.height;
            page.rgba.clear();
            page.rgba.resize(total_bytes, 0);
            page.dirty = Some((0, rec.height));
            self.needs_rebuild = true;
        }
        let copied = page.copy_dirty_rows(rec)?;
        Ok(dims_changed || copied)
    }

    /// Synchronizes all dirty or invalidated mirror pages into the underlying Rune [`ImageAtlas`]
    /// and returns a mutable reference ready for [`rune::render::Renderer::upload_images`].
    pub fn prepare_for_upload(&mut self) -> &mut ImageAtlas {
        if self.pages.is_empty() {
            self.clear_placements();
            self.needs_rebuild = false;
            self.needs_invalidate = false;
            return &mut self.atlas;
        }

        if self.needs_rebuild {
            self.rebuild_atlas();
            return &mut self.atlas;
        }

        for (idx, page) in self.pages.iter_mut().enumerate() {
            let Some(Some(px)) = self.placed_pixels.get(idx) else {
                continue;
            };
            let (pw, ph) = self.placed_dims[idx];
            page.update_pixels(px, (pw, ph));
            // Touch every placed page so `end_frame` retains exact page-index parity.
            let _ = self.atlas.place(px, [pw as f32, ph as f32]);
        }
        self.atlas.end_frame();

        if self.needs_invalidate {
            self.atlas.invalidate();
            self.needs_invalidate = false;
        }

        &mut self.atlas
    }

    fn clear_placements(&mut self) {
        if !self.atlas.pages.is_empty() || !self.placed_pixels.is_empty() {
            let _ = self.atlas.clear();
            self.placed_pixels.clear();
            self.placed_dims.clear();
        }
    }

    fn rebuild_atlas(&mut self) {
        self.atlas = ImageAtlas::default();
        self.placed_pixels.clear();
        self.placed_dims.clear();

        let total = self.pages.len();
        for (idx, page) in self.pages.iter_mut().enumerate() {
            let has_later_pages = idx + 1 < total;
            if !page.active || page.is_empty() {
                // Occupy page slot `idx` with a minimal standalone page (`IMAGE_ATLAS_SIZE + 1 x 1`)
                // so subsequent active pages retain exact 1:1 page indices.
                let dummy_w = IMAGE_ATLAS_SIZE + 1;
                let dummy = Pixels::from_rgba(dummy_w, 1, vec![0_u8; (dummy_w as usize) * 4]);
                let _ = self.atlas.place(&dummy, [dummy_w as f32, 1.0]);
                self.placed_pixels.push(Some(dummy));
                self.placed_dims.push((dummy_w, 1));
                page.dirty = None;
                continue;
            }

            let (pw, ph) = if page.fits_shelf() && has_later_pages {
                // Pad intermediate shelf pages to full height so `ImageAtlas::allocate` is
                // guaranteed to open a fresh page at index `idx + 1` while preserving exact
                // integer texel coordinates `(0..page.width, 0..page.height)`.
                (IMAGE_ATLAS_SIZE, IMAGE_ATLAS_SIZE)
            } else {
                (page.width, page.height)
            };

            let rgba = if pw == page.width && ph == page.height {
                page.rgba.clone()
            } else {
                page.padded_rgba(pw, ph)
            };

            let px = Pixels::from_rgba(pw, ph, rgba);
            let _ = self.atlas.place(&px, [pw as f32, ph as f32]);
            self.placed_pixels.push(Some(px));
            self.placed_dims.push((pw, ph));
            page.dirty = None;
        }
        self.atlas.end_frame();
        if self.needs_invalidate {
            self.atlas.invalidate();
            self.needs_invalidate = false;
        }
        self.needs_rebuild = false;
    }
}

fn checked_rgba_bytes(width: u32, height: u32) -> Result<usize, GpuError> {
    let w = usize::try_from(width).map_err(|_| GpuError::ShmRing(ShmRingError::Overflow))?;
    let h = usize::try_from(height).map_err(|_| GpuError::ShmRing(ShmRingError::Overflow))?;
    w.checked_mul(h)
        .and_then(|px| px.checked_mul(4))
        .ok_or(GpuError::ShmRing(ShmRingError::Overflow))
}

#[cfg(test)]
mod tests {
    use kylver_protocol::shm_ring::{
        ImageAtlasDelta, MAX_IMAGE_PAGE_DIMENSION, OwnedImagePageUpdate, ShmRingError,
    };
    use rune::image::pixels::IMAGE_ATLAS_SIZE;

    use crate::error::GpuError;

    use super::MirrorImageAtlas;

    #[test]
    fn mirror_preserves_multi_page_indices_and_inactive_holes() {
        let mut mirror = MirrorImageAtlas::new();
        let page0 = vec![0xAA_u8; (IMAGE_ATLAS_SIZE as usize) * 128 * 4];
        let page2 = vec![0x55_u8; (IMAGE_ATLAS_SIZE as usize) * 64 * 4];

        let delta = ImageAtlasDelta {
            full_resync: true,
            page_count: 3,
            updates: vec![
                OwnedImagePageUpdate {
                    page_idx: 0,
                    active: true,
                    width: IMAGE_ATLAS_SIZE,
                    height: 128,
                    dirty_y_start: 0,
                    dirty_y_end: 128,
                    rgba: page0,
                },
                OwnedImagePageUpdate {
                    page_idx: 1,
                    active: false,
                    width: 0,
                    height: 0,
                    dirty_y_start: 0,
                    dirty_y_end: 0,
                    rgba: Vec::new(),
                },
                OwnedImagePageUpdate {
                    page_idx: 2,
                    active: true,
                    width: IMAGE_ATLAS_SIZE,
                    height: 64,
                    dirty_y_start: 0,
                    dirty_y_end: 64,
                    rgba: page2,
                },
            ],
        };

        assert!(mirror.apply_delta(delta).expect("valid multi-page delta"));
        assert_eq!(mirror.page_count(), 3);
        assert_eq!(mirror.active_page_count(), 2);

        let atlas = mirror.prepare_for_upload();
        assert_eq!(atlas.pages.len(), 3);
        assert!(atlas.pages[0].is_active());
        assert_eq!(atlas.pages[0].width, IMAGE_ATLAS_SIZE);
        assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
        assert!(atlas.pages[2].is_active());
        assert_eq!(atlas.pages[2].width, IMAGE_ATLAS_SIZE);
        // Rune reserves a full shelf after the first page fills. Check the
        // mirrored rows independently of that allocation policy.
        let rows = IMAGE_ATLAS_SIZE as usize * 64 * 4;
        assert!(atlas.pages[2].height >= 64);
        assert!(atlas.pages[2].data()[..rows].iter().all(|&b| b == 0x55));

        // Clearing all pages empties the atlas cleanly.
        assert!(
            mirror
                .apply_delta(ImageAtlasDelta {
                    full_resync: false,
                    page_count: 0,
                    updates: Vec::new(),
                })
                .expect("clear pages")
        );
        let empty = mirror.prepare_for_upload();
        assert!(empty.pages.is_empty());
        assert_eq!(mirror.cpu_bytes(), 0);
    }

    fn empty_update(page_idx: u32, width: u32, height: u32) -> OwnedImagePageUpdate {
        OwnedImagePageUpdate {
            page_idx,
            active: true,
            width,
            height,
            dirty_y_start: 0,
            dirty_y_end: 0,
            rgba: Vec::new(),
        }
    }

    #[test]
    fn mirror_rejects_oversized_dimensions_and_cumulative_cpu_byte_bombs_without_mutating() {
        let mut mirror = MirrorImageAtlas::new();
        let seed_rgba = vec![0x42_u8; 64 * 64 * 4];
        assert!(
            mirror
                .apply_delta(ImageAtlasDelta {
                    full_resync: true,
                    page_count: 1,
                    updates: vec![OwnedImagePageUpdate {
                        page_idx: 0,
                        active: true,
                        width: 64,
                        height: 64,
                        dirty_y_start: 0,
                        dirty_y_end: 64,
                        rgba: seed_rgba,
                    }],
                })
                .expect("seed valid page")
        );
        let seed_bytes = mirror.cpu_bytes();

        // Crafted empty-dirty-range dimension bomb (65536x65536, dirty 0..0, rgba=[]).
        let dim_bomb = ImageAtlasDelta {
            full_resync: true,
            page_count: 1,
            updates: vec![empty_update(0, 65_536, 65_536)],
        };
        assert!(matches!(
            mirror.apply_delta(dim_bomb),
            Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload { .. }))
        ));
        assert_eq!(mirror.page_count(), 1);
        assert_eq!(mirror.cpu_bytes(), seed_bytes);

        // Cumulative CPU budget bomb: 17 pages of 1024x1024 (68 MiB > 64 MiB cap) with empty dirty
        // ranges must fail without allocating or mutating existing pages.
        let cumulative_bomb = ImageAtlasDelta {
            full_resync: true,
            page_count: 17,
            updates: (0..17_u32)
                .map(|page_idx| empty_update(page_idx, IMAGE_ATLAS_SIZE, IMAGE_ATLAS_SIZE))
                .collect(),
        };
        assert!(matches!(
            mirror.apply_delta(cumulative_bomb),
            Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload { .. }))
        ));
        assert_eq!(mirror.page_count(), 1);
        assert_eq!(mirror.cpu_bytes(), seed_bytes);

        // Single page exceeding MAX_IMAGE_PAGE_DIMENSION (8193x1) must be rejected.
        let wide_bomb = ImageAtlasDelta {
            full_resync: false,
            page_count: 1,
            updates: vec![empty_update(0, MAX_IMAGE_PAGE_DIMENSION + 1, 1)],
        };
        assert!(matches!(
            mirror.apply_delta(wide_bomb),
            Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload { .. }))
        ));
        assert_eq!(mirror.cpu_bytes(), seed_bytes);
    }

    #[test]
    fn mirror_invalidate_rebuilds_full_cpu_pages_after_gpu_release() {
        let mut mirror = MirrorImageAtlas::new();
        let expected_rgba: Vec<u8> = (0..(64 * 64 * 4))
            .map(|i| match i % 4 {
                0 => 0xE6,
                1 => 0x23,
                2 => 0xC3,
                _ => 0xFF,
            })
            .collect();
        assert!(
            mirror
                .apply_delta(ImageAtlasDelta {
                    full_resync: true,
                    page_count: 1,
                    updates: vec![OwnedImagePageUpdate {
                        page_idx: 0,
                        active: true,
                        width: 64,
                        height: 64,
                        dirty_y_start: 0,
                        dirty_y_end: 64,
                        rgba: expected_rgba.clone(),
                    }],
                })
                .expect("seed page")
        );

        let old_atlas_id = {
            let atlas = mirror.prepare_for_upload();
            assert_eq!(atlas.pages.len(), 1);
            let id = atlas.atlas_id();
            atlas.release_cpu_pages();
            assert!(
                atlas.pages[0].data().is_empty(),
                "Rune upload_images releases flat CPU page data"
            );
            id
        };

        mirror.invalidate();
        let rebuilt = mirror.prepare_for_upload();
        assert_eq!(rebuilt.pages.len(), 1);
        assert_ne!(rebuilt.atlas_id(), old_atlas_id);
        let bytes = rebuilt.pages[0].data();
        assert!(
            !bytes.is_empty(),
            "invalidate must rebuild full CPU page data from MirrorImagePage::rgba"
        );
        let page_stride = rebuilt.pages[0].width as usize * 4;
        for y in 0..64_usize {
            let src = &expected_rgba[y * 64 * 4..(y + 1) * 64 * 4];
            let dst = &bytes[y * page_stride..y * page_stride + 64 * 4];
            assert_eq!(dst, src, "row {y} mismatch after invalidate rebuild");
        }
    }
}
