// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};

use kylver_core::WindowId;
use smithay::{
    reexports::{
        wayland_protocols::xdg::toplevel_tag::v1::server::xdg_toplevel_tag_manager_v1::{
            self, XdgToplevelTagManagerV1,
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::GlobalId, protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::with_states,
};

use crate::state::KylverState;

pub const MAX_TOPLEVEL_TAG_BYTES: usize = 256;
pub const MAX_TOPLEVEL_DESCRIPTION_BYTES: usize = 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToplevelTagRecord {
    pub tag: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TagUpdate {
    pub tag_changed: bool,
    pub description_changed: bool,
}

#[derive(Debug, Default)]
pub struct XdgToplevelTagSurfaceData(Mutex<ToplevelTagRecord>);

impl XdgToplevelTagSurfaceData {
    fn lock_record(&self) -> std::sync::MutexGuard<'_, ToplevelTagRecord> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
pub struct ToplevelTagState {
    global: GlobalId,
    windows: HashMap<WindowId, ToplevelTagRecord>,
}

impl ToplevelTagState {
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        // Standard Wayland protocol: exposed to all clients including sandboxes.
        // Handled directly instead of Smithay 0.7's `xdg_toplevel_tag` delegate
        // because `SetToplevelDescription` overwrites `tag` instead of `description`.
        let global = display.create_global::<KylverState, XdgToplevelTagManagerV1, ()>(1, ());
        Self {
            global,
            windows: HashMap::new(),
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    pub fn set_window_record(&mut self, id: WindowId, record: ToplevelTagRecord) -> TagUpdate {
        let prev = self.windows.get(&id);
        let tag_changed = prev.and_then(|r| r.tag.as_deref()) != record.tag.as_deref();
        let description_changed =
            prev.and_then(|r| r.description.as_deref()) != record.description.as_deref();
        if record.tag.is_none() && record.description.is_none() {
            self.windows.remove(&id);
        } else {
            self.windows.insert(id, record);
        }
        TagUpdate {
            tag_changed,
            description_changed,
        }
    }

    #[must_use]
    pub fn window_tag(&self, id: WindowId) -> &str {
        self.windows
            .get(&id)
            .and_then(|r| r.tag.as_deref())
            .unwrap_or("")
    }

    #[must_use]
    pub fn window_metadata(&self, id: WindowId) -> (Option<String>, Option<String>) {
        self.windows
            .get(&id)
            .map_or((None, None), |r| (r.tag.clone(), r.description.clone()))
    }

    pub fn remove_window(&mut self, id: WindowId) {
        self.windows.remove(&id);
    }
}

const fn is_disallowed_metadata_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn sanitize_bounded_text(raw: &str, max_bytes: usize) -> Option<String> {
    if raw.is_empty() || raw.len() > max_bytes || raw.chars().any(is_disallowed_metadata_char) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_owned())
}

#[must_use]
pub fn sanitize_toplevel_tag(raw: &str) -> Option<String> {
    sanitize_bounded_text(raw, MAX_TOPLEVEL_TAG_BYTES)
}

#[must_use]
pub fn sanitize_toplevel_description(raw: &str) -> Option<String> {
    sanitize_bounded_text(raw, MAX_TOPLEVEL_DESCRIPTION_BYTES)
}

#[must_use]
pub fn surface_toplevel_record(surface: &WlSurface) -> ToplevelTagRecord {
    with_states(surface, |states| {
        states
            .data_map
            .get::<XdgToplevelTagSurfaceData>()
            .map(|data| data.lock_record().clone())
            .unwrap_or_default()
    })
}

#[must_use]
pub fn surface_toplevel_tag(surface: &WlSurface) -> Option<String> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<XdgToplevelTagSurfaceData>()
            .and_then(|data| data.lock_record().tag.clone())
    })
}

pub fn clear_surface_toplevel_tag(surface: &WlSurface) {
    with_states(surface, |states| {
        if let Some(data) = states.data_map.get::<XdgToplevelTagSurfaceData>() {
            *data.lock_record() = ToplevelTagRecord::default();
        }
    });
}

fn set_surface_tag(surface: &WlSurface, tag: Option<String>) {
    with_states(surface, |states| {
        let data = states
            .data_map
            .get_or_insert_threadsafe(XdgToplevelTagSurfaceData::default);
        data.lock_record().tag = tag;
    });
}

fn set_surface_description(surface: &WlSurface, description: Option<String>) {
    with_states(surface, |states| {
        let data = states
            .data_map
            .get_or_insert_threadsafe(XdgToplevelTagSurfaceData::default);
        data.lock_record().description = description;
    });
}

impl KylverState {
    pub(crate) fn sync_window_toplevel_tag(
        &mut self,
        id: WindowId,
        surface: &WlSurface,
    ) -> TagUpdate {
        let record = surface_toplevel_record(surface);
        self.toplevel_tag.set_window_record(id, record)
    }

    pub(crate) fn handle_toplevel_tag_changed(&mut self, surface: &WlSurface) {
        let Some(&win_id) = self.surface_to_window.get(&surface.id()) else {
            return;
        };
        let update = self.sync_window_toplevel_tag(win_id, surface);
        if update.tag_changed {
            let _ = self.reevaluate_placement_for_tag(win_id);
            self.decorations_dirty = true;
            self.needs_redraw = true;
            self.push_shell_state_snapshot();
        } else if update.description_changed {
            self.push_shell_state_snapshot();
        }
    }
}

impl GlobalDispatch<XdgToplevelTagManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelTagManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgToplevelTagManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &XdgToplevelTagManagerV1,
        request: xdg_toplevel_tag_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_tag_manager_v1::Request::SetToplevelTag { toplevel, tag } => {
                let Some(toplevel_surface) = state.xdg_shell_state.get_toplevel(&toplevel) else {
                    return;
                };
                let wl_surface = toplevel_surface.wl_surface();
                if !wl_surface.is_alive() {
                    return;
                }
                set_surface_tag(wl_surface, sanitize_toplevel_tag(&tag));
                state.handle_toplevel_tag_changed(wl_surface);
            }
            xdg_toplevel_tag_manager_v1::Request::SetToplevelDescription {
                toplevel,
                description,
            } => {
                let Some(toplevel_surface) = state.xdg_shell_state.get_toplevel(&toplevel) else {
                    return;
                };
                let wl_surface = toplevel_surface.wl_surface();
                if !wl_surface.is_alive() {
                    return;
                }
                set_surface_description(wl_surface, sanitize_toplevel_description(&description));
                state.handle_toplevel_tag_changed(wl_surface);
            }
            xdg_toplevel_tag_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}
