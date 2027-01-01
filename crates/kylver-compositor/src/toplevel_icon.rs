// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs::{self, DirBuilder, OpenOptions},
    io::Write as _,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use kylver_core::WindowId;
use smithay::{
    reexports::{
        wayland_protocols::xdg::toplevel_icon::v1::server::{
            xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
            xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::{ClientId, GlobalId, ObjectId},
            protocol::{wl_buffer::WlBuffer, wl_shm, wl_surface::WlSurface},
        },
    },
    wayland::{
        compositor::{Cacheable, with_states},
        shm::{BufferAccessError, BufferData, ShmBufferUserData, with_buffer_contents},
    },
};
use tracing::warn;

use crate::state::KylverState;

pub const PREFERRED_ICON_SIZES: &[i32] = &[16, 24, 32, 48, 64];
pub const MAX_TOPLEVEL_ICON_DIMENSION: u32 = 512;
pub const MAX_ICON_SCALE: i32 = 16;
pub const MAX_ICON_BUFFERS: usize = 16;
pub const MAX_ICON_TOTAL_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ICON_NAME_BYTES: usize = 255;
pub const MAX_ICONS_PER_CLIENT: usize = 64;
pub const MAX_PENDING_BYTES_PER_CLIENT: usize = 16 * 1024 * 1024;
const MAX_NAMED_ICON_CACHE_ENTRIES: usize = 256;
const TARGET_ICON_PX: u32 = 64;

static CACHE_INSTANCE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct DecodedIconBuffer {
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub rgba: Arc<[u8]>,
}

#[derive(Debug, Clone)]
struct IconBufferEntry {
    buffer_id: ObjectId,
    decoded: DecodedIconBuffer,
}

#[derive(Debug)]
struct RetainedRgbaLease {
    counter: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for RetainedRgbaLease {
    fn drop(&mut self) {
        self.counter.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedToplevelIcon {
    pub icon_name: Option<String>,
    pub best_rgba: Option<(u32, u32, Arc<[u8]>)>,
    pub best_size: Option<(u32, u32)>,
    pub content_hash: u64,
    pub png_hash: Option<u64>,
    _retained_lease: Option<Arc<RetainedRgbaLease>>,
}

#[derive(Debug, Clone, Default)]
pub struct ToplevelIconCachedState {
    pub icon: Option<Arc<ResolvedToplevelIcon>>,
    explicit_update: bool,
}

impl Cacheable for ToplevelIconCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        if !std::mem::take(&mut self.explicit_update) {
            return Self {
                icon: None,
                explicit_update: false,
            };
        }
        Self {
            icon: self.icon.clone(),
            explicit_update: true,
        }
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        if self.explicit_update {
            into.icon = self.icon;
            into.explicit_update = true;
        }
    }
}

#[derive(Debug, Default)]
struct IconBuilderState {
    icon_name: Option<String>,
    buffers: Vec<IconBufferEntry>,
    total_bytes: usize,
}

#[derive(Debug, Default)]
struct BuilderQuotaCharge {
    client_id: Option<ClientId>,
    over_quota: bool,
    charged_bytes: usize,
}

#[derive(Debug, Default)]
pub struct XdgToplevelIconUserData {
    builder: Mutex<IconBuilderState>,
    frozen: OnceLock<Option<Arc<ResolvedToplevelIcon>>>,
    quota: Mutex<BuilderQuotaCharge>,
}

impl XdgToplevelIconUserData {
    fn for_client(client_id: ClientId, over_quota: bool) -> Self {
        Self {
            builder: Mutex::new(IconBuilderState::default()),
            frozen: OnceLock::new(),
            quota: Mutex::new(BuilderQuotaCharge {
                client_id: Some(client_id),
                over_quota,
                charged_bytes: 0,
            }),
        }
    }

    fn is_over_quota(&self) -> bool {
        self.quota
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .over_quota
    }

    fn is_immutable(&self) -> bool {
        self.frozen.get().is_some()
    }

    fn release_charged_bytes(&self, state: &mut ToplevelIconState) {
        let (client_id, bytes) = {
            let mut quota = self
                .quota
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let bytes = std::mem::take(&mut quota.charged_bytes);
            (quota.client_id.clone(), bytes)
        };
        if bytes > 0
            && let Some(client_id) = client_id
        {
            state.release_pending_bytes(&client_id, bytes);
        }
    }

    fn insert_buffer(
        &self,
        new_id: ObjectId,
        decoded: DecodedIconBuffer,
        state: &mut ToplevelIconState,
    ) -> Result<Option<ObjectId>, &'static str> {
        let new_bytes = decoded.rgba.len();
        let mut builder = self
            .builder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let existing_idx = builder.buffers.iter().position(|entry| {
            entry.decoded.width == decoded.width
                && entry.decoded.height == decoded.height
                && entry.decoded.scale == decoded.scale
        });
        let (old_bytes, old_buffer_id) = match existing_idx {
            Some(idx) => (
                builder.buffers[idx].decoded.rgba.len(),
                Some(builder.buffers[idx].buffer_id.clone()),
            ),
            None => {
                if builder.buffers.len() >= MAX_ICON_BUFFERS {
                    return Err("icon exceeded maximum number of attached buffers");
                }
                (0, None)
            }
        };
        let next_total = builder
            .total_bytes
            .saturating_sub(old_bytes)
            .checked_add(new_bytes)
            .ok_or("icon buffer size overflow")?;
        if next_total > MAX_ICON_TOTAL_BYTES {
            return Err("icon exceeded maximum total pixel bytes");
        }
        let mut quota = self
            .quota
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let client_id = quota.client_id.clone();
        if let Some(ref cid) = client_id {
            if next_total > quota.charged_bytes {
                state.try_charge_pending_bytes(cid, next_total - quota.charged_bytes)?;
            } else if next_total < quota.charged_bytes {
                state.release_pending_bytes(cid, quota.charged_bytes - next_total);
            }
            quota.charged_bytes = next_total;
        }

        let entry = IconBufferEntry {
            buffer_id: new_id,
            decoded,
        };
        if let Some(idx) = existing_idx {
            builder.buffers[idx] = entry;
        } else {
            builder.buffers.push(entry);
        }
        builder.total_bytes = next_total;
        Ok(old_buffer_id)
    }

    fn freeze(&self, state: &mut ToplevelIconState) -> Option<Arc<ResolvedToplevelIcon>> {
        if self.is_over_quota() {
            return None;
        }
        if let Some(existing) = self.frozen.get() {
            return existing.clone();
        }
        let client_id = self
            .quota
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .client_id
            .clone();
        let retained_counter = client_id
            .as_ref()
            .map(|cid| state.retained_counter_for(cid));
        let resolved = self
            .frozen
            .get_or_init(|| {
                let mut builder = self
                    .builder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let out = build_resolved_icon(&mut builder, retained_counter);
                builder.buffers.clear();
                builder.buffers.shrink_to_fit();
                builder.icon_name = None;
                builder.total_bytes = 0;
                out
            })
            .clone();
        self.release_charged_bytes(state);
        resolved
    }

    fn on_destroy(&self, state: &mut ToplevelIconState) {
        self.release_charged_bytes(state);
        let (client_id, over_quota) = {
            let mut quota = self
                .quota
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (quota.client_id.take(), quota.over_quota)
        };
        if !over_quota && let Some(client_id) = client_id {
            state.release_icon_slot(&client_id);
        }
        let mut builder = self
            .builder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        builder.buffers.clear();
        builder.buffers.shrink_to_fit();
        builder.icon_name = None;
        builder.total_bytes = 0;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CachedPngRef {
    hash: u64,
    file_id: u64,
}

#[derive(Debug, Default)]
struct WindowIconRecord {
    icon_name: Option<String>,
    icon_path: Option<String>,
    content_hash: Option<u64>,
    png_ref: Option<CachedPngRef>,
}

#[derive(Debug)]
struct CachedPngFile {
    file_id: u64,
    width: u32,
    height: u32,
    png_len: u64,
    path: PathBuf,
    ref_count: usize,
}

#[derive(Debug, Default)]
struct ClientIconQuota {
    live_icons: usize,
    pending_bytes: usize,
    retained_bytes: Arc<AtomicUsize>,
}

impl ClientIconQuota {
    fn retained_len(&self) -> usize {
        self.retained_bytes.load(Ordering::Acquire)
    }

    fn total_bytes_checked(&self) -> Option<usize> {
        self.pending_bytes.checked_add(self.retained_len())
    }

    fn total_bytes(&self) -> usize {
        self.pending_bytes.saturating_add(self.retained_len())
    }

    fn is_empty(&self) -> bool {
        self.live_icons == 0
            && self.pending_bytes == 0
            && self.retained_len() == 0
            && Arc::strong_count(&self.retained_bytes) == 1
    }
}

#[derive(Debug)]
struct BufferWatcher {
    icon_id: ObjectId,
    icon: smithay::reexports::wayland_server::Weak<XdgToplevelIconV1>,
    ref_count: usize,
}

#[derive(Debug)]
pub struct ToplevelIconState {
    global: GlobalId,
    cache_dir: Option<PathBuf>,
    next_file_seq: u64,
    windows: HashMap<WindowId, WindowIconRecord>,
    files_by_hash: HashMap<u64, Vec<CachedPngFile>>,
    named_icon_cache: HashMap<String, Option<String>>,
    client_quotas: HashMap<ClientId, ClientIconQuota>,
    buffer_watchers: HashMap<ObjectId, Vec<BufferWatcher>>,
}

impl ToplevelIconState {
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        // Standard Wayland protocol: exposed to all clients including sandboxes.
        let global = display.create_global::<KylverState, XdgToplevelIconManagerV1, ()>(1, ());
        Self {
            global,
            cache_dir: None,
            next_file_seq: 1,
            windows: HashMap::new(),
            files_by_hash: HashMap::new(),
            named_icon_cache: HashMap::new(),
            client_quotas: HashMap::new(),
            buffer_watchers: HashMap::new(),
        }
    }

    fn retained_counter_for(&mut self, client_id: &ClientId) -> Arc<AtomicUsize> {
        Arc::clone(
            &self
                .client_quotas
                .entry(client_id.clone())
                .or_default()
                .retained_bytes,
        )
    }

    fn try_reserve_icon_slot(&mut self, client_id: ClientId) -> bool {
        if !self.client_quotas.contains_key(&client_id) {
            self.client_quotas.retain(|_, q| !q.is_empty());
        }
        let quota = self.client_quotas.entry(client_id).or_default();
        if quota.live_icons >= MAX_ICONS_PER_CLIENT {
            return false;
        }
        quota.live_icons += 1;
        true
    }

    fn release_icon_slot(&mut self, client_id: &ClientId) {
        if let Some(quota) = self.client_quotas.get_mut(client_id) {
            quota.live_icons = quota.live_icons.saturating_sub(1);
            if quota.is_empty() {
                self.client_quotas.remove(client_id);
            }
        }
    }

    fn try_charge_pending_bytes(
        &mut self,
        client_id: &ClientId,
        delta: usize,
    ) -> Result<(), &'static str> {
        let quota = self.client_quotas.entry(client_id.clone()).or_default();
        let next_total = quota
            .total_bytes_checked()
            .and_then(|total| total.checked_add(delta))
            .ok_or("client icon byte quota overflow")?;
        if next_total > MAX_PENDING_BYTES_PER_CLIENT {
            return Err("client exceeded maximum pending toplevel icon bytes");
        }
        quota.pending_bytes = quota
            .pending_bytes
            .checked_add(delta)
            .ok_or("client icon byte quota overflow")?;
        Ok(())
    }

    fn release_pending_bytes(&mut self, client_id: &ClientId, delta: usize) {
        if let Some(quota) = self.client_quotas.get_mut(client_id) {
            quota.pending_bytes = quota.pending_bytes.saturating_sub(delta);
            if quota.is_empty() {
                self.client_quotas.remove(client_id);
            }
        }
    }

    #[must_use]
    pub fn client_quota_usage(&self, client_id: &ClientId) -> (usize, usize) {
        self.client_quotas
            .get(client_id)
            .map_or((0, 0), |q| (q.live_icons, q.total_bytes()))
    }

    #[must_use]
    pub fn watcher_count(&self) -> usize {
        self.buffer_watchers.values().map(Vec::len).sum()
    }

    fn prune_dead_watchers(watchers: &mut Vec<BufferWatcher>) {
        watchers.retain(|w| w.icon.upgrade().is_ok_and(|icon| icon.is_alive()));
    }

    pub fn watch_buffer(&mut self, buffer_id: ObjectId, icon: &XdgToplevelIconV1) {
        let icon_id = icon.id();
        let watchers = self.buffer_watchers.entry(buffer_id).or_default();
        Self::prune_dead_watchers(watchers);
        if let Some(existing) = watchers.iter_mut().find(|w| w.icon_id == icon_id) {
            existing.ref_count = existing.ref_count.saturating_add(1);
            return;
        }
        watchers.push(BufferWatcher {
            icon_id,
            icon: icon.downgrade(),
            ref_count: 1,
        });
    }

    pub fn unwatch_buffer(&mut self, buffer_id: &ObjectId, icon_id: &ObjectId) {
        let Some(watchers) = self.buffer_watchers.get_mut(buffer_id) else {
            return;
        };
        if let Some(pos) = watchers.iter().position(|w| &w.icon_id == icon_id) {
            if watchers[pos].ref_count > 1 {
                watchers[pos].ref_count -= 1;
            } else {
                watchers.swap_remove(pos);
            }
        }
        Self::prune_dead_watchers(watchers);
        if watchers.is_empty() {
            self.buffer_watchers.remove(buffer_id);
        }
    }

    pub fn unwatch_icon(&mut self, icon_id: &ObjectId) {
        self.buffer_watchers.retain(|_, watchers| {
            watchers
                .retain(|w| &w.icon_id != icon_id && w.icon.upgrade().is_ok_and(|r| r.is_alive()));
            !watchers.is_empty()
        });
    }

    pub fn on_buffer_destroyed(&mut self, buffer_id: &ObjectId) {
        let Some(watchers) = self.buffer_watchers.remove(buffer_id) else {
            return;
        };
        for watcher in watchers {
            if let Ok(icon) = watcher.icon.upgrade()
                && icon.is_alive()
            {
                icon.post_error(
                    xdg_toplevel_icon_v1::Error::NoBuffer,
                    "the provided buffer has been destroyed before the toplevel icon",
                );
            }
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    #[must_use]
    pub fn window_icon_metadata(&self, id: WindowId) -> (Option<String>, Option<String>) {
        let Some(rec) = self.windows.get(&id) else {
            return (None, None);
        };
        (rec.icon_name.clone(), rec.icon_path.clone())
    }

    #[must_use]
    pub fn window_icon_path(&self, id: WindowId) -> Option<&str> {
        self.windows.get(&id)?.icon_path.as_deref()
    }

    pub fn overview_icon_path(&mut self, id: WindowId) -> Option<String> {
        let (icon_name, fallback_path) = {
            let rec = self.windows.get(&id)?;
            (rec.icon_name.clone(), rec.icon_path.clone())
        };
        if let Some(name) = icon_name
            && let Some(themed) = self.resolve_named_icon_png(&name)
        {
            return Some(themed);
        }
        fallback_path
    }

    fn resolve_named_icon_png(&mut self, icon_name: &str) -> Option<String> {
        if let Some(cached) = self.named_icon_cache.get(icon_name) {
            return cached.clone();
        }
        let sanitized = sanitize_icon_name(icon_name)?;
        let resolved = lookup_xdg_hicolor_png(&sanitized);
        if self.named_icon_cache.len() >= MAX_NAMED_ICON_CACHE_ENTRIES {
            self.named_icon_cache.clear();
        }
        self.named_icon_cache
            .insert(sanitized.to_owned(), resolved.clone());
        resolved
    }

    #[must_use]
    pub fn cached_file_count(&self) -> usize {
        self.files_by_hash.values().map(Vec::len).sum()
    }

    fn acquire_png_file(
        &mut self,
        id: WindowId,
        png_hash: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Option<(CachedPngRef, String)> {
        let encoded = encode_rgba_png(width, height, rgba)?;
        let encoded_len = encoded.len() as u64;
        if let Some(bucket) = self.files_by_hash.get_mut(&png_hash)
            && let Some(existing) = bucket.iter_mut().find(|entry| {
                entry.width == width
                    && entry.height == height
                    && entry.png_len == encoded_len
                    && fs::read(&entry.path).ok().as_deref() == Some(encoded.as_slice())
            })
        {
            existing.ref_count = existing.ref_count.saturating_add(1);
            return Some((
                CachedPngRef {
                    hash: png_hash,
                    file_id: existing.file_id,
                },
                existing.path.to_string_lossy().into_owned(),
            ));
        }
        let (file_id, path) = self.write_cached_png(id, &encoded)?;
        let path_str = path.to_string_lossy().into_owned();
        self.files_by_hash
            .entry(png_hash)
            .or_default()
            .push(CachedPngFile {
                file_id,
                width,
                height,
                png_len: encoded_len,
                path,
                ref_count: 1,
            });
        Some((
            CachedPngRef {
                hash: png_hash,
                file_id,
            },
            path_str,
        ))
    }

    fn release_png_ref(&mut self, png_ref: Option<CachedPngRef>) {
        let Some(png_ref) = png_ref else {
            return;
        };
        let remove_path = if let Some(bucket) = self.files_by_hash.get_mut(&png_ref.hash) {
            let removed = if let Some(pos) = bucket
                .iter()
                .position(|entry| entry.file_id == png_ref.file_id)
            {
                if bucket[pos].ref_count > 1 {
                    bucket[pos].ref_count -= 1;
                    None
                } else {
                    Some(bucket.swap_remove(pos).path)
                }
            } else {
                None
            };
            if bucket.is_empty() {
                self.files_by_hash.remove(&png_ref.hash);
            }
            removed
        } else {
            None
        };
        remove_cached_file(remove_path);
    }

    pub fn set_window_icon(
        &mut self,
        id: WindowId,
        icon: Option<Arc<ResolvedToplevelIcon>>,
    ) -> bool {
        let Some(icon) = icon else {
            return self.remove_window(id);
        };
        if self
            .windows
            .get(&id)
            .is_some_and(|rec| rec.content_hash == Some(icon.content_hash))
        {
            return false;
        }
        let (png_ref, icon_path) = match (&icon.best_rgba, icon.png_hash) {
            (Some((w, h, rgba)), Some(hash)) => {
                match self.acquire_png_file(id, hash, *w, *h, rgba) {
                    Some((file_ref, path)) => (Some(file_ref), Some(path)),
                    None => (None, None),
                }
            }
            _ => (None, None),
        };
        if icon.icon_name.is_none() && icon_path.is_none() {
            return self.remove_window(id);
        }
        let next = WindowIconRecord {
            icon_name: icon.icon_name.clone(),
            icon_path,
            content_hash: Some(icon.content_hash),
            png_ref,
        };
        if let Some(prev) = self.windows.insert(id, next) {
            self.release_png_ref(prev.png_ref);
        }
        true
    }

    pub fn remove_window(&mut self, id: WindowId) -> bool {
        let Some(prev) = self.windows.remove(&id) else {
            return false;
        };
        self.release_png_ref(prev.png_ref);
        true
    }

    fn ensure_cache_dir(&mut self) -> Option<&Path> {
        if self.cache_dir.is_none() {
            let base = std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|v| !v.is_empty())
                .map_or_else(std::env::temp_dir, PathBuf::from);
            let seq = CACHE_INSTANCE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!(
                "kylver-toplevel-icons-{}-{seq}",
                std::process::id()
            ));
            let mut builder = DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&dir) {
                Ok(()) => self.cache_dir = Some(dir),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    let unique = base.join(format!(
                        "kylver-toplevel-icons-{}-{seq}-{}",
                        std::process::id(),
                        self.next_file_seq
                    ));
                    if let Err(create_err) = builder.create(&unique) {
                        warn!(error = %create_err, "failed to create toplevel icon cache directory");
                        return None;
                    }
                    self.cache_dir = Some(unique);
                }
                Err(err) => {
                    warn!(error = %err, "failed to create toplevel icon cache directory");
                    return None;
                }
            }
        }
        self.cache_dir.as_deref()
    }

    fn write_cached_png(&mut self, id: WindowId, png_bytes: &[u8]) -> Option<(u64, PathBuf)> {
        let seq = self.next_file_seq;
        self.next_file_seq = self.next_file_seq.wrapping_add(1);
        let dir = self.ensure_cache_dir()?;
        let path = dir.join(format!("win-{}-{seq}.png", id.0));
        let mut opts = OpenOptions::new();
        opts.write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW);
        let mut file = match opts.open(&path) {
            Ok(file) => file,
            Err(err) => {
                warn!(error = %err, path = %path.display(), "failed to create cached toplevel icon PNG");
                return None;
            }
        };
        if let Err(err) = file.write_all(png_bytes).and_then(|()| file.flush()) {
            warn!(error = %err, path = %path.display(), "failed to write cached toplevel icon PNG");
            drop(file);
            let _ = fs::remove_file(&path);
            return None;
        }
        Some((seq, path))
    }
}

impl Drop for ToplevelIconState {
    fn drop(&mut self) {
        self.windows.clear();
        for (_, bucket) in self.files_by_hash.drain() {
            for file in bucket {
                remove_cached_file(Some(file.path));
            }
        }
        if let Some(dir) = self.cache_dir.take() {
            let _ = fs::remove_dir(dir);
        }
    }
}

fn remove_cached_file(path: Option<PathBuf>) {
    if let Some(path) = path {
        let _ = fs::remove_file(path);
    }
}

fn lookup_xdg_hicolor_png(icon_name: &str) -> Option<String> {
    const SIZES: &[&str] = &["64x64", "48x48", "32x32", "128x128", "256x256", "16x16"];
    let file_name = format!("{icon_name}.png");
    let mut base_dirs = Vec::new();
    if let Some(home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        base_dirs.push(PathBuf::from(home));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        base_dirs.push(PathBuf::from(home).join(".local/share"));
    }
    if let Some(dirs) = std::env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty()) {
        base_dirs.extend(std::env::split_paths(&dirs));
    } else {
        base_dirs.push(PathBuf::from("/usr/local/share"));
        base_dirs.push(PathBuf::from("/usr/share"));
    }
    for base in base_dirs {
        for size in SIZES {
            let candidate = base
                .join("icons/hicolor")
                .join(size)
                .join("apps")
                .join(&file_name);
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
        let pixmap = base.join("pixmaps").join(&file_name);
        if pixmap.is_file() {
            return Some(pixmap.to_string_lossy().into_owned());
        }
    }
    None
}

#[must_use]
pub fn sanitize_icon_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ICON_NAME_BYTES {
        return None;
    }
    if trimmed.starts_with('.')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn fnv1a_mix(hash: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *hash ^= u64::from(byte);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

fn build_resolved_icon(
    builder: &mut IconBuilderState,
    retained_counter: Option<Arc<AtomicUsize>>,
) -> Option<Arc<ResolvedToplevelIcon>> {
    let best_idx = select_best_icon_buffer(&builder.buffers);
    if builder.icon_name.is_none() && best_idx.is_none() {
        return None;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    if let Some(ref name) = builder.icon_name {
        fnv1a_mix(&mut hash, &[1]);
        fnv1a_mix(&mut hash, &(name.len() as u64).to_le_bytes());
        fnv1a_mix(&mut hash, name.as_bytes());
    } else {
        fnv1a_mix(&mut hash, &[0]);
    }
    let (best_rgba, best_size, png_hash, retained_lease) = match best_idx {
        Some(idx) => {
            let entry = builder.buffers.swap_remove(idx);
            let mut p_hash: u64 = 0xcbf2_9ce4_8422_2325;
            fnv1a_mix(&mut p_hash, &entry.decoded.width.to_le_bytes());
            fnv1a_mix(&mut p_hash, &entry.decoded.height.to_le_bytes());
            fnv1a_mix(&mut p_hash, &entry.decoded.rgba);
            fnv1a_mix(&mut hash, &[1]);
            fnv1a_mix(&mut hash, &entry.decoded.width.to_le_bytes());
            fnv1a_mix(&mut hash, &entry.decoded.height.to_le_bytes());
            fnv1a_mix(&mut hash, &entry.decoded.scale.to_le_bytes());
            fnv1a_mix(&mut hash, &entry.decoded.rgba);
            let rgba_len = entry.decoded.rgba.len();
            let lease = retained_counter.filter(|_| rgba_len > 0).map(|counter| {
                counter.fetch_add(rgba_len, Ordering::AcqRel);
                Arc::new(RetainedRgbaLease {
                    counter,
                    bytes: rgba_len,
                })
            });
            (
                Some((
                    entry.decoded.width,
                    entry.decoded.height,
                    entry.decoded.rgba,
                )),
                Some((entry.decoded.width, entry.decoded.height)),
                Some(p_hash),
                lease,
            )
        }
        None => {
            fnv1a_mix(&mut hash, &[0]);
            (None, None, None, None)
        }
    };
    if builder.icon_name.is_none() && best_rgba.is_none() {
        return None;
    }
    Some(Arc::new(ResolvedToplevelIcon {
        icon_name: builder.icon_name.clone(),
        best_rgba,
        best_size,
        content_hash: hash,
        png_hash,
        _retained_lease: retained_lease,
    }))
}

fn select_best_icon_buffer(buffers: &[IconBufferEntry]) -> Option<usize> {
    buffers
        .iter()
        .enumerate()
        .min_by_key(|(_, entry)| {
            let size = entry.decoded.width;
            let dist_rank = if size >= TARGET_ICON_PX {
                (0u8, size - TARGET_ICON_PX)
            } else {
                (1u8, TARGET_ICON_PX - size)
            };
            (dist_rank, std::cmp::Reverse(entry.decoded.scale))
        })
        .map(|(idx, _)| idx)
}

fn unpremultiply_channel(c: u8, a: u8) -> u8 {
    let numerator = u32::from(c) * 255 + u32::from(a) / 2;
    (numerator / u32::from(a)).min(255) as u8
}

fn decode_pixel_to_rgba(format: wl_shm::Format, raw: [u8; 4]) -> [u8; 4] {
    let word = u32::from_ne_bytes(raw);
    let (r, g, b, a, premul) = match format {
        wl_shm::Format::Argb8888 => (
            (word >> 16) as u8,
            (word >> 8) as u8,
            word as u8,
            (word >> 24) as u8,
            true,
        ),
        wl_shm::Format::Xrgb8888 => (
            (word >> 16) as u8,
            (word >> 8) as u8,
            word as u8,
            255,
            false,
        ),
        wl_shm::Format::Abgr8888 => (
            word as u8,
            (word >> 8) as u8,
            (word >> 16) as u8,
            (word >> 24) as u8,
            true,
        ),
        wl_shm::Format::Xbgr8888 => (
            word as u8,
            (word >> 8) as u8,
            (word >> 16) as u8,
            255,
            false,
        ),
        _ => return [0, 0, 0, 0],
    };
    if !premul || a == 255 {
        return [r, g, b, a];
    }
    if a == 0 {
        return [0, 0, 0, 0];
    }
    [
        unpremultiply_channel(r, a),
        unpremultiply_channel(g, a),
        unpremultiply_channel(b, a),
        a,
    ]
}

fn is_supported_icon_format(format: wl_shm::Format) -> bool {
    matches!(
        format,
        wl_shm::Format::Argb8888
            | wl_shm::Format::Xrgb8888
            | wl_shm::Format::Abgr8888
            | wl_shm::Format::Xbgr8888
    )
}

fn validate_shm_icon_layout(
    data: &BufferData,
    pool_len: usize,
) -> Result<(u32, usize, usize, wl_shm::Format), &'static str> {
    if !is_supported_icon_format(data.format) {
        return Err("unsupported wl_shm format for toplevel icon");
    }
    if data.width <= 0 || data.height <= 0 {
        return Err("icon wl_buffer dimensions must be positive");
    }
    if data.width != data.height {
        return Err("icon wl_buffer must be square");
    }
    let dim = u32::try_from(data.width).map_err(|_| "icon wl_buffer dimension overflow")?;
    if dim > MAX_TOPLEVEL_ICON_DIMENSION {
        return Err("icon wl_buffer exceeds maximum allowed dimension");
    }
    let dim_usize = usize::try_from(dim).map_err(|_| "icon wl_buffer dimension overflow")?;
    let row_bytes = dim_usize
        .checked_mul(4)
        .ok_or("icon wl_buffer row bytes overflow")?;
    let offset = usize::try_from(data.offset).map_err(|_| "icon wl_buffer offset must be >= 0")?;
    let stride = usize::try_from(data.stride).map_err(|_| "icon wl_buffer stride must be >= 0")?;
    if stride < row_bytes {
        return Err("icon wl_buffer stride is smaller than row width");
    }
    let last_row_offset = (dim_usize - 1)
        .checked_mul(stride)
        .and_then(|v| offset.checked_add(v))
        .ok_or("icon wl_buffer layout overflow")?;
    let required_end = last_row_offset
        .checked_add(row_bytes)
        .ok_or("icon wl_buffer layout overflow")?;
    if required_end > pool_len
        || required_end > isize::MAX as usize
        || pool_len > isize::MAX as usize
    {
        return Err("icon wl_buffer extends beyond wl_shm_pool size");
    }
    Ok((dim, offset, stride, data.format))
}

enum CopyIconError {
    Protocol(&'static str),
    BadMap,
}

#[expect(
    unsafe_code,
    reason = "Smithay's wl_shm::with_buffer_contents exposes a raw *const u8 into a client MAP_SHARED pool; byte-wise volatile loads avoid UB from aliasing &[u8] slices or concurrent client writes without F_SEAL_WRITE"
)]
fn copy_shm_icon_rgba(buffer: &WlBuffer, scale: i32) -> Result<DecodedIconBuffer, CopyIconError> {
    if !(1..=MAX_ICON_SCALE).contains(&scale) {
        return Err(CopyIconError::Protocol(
            "icon buffer scale must be between 1 and 16",
        ));
    }
    let copied = with_buffer_contents(buffer, |ptr, pool_len, data| {
        if ptr.is_null() {
            return Err(CopyIconError::BadMap);
        }
        let (dim, offset, stride, format) =
            validate_shm_icon_layout(&data, pool_len).map_err(CopyIconError::Protocol)?;
        let dim_usize = dim as usize;
        let row_bytes = dim_usize * 4;
        let mut rgba = vec![0u8; row_bytes * dim_usize];
        let mut row_scratch = vec![0u8; row_bytes];
        for y in 0..dim_usize {
            let row_offset = offset + y * stride;
            for (i, dst) in row_scratch.iter_mut().enumerate() {
                let src_ptr = ptr.wrapping_add(row_offset + i);
                // SAFETY: `ptr` is checked non-null above; `validate_shm_icon_layout` guarantees
                // `pool_len <= isize::MAX as usize` and `row_offset + row_bytes <= pool_len`;
                // Smithay guarantees `ptr` is mapped and readable for `pool_len` bytes for the
                // duration of this closure and installs a `SIGBUS` handler covering truncated
                // backing files; `read_volatile` on `u8` has alignment 1, stays strictly inside
                // `[ptr, ptr + pool_len)`, never constructs a shared `&[u8]` over mutable client
                // memory, and tolerates concurrent `MAP_SHARED` client writes into the shm pool
                // without Rust data-race UB.
                *dst = unsafe { src_ptr.read_volatile() };
            }
            let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
            for (src_px, dst_px) in row_scratch
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
            {
                *dst_px = decode_pixel_to_rgba(format, *src_px);
            }
        }
        Ok(DecodedIconBuffer {
            width: dim,
            height: dim,
            scale,
            rgba: Arc::from(rgba),
        })
    });
    match copied {
        Ok(inner) => inner,
        Err(BufferAccessError::NotManaged) => Err(CopyIconError::Protocol(
            "the wl_buffer must be backed by wl_shm",
        )),
        Err(BufferAccessError::BadMap) => Err(CopyIconError::BadMap),
        Err(BufferAccessError::NotReadable | BufferAccessError::NotWritable) => {
            Err(CopyIconError::Protocol("failed to read wl_shm icon buffer"))
        }
    }
}

fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
    }
    Some(out)
}

#[must_use]
pub fn current_surface_toplevel_icon(surface: &WlSurface) -> Option<Arc<ResolvedToplevelIcon>> {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<ToplevelIconCachedState>()
            .current()
            .icon
            .clone()
    })
}

pub fn clear_surface_toplevel_icon(surface: &WlSurface) {
    with_states(surface, |states| {
        let mut cached = states.cached_state.get::<ToplevelIconCachedState>();
        let pending = cached.pending();
        pending.icon = None;
        pending.explicit_update = false;
        let current = cached.current();
        current.icon = None;
        current.explicit_update = false;
    });
}

impl KylverState {
    pub(crate) fn sync_window_toplevel_icon(&mut self, id: WindowId, surface: &WlSurface) -> bool {
        let icon = current_surface_toplevel_icon(surface);
        let changed = self.toplevel_icon.set_window_icon(id, icon);
        if changed {
            self.metadata_revision = self.metadata_revision.wrapping_add(1);
            if self.core.is_overview_active() {
                self.decorations_dirty = true;
                self.needs_redraw = true;
            }
        }
        changed
    }

    pub(crate) fn sync_toplevel_icon_on_commit(&mut self, surface: &WlSurface) {
        let Some(&win_id) = self.surface_to_window.get(&surface.id()) else {
            return;
        };
        if self.sync_window_toplevel_icon(win_id, surface) {
            self.push_shell_state_snapshot();
        }
    }
}

impl GlobalDispatch<XdgToplevelIconManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelIconManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        for &size in PREFERRED_ICON_SIZES {
            manager.icon_size(size);
        }
        manager.done();
    }
}

impl Dispatch<XdgToplevelIconManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        _manager: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_icon_manager_v1::Request::CreateIcon { id } => {
                let client_id = client.id();
                let over_quota = !state.toplevel_icon.try_reserve_icon_slot(client_id.clone());
                data_init.init(
                    id,
                    XdgToplevelIconUserData::for_client(client_id, over_quota),
                );
            }
            xdg_toplevel_icon_manager_v1::Request::SetIcon { toplevel, icon } => {
                let Some(toplevel_surface) = state.xdg_shell_state.get_toplevel(&toplevel) else {
                    return;
                };
                let resolved = icon.and_then(|icon_res| {
                    icon_res
                        .data::<XdgToplevelIconUserData>()
                        .and_then(|data| data.freeze(&mut state.toplevel_icon))
                });
                with_states(toplevel_surface.wl_surface(), |states| {
                    let mut cached = states.cached_state.get::<ToplevelIconCachedState>();
                    let pending = cached.pending();
                    pending.icon = resolved;
                    pending.explicit_update = true;
                });
            }
            xdg_toplevel_icon_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<XdgToplevelIconV1, XdgToplevelIconUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        icon: &XdgToplevelIconV1,
        request: xdg_toplevel_icon_v1::Request,
        data: &XdgToplevelIconUserData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_icon_v1::Request::SetName { icon_name } => {
                if data.is_over_quota() {
                    return;
                }
                if data.is_immutable() {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::Immutable,
                        "request made after the icon was assigned to a toplevel via set_icon",
                    );
                    return;
                }
                data.builder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .icon_name = sanitize_icon_name(&icon_name);
            }
            xdg_toplevel_icon_v1::Request::AddBuffer { buffer, scale } => {
                if data.is_over_quota() {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::InvalidBuffer,
                        "client exceeded maximum number of live toplevel icon objects",
                    );
                    return;
                }
                if data.is_immutable() {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::Immutable,
                        "request made after the icon was assigned to a toplevel via set_icon",
                    );
                    return;
                }
                if buffer.data::<ShmBufferUserData>().is_none() {
                    icon.post_error(
                        xdg_toplevel_icon_v1::Error::InvalidBuffer,
                        "the wl_buffer must be backed by wl_shm",
                    );
                    return;
                }
                let decoded = match copy_shm_icon_rgba(&buffer, scale) {
                    Ok(decoded) => decoded,
                    // Smithay already posted wl_shm::Error::InvalidFd on BadMap; avoid a conflicting error.
                    Err(CopyIconError::BadMap) => return,
                    Err(CopyIconError::Protocol(msg)) => {
                        icon.post_error(xdg_toplevel_icon_v1::Error::InvalidBuffer, msg);
                        return;
                    }
                };
                let new_buf_id = buffer.id();
                match data.insert_buffer(new_buf_id.clone(), decoded, &mut state.toplevel_icon) {
                    Ok(old_buf_id) => {
                        state.toplevel_icon.watch_buffer(new_buf_id, icon);
                        if let Some(old_id) = old_buf_id {
                            state.toplevel_icon.unwatch_buffer(&old_id, &icon.id());
                        }
                    }
                    Err(msg) => {
                        icon.post_error(xdg_toplevel_icon_v1::Error::InvalidBuffer, msg);
                    }
                }
            }
            xdg_toplevel_icon_v1::Request::Destroy => {
                data.on_destroy(&mut state.toplevel_icon);
                state.toplevel_icon.unwatch_icon(&icon.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &XdgToplevelIconV1,
        data: &XdgToplevelIconUserData,
    ) {
        data.on_destroy(&mut state.toplevel_icon);
        state.toplevel_icon.unwatch_icon(&resource.id());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_shm_icon_layout_rejects_pool_larger_than_isize_max() {
        let data = BufferData {
            offset: 0,
            width: 4,
            height: 4,
            stride: 16,
            format: wl_shm::Format::Argb8888,
        };
        assert!(validate_shm_icon_layout(&data, 64).is_ok());
        assert!(validate_shm_icon_layout(&data, (isize::MAX as usize).saturating_add(1)).is_err());
    }

    #[test]
    fn overview_icon_path_prefers_named_icon_lookup_and_falls_back_to_buffer_path() {
        let mut display =
            smithay::reexports::wayland_server::Display::<KylverState>::new().expect("display");
        let mut state = ToplevelIconState::new(&display.handle());
        let win = WindowId(42);
        let dir = tempfile::tempdir().expect("tempdir");
        let themed_png = dir.path().join("themed.png");
        std::fs::write(&themed_png, b"png").expect("write themed");
        let themed_str = themed_png.to_string_lossy().into_owned();
        state
            .named_icon_cache
            .insert("my-app".to_owned(), Some(themed_str.clone()));
        state
            .named_icon_cache
            .insert("missing-app".to_owned(), None);
        state.windows.insert(
            win,
            WindowIconRecord {
                icon_name: Some("my-app".to_owned()),
                icon_path: Some("/tmp/fallback.png".to_owned()),
                content_hash: Some(1),
                png_ref: None,
            },
        );
        assert_eq!(state.overview_icon_path(win), Some(themed_str));
        state.windows.get_mut(&win).expect("rec").icon_name = Some("missing-app".to_owned());
        assert_eq!(
            state.overview_icon_path(win),
            Some("/tmp/fallback.png".to_owned())
        );
        let _ = display.flush_clients();
    }

    #[test]
    fn acquire_png_file_isolates_hash_collisions_and_tracks_refcounts() {
        let display =
            smithay::reexports::wayland_server::Display::<KylverState>::new().expect("display");
        let mut state = ToplevelIconState::new(&display.handle());
        let forced_hash = 0xDEAD_BEEF_CAFE_BABE;
        let rgba_a = vec![255, 0, 0, 255];
        let rgba_b = vec![0, 255, 0, 255];
        let rgba_c = vec![0, 255, 0, 255, 0, 0, 255, 255, 1, 2, 3, 255, 4, 5, 6, 255];

        let (ref_a1, path_a1) = state
            .acquire_png_file(WindowId(1), forced_hash, 1, 1, &rgba_a)
            .expect("file a1");
        let (ref_a2, path_a2) = state
            .acquire_png_file(WindowId(2), forced_hash, 1, 1, &rgba_a)
            .expect("file a2");
        assert_eq!(ref_a1, ref_a2);
        assert_eq!(path_a1, path_a2);
        assert_eq!(state.cached_file_count(), 1);

        let (ref_b, path_b) = state
            .acquire_png_file(WindowId(3), forced_hash, 1, 1, &rgba_b)
            .expect("file b");
        assert_ne!(ref_a1, ref_b);
        assert_ne!(path_a1, path_b);
        assert_eq!(state.cached_file_count(), 2);

        let (ref_c, path_c) = state
            .acquire_png_file(WindowId(4), forced_hash, 2, 2, &rgba_c)
            .expect("file c");
        assert_ne!(ref_b, ref_c);
        assert_ne!(path_b, path_c);
        assert_eq!(state.cached_file_count(), 3);

        state.release_png_ref(Some(ref_a1));
        assert!(Path::new(&path_a1).exists());
        assert_eq!(state.cached_file_count(), 3);

        state.release_png_ref(Some(ref_a2));
        assert!(!Path::new(&path_a1).exists());
        assert!(Path::new(&path_b).exists());
        assert!(Path::new(&path_c).exists());
        assert_eq!(state.cached_file_count(), 2);

        state.release_png_ref(Some(ref_b));
        state.release_png_ref(Some(ref_c));
        assert_eq!(state.cached_file_count(), 0);
        assert!(state.files_by_hash.is_empty());
    }
}
