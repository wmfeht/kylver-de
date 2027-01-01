// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Cursor, Read as _},
    path::Path,
};

use kylver_core::{OverviewItemId, OverviewSelectionNotice, OverviewSelectionNoticeKind};
use kylver_gpu::{ExternalTextureRef, VulkanHostContext};

use super::types::FROZEN_CAPTURE_VIEW_ID;

pub(super) const MAX_GHOST_ICON_CACHE_ENTRIES: usize = 16;
pub(super) const MAX_WINDOW_ICON_CACHE_ENTRIES: usize = 128;
pub(super) const MAX_ICON_CACHE_BYTES: usize = 32 * 1024 * 1024;
pub(super) const MAX_GHOST_ICON_FILE_BYTES: u64 = 2 * 1024 * 1024;
pub(super) const MAX_GHOST_ICON_DIMENSION: u32 = 2048;
pub(super) const MAX_GHOST_ICON_DECODE_ALLOC_BYTES: u64 = 16 * 1024 * 1024;
pub(super) const GHOST_LABEL_KEY_SALT: u64 = 0x686f_7374_6c61_626c;

enum GhostIconCacheEntry {
    Loaded {
        _texture: wgpu::Texture,
        view: wgpu::TextureView,
        view_id: u64,
        generation: u64,
        width: u32,
        height: u32,
        byte_len: usize,
        last_used: u64,
    },
    Unavailable {
        last_used: u64,
    },
}

impl GhostIconCacheEntry {
    fn touch(&mut self, tick: u64) {
        match self {
            Self::Loaded { last_used, .. } | Self::Unavailable { last_used } => *last_used = tick,
        }
    }

    const fn last_used(&self) -> u64 {
        match self {
            Self::Loaded { last_used, .. } | Self::Unavailable { last_used } => *last_used,
        }
    }

    const fn view_id(&self) -> Option<u64> {
        match self {
            Self::Loaded { view_id, .. } => Some(*view_id),
            Self::Unavailable { .. } => None,
        }
    }

    const fn byte_len(&self) -> usize {
        match self {
            Self::Loaded { byte_len, .. } => *byte_len,
            Self::Unavailable { .. } => 0,
        }
    }
}

pub(super) struct GhostIconCache {
    entries: HashMap<String, GhostIconCacheEntry>,
    pinned_keys: HashSet<String>,
    in_pass: bool,
    max_entries: usize,
    max_bytes: usize,
    total_bytes: usize,
    access_counter: u64,
    next_generation: u64,
}

impl Default for GhostIconCache {
    fn default() -> Self {
        Self::new()
    }
}

impl GhostIconCache {
    pub(super) fn new() -> Self {
        Self::with_limits(MAX_GHOST_ICON_CACHE_ENTRIES, MAX_ICON_CACHE_BYTES)
    }

    pub(super) fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            pinned_keys: HashSet::new(),
            in_pass: false,
            max_entries,
            max_bytes,
            total_bytes: 0,
            access_counter: 0,
            next_generation: 1,
        }
    }

    pub(super) fn begin_pass(&mut self) {
        self.pinned_keys.clear();
        self.in_pass = true;
    }

    pub(super) fn end_pass(&mut self) {
        self.pinned_keys.clear();
        self.in_pass = false;
    }

    fn pin_if_in_pass(&mut self, key: &str) {
        if self.in_pass {
            self.pinned_keys.insert(key.to_owned());
        }
    }

    pub(super) fn remove_key(&mut self, key: &str) -> Option<u64> {
        let trimmed = key.trim();
        self.pinned_keys.remove(trimmed);
        let removed = self.entries.remove(trimmed)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len());
        removed.view_id()
    }

    pub(super) fn clear(&mut self) -> Vec<u64> {
        let evicted: Vec<u64> = self
            .entries
            .values()
            .filter_map(GhostIconCacheEntry::view_id)
            .collect();
        self.entries.clear();
        self.pinned_keys.clear();
        self.in_pass = false;
        self.total_bytes = 0;
        evicted
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn loaded_count(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| matches!(entry, GhostIconCacheEntry::Loaded { .. }))
            .count()
    }

    pub(super) fn external_views(&self) -> impl Iterator<Item = (u64, ExternalTextureRef<'_>)> {
        self.entries.values().filter_map(|entry| match entry {
            GhostIconCacheEntry::Loaded {
                view,
                view_id,
                generation,
                ..
            } => Some((
                *view_id,
                ExternalTextureRef {
                    view,
                    generation: *generation,
                },
            )),
            GhostIconCacheEntry::Unavailable { .. } => None,
        })
    }

    pub(super) fn external_view_generations(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.entries.values().filter_map(|entry| match entry {
            GhostIconCacheEntry::Loaded {
                view_id,
                generation,
                ..
            } => Some((*view_id, *generation)),
            GhostIconCacheEntry::Unavailable { .. } => None,
        })
    }

    pub(super) fn get_or_load(
        &mut self,
        ctx: &VulkanHostContext,
        path_str: &str,
        next_view_id: &mut u64,
    ) -> (Option<(u64, u32, u32)>, Vec<u64>) {
        let key = path_str.trim();
        if key.is_empty() {
            return (None, Vec::new());
        }

        self.access_counter = self.access_counter.wrapping_add(1);
        let tick = self.access_counter;

        if let Some(entry) = self.entries.get_mut(key) {
            entry.touch(tick);
            let info = cached_entry_info(entry);
            self.pin_if_in_pass(key);
            return (info, Vec::new());
        }

        let mut evicted = self.evict_if_full(0);
        let Some((width, height, rgba)) = decode_png_icon_file(Path::new(key)) else {
            self.entries.insert(
                key.to_owned(),
                GhostIconCacheEntry::Unavailable { last_used: tick },
            );
            self.pin_if_in_pass(key);
            return (None, evicted);
        };
        let byte_len = rgba.len();
        evicted.extend(self.evict_if_full(byte_len));

        let (texture, view) = upload_ghost_icon_texture(ctx, width, height, &rgba);
        let view_id = *next_view_id;
        *next_view_id = next_view_id.wrapping_add(1).max(FROZEN_CAPTURE_VIEW_ID + 1);
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);

        self.total_bytes = self.total_bytes.saturating_add(byte_len);
        self.pin_if_in_pass(key);
        self.entries.insert(
            key.to_owned(),
            GhostIconCacheEntry::Loaded {
                _texture: texture,
                view,
                view_id,
                generation,
                width,
                height,
                byte_len,
                last_used: tick,
            },
        );
        (Some((view_id, width, height)), evicted)
    }

    fn evict_if_full(&mut self, incoming_bytes: usize) -> Vec<u64> {
        let mut evicted = Vec::new();
        while self.entries.len() >= self.max_entries
            || (incoming_bytes > 0
                && self.total_bytes.saturating_add(incoming_bytes) > self.max_bytes)
        {
            let Some(oldest_key) = self
                .entries
                .iter()
                .filter(|(k, _)| !self.pinned_keys.contains(k.as_str()))
                .min_by_key(|(_, entry)| entry.last_used())
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_len());
                if let Some(view_id) = removed.view_id() {
                    evicted.push(view_id);
                }
            }
        }
        evicted
    }
}

const fn cached_entry_info(entry: &GhostIconCacheEntry) -> Option<(u64, u32, u32)> {
    match entry {
        GhostIconCacheEntry::Loaded {
            view_id,
            width,
            height,
            ..
        } => Some((*view_id, *width, *height)),
        GhostIconCacheEntry::Unavailable { .. } => None,
    }
}

fn upload_ghost_icon_texture(
    ctx: &VulkanHostContext,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> (wgpu::Texture, wgpu::TextureView) {
    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-overview-ghost-icon"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width.saturating_mul(4)),
            rows_per_image: Some(height),
        },
        extent,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn is_valid_icon_file_meta(meta: &std::fs::Metadata) -> bool {
    meta.is_file() && (1..=MAX_GHOST_ICON_FILE_BYTES).contains(&meta.len())
}

fn is_valid_icon_dims(w: u32, h: u32) -> bool {
    (1..=MAX_GHOST_ICON_DIMENSION).contains(&w) && (1..=MAX_GHOST_ICON_DIMENSION).contains(&h)
}

fn read_bounded_png_bytes(path: &Path) -> Option<Vec<u8>> {
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("png") {
        return None;
    }
    let file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !is_valid_icon_file_meta(&meta) {
        return None;
    }
    let mut bytes =
        Vec::with_capacity(usize::try_from(meta.len().min(MAX_GHOST_ICON_FILE_BYTES)).unwrap_or(0));
    file.take(MAX_GHOST_ICON_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || (bytes.len() as u64) > MAX_GHOST_ICON_FILE_BYTES {
        return None;
    }
    Some(bytes)
}

pub(super) fn decode_png_icon_file(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = read_bounded_png_bytes(path)?;
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_GHOST_ICON_DIMENSION);
    limits.max_image_height = Some(MAX_GHOST_ICON_DIMENSION);
    limits.max_alloc = Some(MAX_GHOST_ICON_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    is_valid_icon_dims(w, h).then(|| (w, h, rgba.into_raw()))
}

pub(super) fn fnv1a_mix_u64(hash: &mut u64, value: u64) {
    *hash ^= value;
    *hash = hash.wrapping_mul(0x0100_0000_01b3);
}

pub(super) fn fnv1a_mix_str(hash: &mut u64, s: &str) {
    fnv1a_mix_u64(hash, s.len() as u64);
    for byte in s.as_bytes() {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

pub(super) fn hash_overview_item(item: Option<&OverviewItemId>) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    match item {
        None => fnv1a_mix_u64(&mut hash, 0),
        Some(OverviewItemId::Window(id)) => {
            fnv1a_mix_u64(&mut hash, 1);
            fnv1a_mix_u64(&mut hash, id.0);
        }
        Some(OverviewItemId::GhostApp(id)) => {
            fnv1a_mix_u64(&mut hash, 2);
            fnv1a_mix_str(&mut hash, id);
        }
    }
    hash
}

pub(super) fn hash_overview_selection_notice(notice: Option<&OverviewSelectionNotice>) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let Some(notice) = notice else {
        fnv1a_mix_u64(&mut hash, 0);
        return hash;
    };
    let tag = match notice.kind {
        OverviewSelectionNoticeKind::WindowClosed => 1,
        OverviewSelectionNoticeKind::SelectionChanged => 2,
    };
    fnv1a_mix_u64(&mut hash, tag);
    fnv1a_mix_str(&mut hash, &notice.title);
    fnv1a_mix_str(&mut hash, &notice.app_id);
    hash
}

pub(super) fn fnv1a_hash_str(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in s.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
