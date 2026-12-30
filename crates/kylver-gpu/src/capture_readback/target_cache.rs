// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use crate::client_import::ClientBufferId;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{ImportedCaptureTarget, import_capture_dmabuf_target};
use crate::error::GpuError;
use crate::format_table::ClientFormatInfo;
use crate::scanout_target::ScanoutDmabufDesc;

pub const DEFAULT_CAPTURE_DMABUF_CACHE_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CaptureBlitCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub len: usize,
}

#[derive(Clone)]
pub struct CaptureTargetPin(Arc<ImportedCaptureTarget>);

impl fmt::Debug for CaptureTargetPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureTargetPin")
            .field("width", &self.0.width())
            .field("height", &self.0.height())
            .field("fourcc", &self.0.fourcc())
            .field("modifier", &format_args!("{:#x}", self.0.modifier()))
            .finish_non_exhaustive()
    }
}

impl CaptureTargetPin {
    #[must_use]
    pub(crate) const fn new(target: Arc<ImportedCaptureTarget>) -> Self {
        Self(target)
    }

    #[must_use]
    pub(crate) fn target(&self) -> &ImportedCaptureTarget {
        &self.0
    }

    #[must_use]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.0.width(), self.0.height())
    }

    #[must_use]
    pub fn fourcc(&self) -> u32 {
        self.0.fourcc()
    }

    #[must_use]
    pub fn modifier(&self) -> u64 {
        self.0.modifier()
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

struct CachedCaptureTarget {
    target: Arc<ImportedCaptureTarget>,
    last_used: u64,
    // Remember when a driver genuinely refused a strategy so subsequent frames do not thrash.
    copy_dst_unavailable: bool,
    render_attachment_unavailable: bool,
}

impl CachedCaptureTarget {
    fn is_reusable_for(&self, desc: &ScanoutDmabufDesc<'_>, for_copy_dst: bool) -> bool {
        if !self.target.matches_desc(desc) {
            return false;
        }
        if self.target.supports_strategy(for_copy_dst) {
            return true;
        }
        if for_copy_dst {
            self.copy_dst_unavailable
        } else {
            self.render_attachment_unavailable
        }
    }
}

impl fmt::Debug for CachedCaptureTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedCaptureTarget")
            .field("last_used", &self.last_used)
            .field("width", &self.target.width())
            .field("height", &self.target.height())
            .field("fourcc", &self.target.fourcc())
            .field("modifier", &format_args!("{:#x}", self.target.modifier()))
            .field("copy_dst_unavailable", &self.copy_dst_unavailable)
            .field(
                "render_attachment_unavailable",
                &self.render_attachment_unavailable,
            )
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct CaptureDmabufTargetCache {
    entries: HashMap<ClientBufferId, CachedCaptureTarget>,
    capacity: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl Default for CaptureDmabufTargetCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureDmabufTargetCache {
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CAPTURE_DMABUF_CACHE_CAPACITY)
    }

    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity: capacity.max(1),
            clock: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn stats(&self) -> CaptureBlitCacheStats {
        CaptureBlitCacheStats {
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            len: self.entries.len(),
        }
    }

    pub fn get_or_import(
        &mut self,
        ctx: &VulkanHostContext,
        buffer_id: ClientBufferId,
        desc: &ScanoutDmabufDesc<'_>,
        format_info: ClientFormatInfo,
        prefer_copy_dst: bool,
    ) -> Result<CaptureTargetPin, GpuError> {
        if ctx.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        self.get_or_import_with(buffer_id, desc, prefer_copy_dst, || {
            import_capture_dmabuf_target(ctx, desc, format_info, prefer_copy_dst)
        })
    }

    pub(crate) fn get_or_import_with(
        &mut self,
        buffer_id: ClientBufferId,
        desc: &ScanoutDmabufDesc<'_>,
        prefer_copy_dst: bool,
        import: impl FnOnce() -> Result<ImportedCaptureTarget, GpuError>,
    ) -> Result<CaptureTargetPin, GpuError> {
        if let Some(entry) = self.entries.get_mut(&buffer_id)
            && entry.is_reusable_for(desc, prefer_copy_dst)
        {
            self.clock = self.clock.wrapping_add(1);
            entry.last_used = self.clock;
            self.hits += 1;
            return Ok(CaptureTargetPin::new(Arc::clone(&entry.target)));
        }

        self.misses += 1;
        let imported = Arc::new(import()?);
        let copy_dst_unavailable = prefer_copy_dst && !imported.supports_copy_dst();
        let render_attachment_unavailable =
            !prefer_copy_dst && !imported.supports_render_attachment();

        if !self.entries.contains_key(&buffer_id) {
            self.evict_lru_if_full();
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            buffer_id,
            CachedCaptureTarget {
                target: Arc::clone(&imported),
                last_used: self.clock,
                copy_dst_unavailable,
                render_attachment_unavailable,
            },
        );
        Ok(CaptureTargetPin::new(imported))
    }

    pub fn evict_ids(&mut self, ids: &[ClientBufferId]) -> usize {
        let mut removed = 0;
        for id in ids {
            if self.entries.remove(id).is_some() {
                removed += 1;
            }
        }
        removed
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn evict_lru_if_full(&mut self) {
        if self.entries.len() < self.capacity {
            return;
        }
        let victim = self
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(&id, _)| id);
        if let Some(id) = victim {
            let _ = self.entries.remove(&id);
            self.evictions += 1;
        }
    }
}
