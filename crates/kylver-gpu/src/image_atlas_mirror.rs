//! Host-side mirror of a client panel's CPU-rasterized RGBA8 [`rune::image::pixels::ImageAtlas`].
//!
//! Receives per-slot [`ImageAtlasDelta`] records decoded from a v2 `memfd` [`ShmRingReader`],
//! maintains exact page-index and texel-coordinate parity with the client's `ImageAtlas` (since
//! Rune's `KIND_IMAGE` shader samples via integer `textureLoad(images, t, 0)`), and exposes a
//! host-side [`ImageAtlas`] ready for [`rune::render::Renderer::upload_images`].

use kylver_protocol::shm_ring::{FrameCommitMeta, ImageAtlasDelta, ShmRingError, ShmRingReader};
use rune::Pixels;
use rune::image::pixels::{IMAGE_ATLAS_SIZE, ImageAtlas};

use crate::error::GpuError;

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
    /// Returns [`GpuError::ShmRing`] if reading or validating the image delta fails.
    pub fn sync_from_ring(
        &mut self,
        reader: &ShmRingReader,
        commit: &FrameCommitMeta,
    ) -> Result<bool, GpuError> {
        let slot_idx = usize::try_from(commit.slot_idx).map_err(|_| ShmRingError::Overflow)?;
        let Some(delta) = reader.read_slot_image_delta(slot_idx)? else {
            return Ok(false);
        };
        Ok(self.apply_delta(delta))
    }

    /// Applies a decoded [`ImageAtlasDelta`] to the mirror's CPU shadow pages.
    pub fn apply_delta(&mut self, delta: ImageAtlasDelta) -> bool {
        let target_len = delta.page_count as usize;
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
            let Some(page) = self.pages.get_mut(rec.page_idx as usize) else {
                continue;
            };
            if !rec.active {
                if page.active {
                    *page = MirrorImagePage::inactive();
                    self.needs_rebuild = true;
                    changed = true;
                }
                continue;
            }

            let dims_changed = !page.active || page.width != rec.width || page.height != rec.height;
            if dims_changed {
                let total_bytes = (rec.width as usize)
                    .saturating_mul(rec.height as usize)
                    .saturating_mul(4);
                page.active = true;
                page.width = rec.width;
                page.height = rec.height;
                page.rgba.clear();
                page.rgba.resize(total_bytes, 0);
                page.dirty = Some((0, rec.height));
                self.needs_rebuild = true;
                changed = true;
            }

            if rec.dirty_y_end > rec.dirty_y_start {
                let row_bytes = (rec.width as usize).saturating_mul(4);
                let start = (rec.dirty_y_start as usize).saturating_mul(row_bytes);
                let end = (rec.dirty_y_end as usize).saturating_mul(row_bytes);
                if end <= page.rgba.len() && rec.rgba.len() == end - start {
                    page.rgba[start..end].copy_from_slice(&rec.rgba);
                    page.dirty = Some(match page.dirty {
                        Some((prev0, prev1)) => {
                            (prev0.min(rec.dirty_y_start), prev1.max(rec.dirty_y_end))
                        }
                        None => (rec.dirty_y_start, rec.dirty_y_end),
                    });
                    changed = true;
                }
            }
        }

        changed
    }

    /// Synchronizes all dirty or invalidated mirror pages into the underlying Rune [`ImageAtlas`]
    /// and returns a mutable reference ready for [`rune::render::Renderer::upload_images`].
    pub fn prepare_for_upload(&mut self) -> &mut ImageAtlas {
        if self.pages.is_empty() {
            if !self.atlas.pages.is_empty() || !self.placed_pixels.is_empty() {
                let _ = self.atlas.clear();
                self.placed_pixels.clear();
                self.placed_dims.clear();
            }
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
            if page.active
                && let Some((y0, y1)) = page.dirty.take()
                && y1 > y0
            {
                if pw == page.width && ph == page.height {
                    px.update_rects(pw, ph, &page.rgba, &[[0, y0, pw, y1 - y0]]);
                } else {
                    let padded = pad_page_rgba(&page.rgba, page.width, page.height, pw, ph);
                    px.update_rects(pw, ph, &padded, &[[0, y0, page.width, y1 - y0]]);
                }
            }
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

    fn rebuild_atlas(&mut self) {
        let _ = self.atlas.clear();
        self.placed_pixels.clear();
        self.placed_dims.clear();

        let total = self.pages.len();
        for (idx, page) in self.pages.iter_mut().enumerate() {
            let has_later_pages = idx + 1 < total;
            if !page.active || page.width == 0 || page.height == 0 {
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

            let (pw, ph) = if page.width <= IMAGE_ATLAS_SIZE
                && page.height <= IMAGE_ATLAS_SIZE
                && has_later_pages
            {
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
                pad_page_rgba(&page.rgba, page.width, page.height, pw, ph)
            };

            let px = Pixels::from_rgba(pw, ph, rgba);
            let _ = self.atlas.place(&px, [pw as f32, ph as f32]);
            self.placed_pixels.push(Some(px));
            self.placed_dims.push((pw, ph));
            page.dirty = None;
        }
        self.atlas.end_frame();
        self.needs_rebuild = false;
        self.needs_invalidate = false;
    }
}

fn pad_page_rgba(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    let mut out = vec![0_u8; (dst_w as usize) * (dst_h as usize) * 4];
    let src_stride = (src_w as usize) * 4;
    let dst_stride = (dst_w as usize) * 4;
    let copy_bytes = src_stride.min(dst_stride);
    let rows = (src_h as usize).min(dst_h as usize);
    for y in 0..rows {
        let s0 = y * src_stride;
        let d0 = y * dst_stride;
        if s0 + copy_bytes <= src.len() && d0 + copy_bytes <= out.len() {
            out[d0..d0 + copy_bytes].copy_from_slice(&src[s0..s0 + copy_bytes]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use kylver_protocol::shm_ring::{ImageAtlasDelta, OwnedImagePageUpdate};
    use rune::image::pixels::IMAGE_ATLAS_SIZE;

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

        assert!(mirror.apply_delta(delta));
        assert_eq!(mirror.page_count(), 3);
        assert_eq!(mirror.active_page_count(), 2);

        let atlas = mirror.prepare_for_upload();
        assert_eq!(atlas.pages.len(), 3);
        assert!(atlas.pages[0].is_active());
        assert_eq!(atlas.pages[0].width, IMAGE_ATLAS_SIZE);
        assert_eq!(atlas.pages[0].height, IMAGE_ATLAS_SIZE);
        assert!(atlas.pages[2].is_active());
        assert_eq!(atlas.pages[2].width, IMAGE_ATLAS_SIZE);
        assert_eq!(atlas.pages[2].height, 64);

        // Clearing all pages empties the atlas cleanly.
        assert!(mirror.apply_delta(ImageAtlasDelta {
            full_resync: false,
            page_count: 0,
            updates: Vec::new(),
        }));
        let empty = mirror.prepare_for_upload();
        assert!(empty.pages.is_empty());
        assert_eq!(mirror.cpu_bytes(), 0);
    }
}
