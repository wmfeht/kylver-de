// SPDX-License-Identifier: MIT

use std::{collections::HashMap, time::Instant};

use kylver_protocol::wayland::server::{
    kylver_portal_bridge_manager_v1::{self, InhibitFlag, KylverPortalBridgeManagerV1},
    kylver_portal_inhibit_v1::{self, KylverPortalInhibitV1},
    kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1, SessionState},
};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, ObjectId},
};
use tracing::debug;

use crate::{
    idle::PortalInhibitorEntry, security_context::can_view_trusted_portal, state::KylverState,
};

mod hotkeys;
mod input_capture;
mod wallpaper;
pub use hotkeys::{
    MAX_PORTAL_HOTKEY_SESSIONS, MAX_PORTAL_SHORTCUT_DESC_BYTES, MAX_PORTAL_SHORTCUT_ID_BYTES,
    MAX_PORTAL_SHORTCUTS_PER_SESSION,
};
pub use input_capture::{
    MAX_PORTAL_INPUT_CAPTURE_APP_ID_BYTES, MAX_PORTAL_INPUT_CAPTURE_BARRIERS,
    MAX_PORTAL_INPUT_CAPTURE_SESSIONS,
};
pub use wallpaper::{
    MAX_CONCURRENT_WALLPAPER_REQUESTS, MAX_PORTAL_WALLPAPER_ALLOC_BYTES, MAX_PORTAL_WALLPAPER_DIM,
    MAX_PORTAL_WALLPAPER_FILE_BYTES, MAX_PORTAL_WALLPAPER_PATH_BYTES, PortalWallpaperTarget,
};

pub const PORTAL_BRIDGE_VERSION: u32 = 4;

pub const MAX_PORTAL_INHIBIT_HANDLES: usize = 256;

pub const MAX_PORTAL_SESSION_MONITORS: usize = 64;

pub const MAX_PORTAL_INHIBIT_TEXT_BYTES: usize = 256;

const VALID_INHIBIT_FLAG_BITS: u32 = InhibitFlag::Logout as u32
    | InhibitFlag::UserSwitch as u32
    | InhibitFlag::Suspend as u32
    | InhibitFlag::Idle as u32;

#[derive(Debug, Clone)]
struct PortalSessionMonitorRecord {
    resource: KylverPortalSessionMonitorV1,
    responded_query_end: bool,
}

#[derive(Debug)]
pub struct PortalBridgeState {
    session_state: SessionState,
    screensaver_active: bool,
    monitors: HashMap<ObjectId, PortalSessionMonitorRecord>,
    lockscreen_wallpaper_override: Option<String>,
    pub(crate) hotkey_sessions: hotkeys::PortalHotkeySessions,
    pub(crate) input_capture: input_capture::PortalInputCaptureSessions,
    pub(crate) wallpaper_jobs: wallpaper::PortalWallpaperJobs,
}

impl Default for PortalBridgeState {
    fn default() -> Self {
        Self::new()
    }
}

impl PortalBridgeState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            session_state: SessionState::Running,
            screensaver_active: false,
            monitors: HashMap::new(),
            lockscreen_wallpaper_override: None,
            hotkey_sessions: hotkeys::PortalHotkeySessions::default(),
            input_capture: input_capture::PortalInputCaptureSessions::default(),
            wallpaper_jobs: wallpaper::PortalWallpaperJobs::default(),
        }
    }

    #[must_use]
    pub fn hotkey_session_count(&self) -> usize {
        self.hotkey_sessions.session_count()
    }

    #[must_use]
    pub fn input_capture_session_count(&self) -> usize {
        self.input_capture.session_count()
    }

    #[must_use]
    pub fn input_capture_zone_set(&self) -> u32 {
        self.input_capture.zone_set()
    }

    pub(crate) fn emit_hotkey_activated(
        &self,
        id: crate::hotkeys::HotkeyId,
        timestamp_ms: u64,
        token: String,
    ) {
        self.hotkey_sessions.emit_activated(id, timestamp_ms, token);
    }

    pub(crate) fn emit_hotkey_deactivated(&self, id: crate::hotkeys::HotkeyId, timestamp_ms: u64) {
        self.hotkey_sessions.emit_deactivated(id, timestamp_ms);
    }

    pub(crate) fn emit_hotkey_revoked(
        &mut self,
        id: crate::hotkeys::HotkeyId,
        reason: crate::hotkeys::HotkeyDenyReason,
        message: String,
    ) {
        self.hotkey_sessions.emit_revoked(id, reason, message);
    }

    #[must_use]
    pub fn lockscreen_wallpaper_override(&self) -> Option<&str> {
        self.lockscreen_wallpaper_override.as_deref()
    }

    pub(crate) fn set_lockscreen_wallpaper_override(&mut self, path: Option<String>) {
        self.lockscreen_wallpaper_override = path;
    }

    #[must_use]
    pub const fn session_state(&self) -> SessionState {
        self.session_state
    }

    #[must_use]
    pub const fn screensaver_active(&self) -> bool {
        self.screensaver_active
    }

    #[must_use]
    pub fn monitor_count(&self) -> usize {
        self.monitors.len()
    }

    #[must_use]
    pub fn all_monitors_responded_query_end(&self) -> bool {
        self.monitors
            .values()
            .filter(|record| record.resource.is_alive())
            .all(|record| record.responded_query_end)
    }

    pub fn prune_dead_monitors(&mut self) -> usize {
        let before = self.monitors.len();
        self.monitors.retain(|_, record| record.resource.is_alive());
        before.saturating_sub(self.monitors.len())
    }

    pub fn set_session_state(&mut self, next: SessionState) -> bool {
        let _ = self.prune_dead_monitors();
        if self.session_state == next {
            return false;
        }
        self.session_state = next;
        let reset_ack = next == SessionState::QueryEnd;
        for record in self.monitors.values_mut() {
            if reset_ack {
                record.responded_query_end = false;
            }
            if record.resource.is_alive() {
                record.resource.state_changed(next);
            }
        }
        true
    }

    pub fn set_screensaver_active(&mut self, active: bool) -> bool {
        let _ = self.prune_dead_monitors();
        if self.screensaver_active == active {
            return false;
        }
        self.screensaver_active = active;
        let wire_active = u32::from(active);
        for record in self.monitors.values() {
            if record.resource.is_alive() {
                record.resource.screensaver_active_changed(wire_active);
            }
        }
        true
    }

    fn insert_monitor(&mut self, id: ObjectId, resource: KylverPortalSessionMonitorV1) {
        resource.state_changed(self.session_state);
        resource.screensaver_active_changed(u32::from(self.screensaver_active));
        self.monitors.insert(
            id,
            PortalSessionMonitorRecord {
                resource,
                responded_query_end: false,
            },
        );
    }

    fn remove_monitor(&mut self, id: &ObjectId) -> bool {
        self.monitors.remove(id).is_some()
    }

    fn record_query_end_response(&mut self, id: &ObjectId) {
        if let Some(record) = self.monitors.get_mut(id) {
            record.responded_query_end = true;
        }
    }
}

pub fn register_portal_bridge_global(display_handle: &DisplayHandle) {
    let _ = display_handle
        .create_global::<KylverState, KylverPortalBridgeManagerV1, ()>(PORTAL_BRIDGE_VERSION, ());
}

fn validate_inhibit_flags(bits: u32) -> Option<u32> {
    if bits == 0 || (bits & !VALID_INHIBIT_FLAG_BITS) != 0 {
        None
    } else {
        Some(bits)
    }
}

fn truncate_utf8(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_owned()
}

struct CreateInhibitRequest {
    app_id: String,
    reason: String,
    flags: u32,
}

fn handle_create_inhibit(
    state: &mut KylverState,
    client: &Client,
    resource: &KylverPortalBridgeManagerV1,
    id: New<KylverPortalInhibitV1>,
    req: CreateInhibitRequest,
    data_init: &mut DataInit<'_, KylverState>,
) {
    let _ = state.idle_tracker.prune_dead_inhibitors();
    let Some(flags) = validate_inhibit_flags(req.flags) else {
        let _ = data_init.init(id, ());
        resource.post_error(
            kylver_portal_bridge_manager_v1::Error::InvalidFlags,
            "inhibit flags must be non-empty and contain only known InhibitFlag bits",
        );
        return;
    };
    if state.idle_tracker.portal_inhibitor_count() >= MAX_PORTAL_INHIBIT_HANDLES {
        let _ = data_init.init(id, ());
        resource.post_error(
            kylver_portal_bridge_manager_v1::Error::LimitExceeded,
            "maximum active kylver_portal_inhibit_v1 handles reached",
        );
        return;
    }
    let handle_resource = data_init.init(id, ());
    let handle_id = handle_resource.id();
    let app_id = truncate_utf8(&req.app_id, MAX_PORTAL_INHIBIT_TEXT_BYTES);
    let reason = truncate_utf8(&req.reason, MAX_PORTAL_INHIBIT_TEXT_BYTES);
    debug!(
        client_id = ?client.id(),
        app_id = %app_id,
        flags,
        "registered kylver_portal_inhibit_v1 handle"
    );
    state.idle_tracker.add_portal_inhibitor(
        handle_id,
        PortalInhibitorEntry {
            resource: handle_resource,
            app_id,
            reason,
            flags,
        },
    );
    state.recompute_idle_inhibition(Instant::now());
}

fn handle_create_session_monitor(
    state: &mut KylverState,
    client: &Client,
    resource: &KylverPortalBridgeManagerV1,
    id: New<KylverPortalSessionMonitorV1>,
    data_init: &mut DataInit<'_, KylverState>,
) {
    let _ = state.portal_bridge.prune_dead_monitors();
    if state.portal_bridge.monitor_count() >= MAX_PORTAL_SESSION_MONITORS {
        let _ = data_init.init(id, ());
        resource.post_error(
            kylver_portal_bridge_manager_v1::Error::LimitExceeded,
            "maximum active kylver_portal_session_monitor_v1 objects reached",
        );
        return;
    }
    let monitor_resource = data_init.init(id, ());
    let monitor_id = monitor_resource.id();
    debug!(
        client_id = ?client.id(),
        "registered kylver_portal_session_monitor_v1"
    );
    state
        .portal_bridge
        .insert_monitor(monitor_id, monitor_resource);
}

impl KylverState {
    pub fn begin_portal_query_end(&mut self) -> bool {
        self.portal_bridge.set_session_state(SessionState::QueryEnd)
    }

    pub fn cancel_portal_query_end(&mut self) -> bool {
        if self.portal_bridge.session_state() == SessionState::QueryEnd {
            self.portal_bridge.set_session_state(SessionState::Running)
        } else {
            false
        }
    }

    pub fn notify_portal_session_ending(&mut self) -> bool {
        self.portal_bridge.set_session_state(SessionState::Ending)
    }

    pub(crate) fn sync_portal_screensaver_state(&mut self) {
        let _ = self
            .portal_bridge
            .set_screensaver_active(self.core.is_locked());
    }

    pub fn poll_portal_wallpaper_requests(&mut self) -> bool {
        wallpaper::poll_completed_wallpaper_jobs(self)
    }

    #[cfg(test)]
    pub(crate) fn has_pending_portal_wallpaper_jobs(&self) -> bool {
        self.portal_bridge.wallpaper_jobs.has_in_flight()
    }
}

impl GlobalDispatch<KylverPortalBridgeManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        client: &Client,
        resource: New<KylverPortalBridgeManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
        debug!(
            client_id = ?client.id(),
            "client bound kylver_portal_bridge_manager_v1"
        );
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view_trusted_portal(&client)
    }
}

impl Dispatch<KylverPortalBridgeManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &KylverPortalBridgeManagerV1,
        request: kylver_portal_bridge_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_portal_bridge_manager_v1::Request::CreateInhibitHandle {
                id,
                app_id,
                reason,
                flags,
            } => {
                handle_create_inhibit(
                    state,
                    client,
                    resource,
                    id,
                    CreateInhibitRequest {
                        app_id,
                        reason,
                        flags,
                    },
                    data_init,
                );
            }
            kylver_portal_bridge_manager_v1::Request::CreateSessionMonitor { id } => {
                handle_create_session_monitor(state, client, resource, id, data_init);
            }
            kylver_portal_bridge_manager_v1::Request::SetWallpaper {
                id,
                app_id,
                path,
                target,
            } => {
                wallpaper::handle_set_wallpaper(
                    state,
                    client,
                    id,
                    wallpaper::SetWallpaperArgs {
                        app_id,
                        path,
                        target,
                    },
                    data_init,
                );
            }
            kylver_portal_bridge_manager_v1::Request::CreateHotkeySession { id, app_id } => {
                hotkeys::handle_create_hotkey_session(
                    state, client, resource, id, app_id, data_init,
                );
            }
            kylver_portal_bridge_manager_v1::Request::CreateInputCaptureSession {
                id,
                app_id,
                capabilities,
            } => {
                input_capture::handle_create_input_capture_session(
                    state,
                    client,
                    resource,
                    id,
                    app_id,
                    capabilities,
                    data_init,
                );
            }
            kylver_portal_bridge_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<KylverPortalInhibitV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverPortalInhibitV1,
        request: kylver_portal_inhibit_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, kylver_portal_inhibit_v1::Request::Destroy)
            && state.idle_tracker.remove_portal_inhibitor(&resource.id())
        {
            state.recompute_idle_inhibition(Instant::now());
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &KylverPortalInhibitV1,
        _data: &(),
    ) {
        if state.idle_tracker.remove_portal_inhibitor(&resource.id()) {
            state.recompute_idle_inhibition(Instant::now());
        }
    }
}

impl Dispatch<KylverPortalSessionMonitorV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverPortalSessionMonitorV1,
        request: kylver_portal_session_monitor_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_portal_session_monitor_v1::Request::QueryEndResponse => {
                state
                    .portal_bridge
                    .record_query_end_response(&resource.id());
            }
            kylver_portal_session_monitor_v1::Request::Destroy => {
                let _ = state.portal_bridge.remove_monitor(&resource.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &KylverPortalSessionMonitorV1,
        _data: &(),
    ) {
        let _ = state.portal_bridge.remove_monitor(&resource.id());
    }
}

#[cfg(test)]
mod input_capture_tests;
#[cfg(test)]
mod tests;
