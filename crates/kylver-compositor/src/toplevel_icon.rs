// SPDX-License-Identifier: MIT

mod builder;
mod cache;
mod decode;
#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use kylver_core::WindowId;
use smithay::{
    reexports::{
        wayland_protocols::xdg::{
            shell::server::xdg_toplevel::XdgToplevel,
            toplevel_icon::v1::server::{
                xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
                xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::{ClientId, GlobalId, ObjectId},
            protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
        },
    },
    wayland::{
        compositor::{Cacheable, with_states},
        shm::ShmBufferUserData,
    },
};

pub use self::{
    builder::{
        MAX_ICON_BUFFERS, MAX_ICON_TOTAL_BYTES, MAX_ICONS_PER_CLIENT, MAX_PENDING_BYTES_PER_CLIENT,
        ResolvedToplevelIcon, XdgToplevelIconUserData,
    },
    cache::{MAX_ICON_NAME_BYTES, sanitize_icon_name},
    decode::{
        DecodedIconBuffer, MAX_ICON_SCALE, MAX_STORED_ICON_DIMENSION, MAX_TOPLEVEL_ICON_DIMENSION,
    },
};

use self::{
    cache::{CachedPngRef, PngCache, PngSpec},
    decode::{CopyIconError, copy_shm_icon_rgba},
};
use crate::state::KylverState;

pub const PREFERRED_ICON_SIZES: &[i32] = &[16, 24, 32, 48, 64];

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
struct WindowIconRecord {
    icon_name: Option<String>,
    icon_path: Option<String>,
    content_hash: Option<u64>,
    png_ref: Option<CachedPngRef>,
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
    windows: HashMap<WindowId, WindowIconRecord>,
    png_cache: PngCache,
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
            windows: HashMap::new(),
            png_cache: PngCache::new(),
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
            && let Some(themed) = self.png_cache.resolve_named_icon_png(&name)
        {
            return Some(themed);
        }
        fallback_path
    }

    #[must_use]
    pub fn cached_file_count(&self) -> usize {
        self.png_cache.cached_file_count()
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
        let (png_ref, icon_path) = self.acquire_icon_png(id, &icon);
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
            self.png_cache.release_png_ref(prev.png_ref);
        }
        true
    }

    fn acquire_icon_png(
        &mut self,
        id: WindowId,
        icon: &ResolvedToplevelIcon,
    ) -> (Option<CachedPngRef>, Option<String>) {
        let (Some((width, height, rgba)), Some(hash)) = (&icon.best_rgba, icon.png_hash) else {
            return (None, None);
        };
        let spec = PngSpec {
            window_id: id,
            hash,
            width: *width,
            height: *height,
            rgba,
        };
        match self.png_cache.acquire_png_file(&spec) {
            Some((file_ref, path)) => (Some(file_ref), Some(path)),
            None => (None, None),
        }
    }

    pub fn remove_window(&mut self, id: WindowId) -> bool {
        let Some(prev) = self.windows.remove(&id) else {
            return false;
        };
        self.png_cache.release_png_ref(prev.png_ref);
        true
    }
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

fn handle_icon_set_name(icon: &XdgToplevelIconV1, data: &XdgToplevelIconUserData, icon_name: &str) {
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
    data.set_icon_name(sanitize_icon_name(icon_name));
}

fn validate_add_buffer_preconditions(
    icon: &XdgToplevelIconV1,
    data: &XdgToplevelIconUserData,
    buffer: &WlBuffer,
) -> bool {
    if data.is_over_quota() {
        icon.post_error(
            xdg_toplevel_icon_v1::Error::InvalidBuffer,
            "client exceeded maximum number of live toplevel icon objects",
        );
        return false;
    }
    if data.is_immutable() {
        icon.post_error(
            xdg_toplevel_icon_v1::Error::Immutable,
            "request made after the icon was assigned to a toplevel via set_icon",
        );
        return false;
    }
    if buffer.data::<ShmBufferUserData>().is_none() {
        icon.post_error(
            xdg_toplevel_icon_v1::Error::InvalidBuffer,
            "the wl_buffer must be backed by wl_shm",
        );
        return false;
    }
    true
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

    fn handle_set_toplevel_icon(
        &mut self,
        toplevel: &XdgToplevel,
        icon: Option<&XdgToplevelIconV1>,
    ) {
        let Some(toplevel_surface) = self.xdg_shell_state.get_toplevel(toplevel) else {
            return;
        };
        let resolved = icon.and_then(|icon_res| {
            icon_res
                .data::<XdgToplevelIconUserData>()
                .and_then(|data| data.freeze(&mut self.toplevel_icon))
        });
        with_states(toplevel_surface.wl_surface(), |states| {
            let mut cached = states.cached_state.get::<ToplevelIconCachedState>();
            let pending = cached.pending();
            pending.icon = resolved;
            pending.explicit_update = true;
        });
    }

    fn handle_icon_add_buffer(
        &mut self,
        icon: &XdgToplevelIconV1,
        data: &XdgToplevelIconUserData,
        (buffer, scale): (&WlBuffer, i32),
    ) {
        if !validate_add_buffer_preconditions(icon, data, buffer) {
            return;
        }
        let decoded = match copy_shm_icon_rgba(buffer, scale) {
            Ok(decoded) => decoded,
            // Smithay already posted wl_shm::Error::InvalidFd on BadMap; avoid a conflicting error.
            Err(CopyIconError::BadMap) => return,
            Err(CopyIconError::Protocol(msg)) => {
                icon.post_error(xdg_toplevel_icon_v1::Error::InvalidBuffer, msg);
                return;
            }
        };
        let new_buf_id = buffer.id();
        match data.insert_buffer(new_buf_id.clone(), decoded, &mut self.toplevel_icon) {
            Ok(old_buf_id) => {
                self.toplevel_icon.watch_buffer(new_buf_id, icon);
                if let Some(old_id) = old_buf_id {
                    self.toplevel_icon.unwatch_buffer(&old_id, &icon.id());
                }
            }
            Err(msg) => {
                icon.post_error(xdg_toplevel_icon_v1::Error::InvalidBuffer, msg);
            }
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
                state.handle_set_toplevel_icon(&toplevel, icon.as_ref());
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
                handle_icon_set_name(icon, data, &icon_name);
            }
            xdg_toplevel_icon_v1::Request::AddBuffer { buffer, scale } => {
                state.handle_icon_add_buffer(icon, data, (&buffer, scale));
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
