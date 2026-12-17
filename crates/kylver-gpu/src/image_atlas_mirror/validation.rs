// SPDX-License-Identifier: MIT

//! Validate the entire projected page set before changing the mirror.
use super::{GpuError, MirrorImageAtlas, checked_rgba_bytes};
use kylver_protocol::shm_ring::{
    ImageAtlasDelta, MAX_IMAGE_ATLAS_PAGES, MAX_IMAGE_MIRROR_CPU_BYTES, MAX_IMAGE_PAGE_DIMENSION,
    OwnedImagePageUpdate, ShmRingError,
};

impl MirrorImageAtlas {
    pub(super) fn validate_delta(&self, delta: &ImageAtlasDelta) -> Result<usize, GpuError> {
        if delta.page_count > MAX_IMAGE_ATLAS_PAGES {
            return Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload {
                reason: format!(
                    "image page_count {} exceeds maximum {MAX_IMAGE_ATLAS_PAGES}",
                    delta.page_count
                ),
            }));
        }
        if delta.updates.len() > MAX_IMAGE_ATLAS_PAGES as usize {
            return Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload {
                reason: format!(
                    "image record_count {} exceeds maximum {MAX_IMAGE_ATLAS_PAGES}",
                    delta.updates.len()
                ),
            }));
        }

        let target_len = delta.page_count as usize;
        let mut projected_sizes = self.projected_sizes(target_len, delta.full_resync);
        for rec in &delta.updates {
            let idx = rec.page_idx as usize;
            if idx >= target_len {
                return Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload {
                    reason: format!(
                        "image page index {} out of bounds for page_count {}",
                        rec.page_idx, delta.page_count
                    ),
                }));
            }
            projected_sizes[idx] = validated_size(rec)?;
        }
        let projected_total = projected_sizes
            .iter()
            .try_fold(0_usize, |acc, &sz| acc.checked_add(sz))
            .ok_or(GpuError::ShmRing(ShmRingError::Overflow))?;
        if projected_total > MAX_IMAGE_MIRROR_CPU_BYTES {
            return Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload {
                reason: format!(
                    "cumulative image mirror CPU bytes {projected_total} exceeds maximum {MAX_IMAGE_MIRROR_CPU_BYTES}"
                ),
            }));
        }
        Ok(target_len)
    }

    fn projected_sizes(&self, target_len: usize, full_resync: bool) -> Vec<usize> {
        if full_resync {
            return vec![0; target_len];
        }
        let mut sizes: Vec<usize> = self
            .pages
            .iter()
            .take(target_len)
            .map(|p| if p.active { p.rgba.len() } else { 0 })
            .collect();
        sizes.resize(target_len, 0);
        sizes
    }
}

fn validated_size(rec: &OwnedImagePageUpdate) -> Result<usize, GpuError> {
    if !rec.active {
        return inactive_size(rec);
    }
    let empty = rec.width == 0 || rec.height == 0;
    if empty || exceeds_page_limit(rec) {
        return Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload {
            reason: format!(
                "active image page {} dimensions {}x{} outside 1..={MAX_IMAGE_PAGE_DIMENSION}",
                rec.page_idx, rec.width, rec.height
            ),
        }));
    }
    let page_bytes = checked_rgba_bytes(rec.width, rec.height)?;
    if page_bytes > MAX_IMAGE_MIRROR_CPU_BYTES {
        return Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload {
            reason: format!(
                "active image page {} footprint {page_bytes} bytes exceeds maximum {MAX_IMAGE_MIRROR_CPU_BYTES}",
                rec.page_idx
            ),
        }));
    }
    validate_rows(rec)?;
    Ok(page_bytes)
}

fn exceeds_page_limit(rec: &OwnedImagePageUpdate) -> bool {
    rec.width > MAX_IMAGE_PAGE_DIMENSION || rec.height > MAX_IMAGE_PAGE_DIMENSION
}

fn validate_rows(rec: &OwnedImagePageUpdate) -> Result<(), GpuError> {
    if rec.dirty_y_start > rec.dirty_y_end || rec.dirty_y_end > rec.height {
        return Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload {
            reason: format!(
                "image page {} dirty rows {}..{} out of bounds for height {}",
                rec.page_idx, rec.dirty_y_start, rec.dirty_y_end, rec.height
            ),
        }));
    }
    let expected_dirty = checked_rgba_bytes(rec.width, rec.dirty_y_end - rec.dirty_y_start)?;
    if rec.rgba.len() != expected_dirty {
        return Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload {
            reason: format!(
                "image page {} rgba byte length {} does not match expected {expected_dirty}",
                rec.page_idx,
                rec.rgba.len()
            ),
        }));
    }
    Ok(())
}

fn inactive_size(rec: &OwnedImagePageUpdate) -> Result<usize, GpuError> {
    let has_dimensions = rec.width != 0 || rec.height != 0;
    if has_dimensions || has_payload(rec) {
        return Err(GpuError::ShmRing(ShmRingError::InvalidImagePayload {
            reason: format!(
                "inactive image page {} must have zero dimensions and empty rgba",
                rec.page_idx
            ),
        }));
    }
    Ok(0)
}

fn has_payload(rec: &OwnedImagePageUpdate) -> bool {
    let has_rows = rec.dirty_y_start != 0 || rec.dirty_y_end != 0;
    has_rows || !rec.rgba.is_empty()
}
