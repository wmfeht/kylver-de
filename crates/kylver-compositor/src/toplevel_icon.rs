// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs::{self, DirBuilder, OpenOptions},
    io::Write as _,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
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

#[derive(Debug, Clone)]
pub struct ResolvedToplevelIcon {
    pub icon_name: Option<String>,
    pub best_png: Option<Arc<[u8]>>,
    pub best_size: Option<(u32, u32)>,
    pub content_hash: u64,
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
pub struct XdgToplevelIconUserData {
    builder: Mutex<IconBuilderState>,
    frozen: OnceLock<Option<Arc<ResolvedToplevelIcon>>>,
}

impl XdgToplevelIconUserData {
    fn is_immutable(&self) -> bool {
        self.frozen.get().is_some()
    }

    fn insert_buffer(
        &self,
        new_id: ObjectId,
        decoded: DecodedIconBuffer,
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

    fn freeze(&self) -> Option<Arc<ResolvedToplevelIcon>> {
        self.frozen
            .get_or_init(|| {
                let builder = self
                    .builder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                build_resolved_icon(&builder)
            })
            .clone()
    }
}

#[derive(Debug, Default)]
struct WindowIconRecord {
    icon_name: Option<String>,
    icon_path: Option<String>,
    cached_file: Option<PathBuf>,
    content_hash: Option<u64>,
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
            buffer_watchers: HashMap::new(),
        }
    }

    pub fn watch_buffer(&mut self, buffer_id: ObjectId, icon: &XdgToplevelIconV1) {
        let icon_id = icon.id();
        let watchers = self.buffer_watchers.entry(buffer_id).or_default();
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
        if watchers.is_empty() {
            self.buffer_watchers.remove(buffer_id);
        }
    }

    pub fn unwatch_icon(&mut self, icon_id: &ObjectId) {
        self.buffer_watchers.retain(|_, watchers| {
            watchers.retain(|w| &w.icon_id != icon_id);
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

    #[must_use]
    pub fn cached_file_count(&self) -> usize {
        self.windows
            .values()
            .filter(|rec| rec.cached_file.is_some())
            .count()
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
        let cached_file = icon
            .best_png
            .as_deref()
            .and_then(|png| self.write_cached_png(id, png));
        let icon_path = cached_file
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let next = WindowIconRecord {
            icon_name: icon.icon_name.clone(),
            icon_path,
            cached_file,
            content_hash: Some(icon.content_hash),
        };
        if let Some(prev) = self.windows.insert(id, next) {
            remove_cached_file(prev.cached_file);
        }
        true
    }

    pub fn remove_window(&mut self, id: WindowId) -> bool {
        let Some(prev) = self.windows.remove(&id) else {
            return false;
        };
        remove_cached_file(prev.cached_file);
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

    fn write_cached_png(&mut self, id: WindowId, png_bytes: &[u8]) -> Option<PathBuf> {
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
        Some(path)
    }
}

impl Drop for ToplevelIconState {
    fn drop(&mut self) {
        for (_, rec) in self.windows.drain() {
            remove_cached_file(rec.cached_file);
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

fn build_resolved_icon(builder: &IconBuilderState) -> Option<Arc<ResolvedToplevelIcon>> {
    let best = select_best_icon_buffer(&builder.buffers);
    if builder.icon_name.is_none() && best.is_none() {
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
    let (best_png, best_size) = match best {
        Some(entry) => {
            fnv1a_mix(&mut hash, &[1]);
            fnv1a_mix(&mut hash, &entry.decoded.width.to_le_bytes());
            fnv1a_mix(&mut hash, &entry.decoded.height.to_le_bytes());
            fnv1a_mix(&mut hash, &entry.decoded.scale.to_le_bytes());
            fnv1a_mix(&mut hash, &entry.decoded.rgba);
            let encoded = encode_rgba_png(
                entry.decoded.width,
                entry.decoded.height,
                &entry.decoded.rgba,
            )
            .map(Arc::<[u8]>::from);
            let size = encoded
                .is_some()
                .then_some((entry.decoded.width, entry.decoded.height));
            (encoded, size)
        }
        None => {
            fnv1a_mix(&mut hash, &[0]);
            (None, None)
        }
    };
    if builder.icon_name.is_none() && best_png.is_none() {
        return None;
    }
    Some(Arc::new(ResolvedToplevelIcon {
        icon_name: builder.icon_name.clone(),
        best_png,
        best_size,
        content_hash: hash,
    }))
}

fn select_best_icon_buffer(buffers: &[IconBufferEntry]) -> Option<&IconBufferEntry> {
    buffers.iter().min_by_key(|entry| {
        let size = entry.decoded.width;
        let dist_rank = if size >= TARGET_ICON_PX {
            (0u8, size - TARGET_ICON_PX)
        } else {
            (1u8, TARGET_ICON_PX - size)
        };
        (dist_rank, std::cmp::Reverse(entry.decoded.scale))
    })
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
    if required_end > pool_len {
        return Err("icon wl_buffer extends beyond wl_shm_pool size");
    }
    Ok((dim, offset, stride, data.format))
}

#[expect(
    unsafe_code,
    reason = "Smithay's wl_shm::with_buffer_contents exposes a raw *const u8 into client shared memory; row-wise copy_nonoverlapping avoids UB from aliasing &[u8] slices"
)]
fn copy_shm_icon_rgba(buffer: &WlBuffer, scale: i32) -> Result<DecodedIconBuffer, &'static str> {
    if !(1..=MAX_ICON_SCALE).contains(&scale) {
        return Err("icon buffer scale must be between 1 and 16");
    }
    let copied = with_buffer_contents(buffer, |ptr, pool_len, data| {
        let (dim, offset, stride, format) = validate_shm_icon_layout(&data, pool_len)?;
        let dim_usize = dim as usize;
        let row_bytes = dim_usize * 4;
        let mut rgba = vec![0u8; row_bytes * dim_usize];
        let mut row_scratch = vec![0u8; row_bytes];
        for y in 0..dim_usize {
            let src_ptr = ptr.wrapping_add(offset + y * stride);
            // SAFETY: validate_shm_icon_layout proves offset + y * stride + row_bytes <= pool_len,
            // and `row_scratch` is a freshly owned buffer disjoint from the client shm mapping.
            unsafe {
                std::ptr::copy_nonoverlapping(src_ptr, row_scratch.as_mut_ptr(), row_bytes);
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
        Err(BufferAccessError::NotManaged) => Err("the wl_buffer must be backed by wl_shm"),
        Err(
            BufferAccessError::BadMap
            | BufferAccessError::NotReadable
            | BufferAccessError::NotWritable,
        ) => Err("failed to read wl_shm icon buffer"),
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
        _client: &Client,
        _manager: &XdgToplevelIconManagerV1,
        request: xdg_toplevel_icon_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_icon_manager_v1::Request::CreateIcon { id } => {
                data_init.init(id, XdgToplevelIconUserData::default());
            }
            xdg_toplevel_icon_manager_v1::Request::SetIcon { toplevel, icon } => {
                let Some(toplevel_surface) = state.xdg_shell_state.get_toplevel(&toplevel) else {
                    return;
                };
                let resolved = icon.and_then(|icon_res| {
                    icon_res
                        .data::<XdgToplevelIconUserData>()
                        .and_then(XdgToplevelIconUserData::freeze)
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
                    Err(msg) => {
                        icon.post_error(xdg_toplevel_icon_v1::Error::InvalidBuffer, msg);
                        return;
                    }
                };
                let new_buf_id = buffer.id();
                match data.insert_buffer(new_buf_id.clone(), decoded) {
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
                state.toplevel_icon.unwatch_icon(&icon.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &XdgToplevelIconV1,
        _data: &XdgToplevelIconUserData,
    ) {
        state.toplevel_icon.unwatch_icon(&resource.id());
    }
}
