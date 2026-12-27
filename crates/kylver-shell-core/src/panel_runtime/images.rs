// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::{
    ImagePageUpdate, MAX_IMAGE_REGION_BYTES, RingLayout, encoded_image_delta_size,
};
use rune::image::pixels::ImagePage;

use super::{CpuPanelRuntime, PanelRuntimeError};

const INITIAL_IMAGE_REGION_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SentImagePageState {
    active: bool,
    width: u32,
    height: u32,
}

pub(super) struct ImageBytes {
    pub delta: usize,
    full: usize,
    pub has_updates: bool,
}

impl ImageBytes {
    pub(super) fn region_capacity(&self, cur: &RingLayout) -> Result<u32, PanelRuntimeError> {
        let required = self.full.max(self.delta);
        if required > MAX_IMAGE_REGION_BYTES as usize {
            return Err(PanelRuntimeError::CapacityOverflow {
                reason: "image atlas delta exceeded MAX_IMAGE_REGION_BYTES",
            });
        }
        if required == 0 && cur.image_region_bytes() == 0 {
            return Ok(0);
        }
        let grown = required
            .max(cur.image_region_bytes())
            .max(INITIAL_IMAGE_REGION_BYTES)
            .checked_next_power_of_two()
            .unwrap_or(MAX_IMAGE_REGION_BYTES as usize)
            .min(MAX_IMAGE_REGION_BYTES as usize);
        u32::try_from(grown).map_err(|_| PanelRuntimeError::CapacityOverflow {
            reason: "image region bytes overflowed u32",
        })
    }
}

impl<S: 'static> CpuPanelRuntime<S> {
    pub(super) fn image_bytes(&self) -> Result<ImageBytes, PanelRuntimeError> {
        let has_image_activity = !self.runtime.images.pages.is_empty()
            || !self.last_image_pages.is_empty()
            || self.ring.layout().image_region_bytes() > 0;
        if !has_image_activity {
            return Ok(ImageBytes {
                delta: 0,
                full: 0,
                has_updates: false,
            });
        }

        // A new ring must hold the full upload even if only a small delta triggered growth.
        let pages = &self.runtime.images.pages;
        let prev = &self.last_image_pages;
        let updates = collect_image_updates(pages, prev, self.force_full_image_resync)?;
        let has_updates =
            self.force_full_image_resync || !updates.is_empty() || pages.len() != prev.len();
        let delta = encoded_image_delta_size(&updates)?;
        let full = if self.force_full_image_resync {
            delta
        } else {
            let full_updates = collect_image_updates(pages, prev, true)?;
            encoded_image_delta_size(&full_updates)?
        };
        Ok(ImageBytes {
            delta,
            full,
            has_updates,
        })
    }

    pub(super) fn write_image_delta(&mut self, slot: usize) -> Result<(), PanelRuntimeError> {
        if self.ring.layout().image_region_bytes() == 0 {
            self.force_full_image_resync = false;
            return Ok(());
        }
        let full_resync = self.force_full_image_resync;
        let pages = &mut self.runtime.images.pages;
        let page_count =
            u32::try_from(pages.len()).map_err(|_| PanelRuntimeError::CapacityOverflow {
                reason: "image atlas page count overflowed u32",
            })?;
        let updates = collect_image_updates(pages, &self.last_image_pages, full_resync)?;
        self.ring
            .write_slot_image_delta(slot, full_resync, page_count, &updates)?;
        for page in pages.iter_mut() {
            page.dirty = None;
        }
        self.last_image_pages = pages
            .iter()
            .map(|p| SentImagePageState {
                active: p.is_active(),
                width: if p.is_active() { p.width } else { 0 },
                height: if p.is_active() { p.height } else { 0 },
            })
            .collect();
        self.force_full_image_resync = false;
        Ok(())
    }
}

fn collect_image_updates<'a>(
    pages: &'a [ImagePage],
    prev: &[SentImagePageState],
    full_resync: bool,
) -> Result<Vec<ImagePageUpdate<'a>>, PanelRuntimeError> {
    let mut updates = Vec::new();
    for (idx, page) in pages.iter().enumerate() {
        let page_idx = u32::try_from(idx).map_err(|_| PanelRuntimeError::CapacityOverflow {
            reason: "image page index overflowed u32",
        })?;
        let prior = prev.get(idx).copied();
        if let Some(update) = page_update(page_idx, page, prior, full_resync)? {
            updates.push(update);
        }
    }
    Ok(updates)
}

fn page_layout(page: &ImagePage) -> Result<Option<(usize, u32)>, PanelRuntimeError> {
    if !page.is_active() {
        return Ok(None);
    }
    if page.width == 0 || page.height == 0 {
        return Ok(None);
    }
    let row_bytes =
        (page.width as usize)
            .checked_mul(4)
            .ok_or(PanelRuntimeError::CapacityOverflow {
                reason: "image page row stride overflowed usize",
            })?;
    let max_rows = u32::try_from(page.data().len() / row_bytes.max(1)).unwrap_or(0);
    let height = page.height.min(max_rows);
    Ok((height > 0).then_some((row_bytes, height)))
}

fn page_update(
    page_idx: u32,
    page: &ImagePage,
    prior: Option<SentImagePageState>,
    full_resync: bool,
) -> Result<Option<ImagePageUpdate<'_>>, PanelRuntimeError> {
    let Some((row_bytes, height)) = page_layout(page)? else {
        if !full_resync && !prior.is_some_and(|p| p.active) {
            return Ok(None);
        }
        return Ok(Some(ImagePageUpdate {
            page_idx,
            active: false,
            width: 0,
            height: 0,
            dirty_y_start: 0,
            dirty_y_end: 0,
            rgba: &[],
        }));
    };
    let width = page.width;
    let resized_or_new =
        full_resync || prior.is_none_or(|p| !p.active || p.width != width || p.height != height);
    let dirty_range = if resized_or_new {
        Some((0, height))
    } else {
        page.dirty.map(|(y0, y1)| (y0.min(height), y1.min(height)))
    };
    Ok(dirty_range.filter(|(y0, y1)| y1 > y0).map(|(y0, y1)| {
        let start = (y0 as usize) * row_bytes;
        let end = (y1 as usize) * row_bytes;
        ImagePageUpdate {
            page_idx,
            active: true,
            width,
            height,
            dirty_y_start: y0,
            dirty_y_end: y1,
            rgba: &page.data()[start..end],
        }
    }))
}
