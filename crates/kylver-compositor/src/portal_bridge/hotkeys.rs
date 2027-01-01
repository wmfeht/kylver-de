// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_protocol::{
    ipc::AppHotkeySource,
    wayland::{
        pack_u64,
        server::{
            kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
            kylver_portal_hotkey_session_v1::{
                self, DenyReason as PortalDenyReason, KylverPortalHotkeySessionV1,
            },
        },
    },
};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, New, Resource,
    backend::{ClientId, ObjectId},
};
use tracing::debug;

use crate::{
    hotkeys::{
        HotkeyDenyReason, HotkeyId, RegisterHotkeyRequest, parse_trigger_string_with_mod_mode,
    },
    state::KylverState,
};

pub const MAX_PORTAL_HOTKEY_SESSIONS: usize = 64;
pub const MAX_PORTAL_SHORTCUTS_PER_SESSION: usize = 64;
pub const MAX_PORTAL_SHORTCUT_ID_BYTES: usize = 128;
pub const MAX_PORTAL_SHORTCUT_DESC_BYTES: usize = 256;

#[derive(Debug)]
struct PortalHotkeySessionRecord {
    resource: KylverPortalHotkeySessionV1,
    app_id: String,
    bindings: HashMap<String, HotkeyId>,
}

#[derive(Debug, Default)]
pub(crate) struct PortalHotkeySessions {
    sessions: HashMap<ObjectId, PortalHotkeySessionRecord>,
    by_engine_id: HashMap<HotkeyId, (ObjectId, String)>,
}

impl PortalHotkeySessions {
    pub(crate) fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub(crate) fn prune_dead(&mut self) -> Vec<HotkeyId> {
        let mut dead_ids = Vec::new();
        self.sessions.retain(|_, record| {
            if record.resource.is_alive() {
                true
            } else {
                dead_ids.extend(record.bindings.values().copied());
                false
            }
        });
        for id in &dead_ids {
            self.by_engine_id.remove(id);
        }
        dead_ids
    }

    pub(crate) fn emit_activated(&self, id: HotkeyId, timestamp_ms: u64, token: String) {
        let Some((session_id, shortcut_id)) = self.by_engine_id.get(&id) else {
            return;
        };
        if let Some(session) = self.sessions.get(session_id)
            && session.resource.is_alive()
        {
            let (lo, hi) = pack_u64(timestamp_ms);
            session
                .resource
                .activated(shortcut_id.clone(), lo, hi, token);
        }
    }

    pub(crate) fn emit_deactivated(&self, id: HotkeyId, timestamp_ms: u64) {
        let Some((session_id, shortcut_id)) = self.by_engine_id.get(&id) else {
            return;
        };
        if let Some(session) = self.sessions.get(session_id)
            && session.resource.is_alive()
        {
            let (lo, hi) = pack_u64(timestamp_ms);
            session.resource.deactivated(shortcut_id.clone(), lo, hi);
        }
    }

    pub(crate) fn emit_revoked(&mut self, id: HotkeyId, reason: HotkeyDenyReason, message: String) {
        let Some((session_id, shortcut_id)) = self.by_engine_id.remove(&id) else {
            return;
        };
        if let Some(session) = self.sessions.get_mut(&session_id) {
            let _ = session.bindings.remove(&shortcut_id);
            if session.resource.is_alive() {
                session
                    .resource
                    .revoked(shortcut_id, reason.to_portal_wire(), message);
            }
        }
    }
}

fn clean_shortcut_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_PORTAL_SHORTCUT_ID_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn truncate_clean(raw: &str, max_bytes: usize) -> String {
    let cleaned: String = raw.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].to_owned()
}

pub(super) fn handle_create_hotkey_session(
    state: &mut KylverState,
    client: &Client,
    _manager: &KylverPortalBridgeManagerV1,
    id: New<KylverPortalHotkeySessionV1>,
    app_id: String,
    data_init: &mut DataInit<'_, KylverState>,
) {
    let dead_ids = state.portal_bridge.hotkey_sessions.prune_dead();
    for dead in dead_ids {
        let _ = state.hotkeys.unregister(dead);
    }
    if state.portal_bridge.hotkey_sessions.session_count() >= MAX_PORTAL_HOTKEY_SESSIONS {
        let _ = data_init.init(id, ());
        debug!(
            client_id = ?client.id(),
            "rejected kylver_portal_hotkey_session_v1 non-fatally at session limit"
        );
        return;
    }
    let resource = data_init.init(id, ());
    let session_id = resource.id();
    let clean_app = truncate_clean(&app_id, MAX_PORTAL_SHORTCUT_DESC_BYTES);
    debug!(
        client_id = ?client.id(),
        app_id = %clean_app,
        "created kylver_portal_hotkey_session_v1"
    );
    state.portal_bridge.hotkey_sessions.sessions.insert(
        session_id,
        PortalHotkeySessionRecord {
            resource,
            app_id: clean_app,
            bindings: HashMap::new(),
        },
    );
}

fn unbind_shortcut_in_session(
    state: &mut KylverState,
    session_obj_id: &ObjectId,
    shortcut_id: &str,
) -> bool {
    let Some(engine_id) = state
        .portal_bridge
        .hotkey_sessions
        .sessions
        .get_mut(session_obj_id)
        .and_then(|sess| sess.bindings.remove(shortcut_id))
    else {
        return false;
    };
    state
        .portal_bridge
        .hotkey_sessions
        .by_engine_id
        .remove(&engine_id);
    let _ = state.hotkeys.unregister(engine_id);
    true
}

fn clear_session_shortcuts(state: &mut KylverState, session_obj_id: &ObjectId) -> bool {
    let Some(engine_ids): Option<Vec<HotkeyId>> = state
        .portal_bridge
        .hotkey_sessions
        .sessions
        .get_mut(session_obj_id)
        .map(|sess| sess.bindings.drain().map(|(_, id)| id).collect())
    else {
        return false;
    };
    let had_any = !engine_ids.is_empty();
    for engine_id in engine_ids {
        state
            .portal_bridge
            .hotkey_sessions
            .by_engine_id
            .remove(&engine_id);
        let _ = state.hotkeys.unregister(engine_id);
    }
    had_any
}

fn remove_portal_hotkey_session(state: &mut KylverState, session_obj_id: &ObjectId) {
    let had_any = clear_session_shortcuts(state, session_obj_id);
    let _ = state
        .portal_bridge
        .hotkey_sessions
        .sessions
        .remove(session_obj_id);
    if had_any {
        state.push_shell_state_snapshot();
    }
}

fn handle_bind_shortcut(
    state: &mut KylverState,
    resource: &KylverPortalHotkeySessionV1,
    raw_shortcut_id: String,
    raw_description: String,
    raw_trigger: String,
) {
    let Some(shortcut_id) = clean_shortcut_id(&raw_shortcut_id) else {
        resource.bind_failed(
            raw_shortcut_id,
            PortalDenyReason::InvalidTrigger,
            "shortcut_id must be non-empty, <= 128 bytes, and contain no control characters"
                .to_owned(),
        );
        return;
    };
    let session_obj_id = resource.id();
    let trimmed_trigger = raw_trigger.trim();
    if trimmed_trigger.is_empty() {
        let removed = unbind_shortcut_in_session(state, &session_obj_id, &shortcut_id);
        resource.bound(shortcut_id, String::new());
        if removed {
            state.push_shell_state_snapshot();
        }
        return;
    }

    let Some((existing_id, app_id, current_count)) = state
        .portal_bridge
        .hotkey_sessions
        .sessions
        .get(&session_obj_id)
        .map(|sess| {
            (
                sess.bindings.get(&shortcut_id).copied(),
                sess.app_id.clone(),
                sess.bindings.len(),
            )
        })
    else {
        resource.bind_failed(
            shortcut_id,
            PortalDenyReason::LimitExceeded,
            "maximum active portal hotkey sessions reached".to_owned(),
        );
        return;
    };

    if existing_id.is_none() && current_count >= MAX_PORTAL_SHORTCUTS_PER_SESSION {
        resource.bind_failed(
            shortcut_id,
            PortalDenyReason::LimitExceeded,
            "maximum shortcuts per portal session reached".to_owned(),
        );
        return;
    }

    let trigger = match parse_trigger_string_with_mod_mode(trimmed_trigger, state.nested_alt_mod) {
        Ok(parsed) => parsed,
        Err(err) => {
            if unbind_shortcut_in_session(state, &session_obj_id, &shortcut_id) {
                state.push_shell_state_snapshot();
            }
            resource.bind_failed(shortcut_id, PortalDenyReason::InvalidTrigger, err);
            return;
        }
    };

    let description = truncate_clean(&raw_description, MAX_PORTAL_SHORTCUT_DESC_BYTES);
    let req = RegisterHotkeyRequest {
        id: existing_id,
        source: AppHotkeySource::Portal,
        app_id,
        shortcut_id: shortcut_id.clone(),
        description,
        trigger,
    };
    let now_ms = state.elapsed_ms();
    match state.register_app_hotkey(req, now_ms) {
        Ok((engine_id, canonical, release_actions)) => {
            state.dispatch_hotkey_actions(release_actions);
            if let Some(prev) = existing_id
                && prev != engine_id
            {
                state
                    .portal_bridge
                    .hotkey_sessions
                    .by_engine_id
                    .remove(&prev);
            }
            if let Some(sess) = state
                .portal_bridge
                .hotkey_sessions
                .sessions
                .get_mut(&session_obj_id)
            {
                sess.bindings.insert(shortcut_id.clone(), engine_id);
            }
            state
                .portal_bridge
                .hotkey_sessions
                .by_engine_id
                .insert(engine_id, (session_obj_id, shortcut_id.clone()));
            resource.bound(shortcut_id, canonical);
            state.push_shell_state_snapshot();
        }
        Err((reason, message, release_actions)) => {
            state.dispatch_hotkey_actions(release_actions);
            if let Some(prev) = existing_id {
                state
                    .portal_bridge
                    .hotkey_sessions
                    .by_engine_id
                    .remove(&prev);
                let _ = state.hotkeys.unregister(prev);
                if let Some(sess) = state
                    .portal_bridge
                    .hotkey_sessions
                    .sessions
                    .get_mut(&session_obj_id)
                {
                    let _ = sess.bindings.remove(&shortcut_id);
                }
            }
            resource.bind_failed(shortcut_id, reason.to_portal_wire(), message);
            state.push_shell_state_snapshot();
        }
    }
}

impl Dispatch<KylverPortalHotkeySessionV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverPortalHotkeySessionV1,
        request: kylver_portal_hotkey_session_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_portal_hotkey_session_v1::Request::BindShortcut {
                shortcut_id,
                description,
                trigger,
            } => {
                handle_bind_shortcut(state, resource, shortcut_id, description, trigger);
            }
            kylver_portal_hotkey_session_v1::Request::UnbindShortcut { shortcut_id } => {
                if unbind_shortcut_in_session(state, &resource.id(), &shortcut_id) {
                    state.push_shell_state_snapshot();
                }
            }
            kylver_portal_hotkey_session_v1::Request::ClearShortcuts => {
                if clear_session_shortcuts(state, &resource.id()) {
                    state.push_shell_state_snapshot();
                }
            }
            kylver_portal_hotkey_session_v1::Request::Destroy => {
                remove_portal_hotkey_session(state, &resource.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &KylverPortalHotkeySessionV1,
        _data: &(),
    ) {
        remove_portal_hotkey_session(state, &resource.id());
    }
}
