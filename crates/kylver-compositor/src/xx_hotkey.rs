// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_protocol::{
    ipc::AppHotkeySource,
    wayland::server::{
        xx_hotkey_manager_v1::{self, Error as ManagerError, XxHotkeyManagerV1},
        xx_hotkey_v1::{self, XxHotkeyV1},
    },
};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, ObjectId},
};
use tracing::debug;

use crate::{
    hotkeys::{HotkeyDenyReason, HotkeyId, HotkeyModifiers, HotkeyTrigger, RegisterHotkeyRequest},
    security_context::can_view_privileged_desktop,
    state::KylverState,
};

pub const XX_HOTKEY_VERSION: u32 = 1;
pub const MAX_XX_HOTKEYS_TOTAL: usize = 256;
pub const MAX_XX_HOTKEYS_PER_CLIENT: usize = 64;
pub const MAX_XX_HOTKEY_TEXT_BYTES: usize = 256;

#[derive(Debug)]
struct XxHotkeyRecord {
    client_id: ClientId,
    resource: XxHotkeyV1,
    app_id: String,
    description: String,
    engine_id: Option<HotkeyId>,
}

#[derive(Debug, Default)]
pub struct XxHotkeyState {
    manager_app_ids: HashMap<ObjectId, String>,
    hotkeys: HashMap<ObjectId, XxHotkeyRecord>,
    by_engine_id: HashMap<HotkeyId, ObjectId>,
}

impl XxHotkeyState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn active_count(&self) -> usize {
        self.hotkeys.len()
    }

    #[must_use]
    pub fn bound_count(&self) -> usize {
        self.by_engine_id.len()
    }

    fn client_hotkey_count(&self, client_id: &ClientId) -> usize {
        self.hotkeys
            .values()
            .filter(|rec| &rec.client_id == client_id && rec.resource.is_alive())
            .count()
    }

    pub(crate) fn emit_triggered(&self, id: HotkeyId, time_msec: u32, activation_token: String) {
        let Some(obj_id) = self.by_engine_id.get(&id) else {
            return;
        };
        if let Some(rec) = self.hotkeys.get(obj_id)
            && rec.resource.is_alive()
        {
            rec.resource.triggered(time_msec, activation_token);
        }
    }

    pub(crate) fn emit_released(&self, id: HotkeyId, time_msec: u32) {
        let Some(obj_id) = self.by_engine_id.get(&id) else {
            return;
        };
        if let Some(rec) = self.hotkeys.get(obj_id)
            && rec.resource.is_alive()
        {
            rec.resource.released(time_msec);
        }
    }

    pub(crate) fn emit_revoked(&mut self, id: HotkeyId, reason: HotkeyDenyReason, message: String) {
        let Some(obj_id) = self.by_engine_id.remove(&id) else {
            return;
        };
        if let Some(rec) = self.hotkeys.get_mut(&obj_id) {
            rec.engine_id = None;
            if rec.resource.is_alive() {
                rec.resource.revoked(reason.to_xx_wire(), message);
            }
        }
    }
}

pub fn register_xx_hotkey_global(display_handle: &DisplayHandle) {
    let _ =
        display_handle.create_global::<KylverState, XxHotkeyManagerV1, ()>(XX_HOTKEY_VERSION, ());
}

fn validate_text(raw: &str, max_bytes: usize) -> Option<String> {
    if raw.len() > max_bytes || raw.chars().any(char::is_control) {
        return None;
    }
    Some(raw.trim().to_owned())
}

fn truncate_clean_text(raw: &str, max_bytes: usize) -> String {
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

fn modifiers_from_wire(bits: u32) -> Option<HotkeyModifiers> {
    HotkeyModifiers::from_wire_bits(bits)
}

fn apply_xx_trigger(state: &mut KylverState, resource: &XxHotkeyV1, trigger: HotkeyTrigger) {
    let obj_id = resource.id();
    let Some((existing_id, app_id, description)) = state
        .xx_hotkey
        .hotkeys
        .get(&obj_id)
        .map(|r| (r.engine_id, r.app_id.clone(), r.description.clone()))
    else {
        return;
    };
    let req = RegisterHotkeyRequest {
        id: existing_id,
        source: AppHotkeySource::XxHotkey,
        app_id,
        shortcut_id: obj_id.protocol_id().to_string(),
        description,
        trigger,
    };
    let now_ms = state.elapsed_ms();
    match state.register_app_hotkey(req, now_ms) {
        Ok((engine_id, _canonical, release_actions)) => {
            state.dispatch_hotkey_actions(release_actions);
            if let Some(prev) = existing_id
                && prev != engine_id
            {
                state.xx_hotkey.by_engine_id.remove(&prev);
            }
            if let Some(rec) = state.xx_hotkey.hotkeys.get_mut(&obj_id) {
                rec.engine_id = Some(engine_id);
            }
            state.xx_hotkey.by_engine_id.insert(engine_id, obj_id);
            state.push_shell_state_snapshot();
        }
        Err((reason, message, release_actions)) => {
            state.dispatch_hotkey_actions(release_actions);
            if let Some(prev) = existing_id {
                state.xx_hotkey.by_engine_id.remove(&prev);
                let _ = state.hotkeys.unregister(prev);
            }
            if let Some(rec) = state.xx_hotkey.hotkeys.get_mut(&obj_id) {
                rec.engine_id = None;
            }
            if resource.is_alive() {
                resource.revoked(reason.to_xx_wire(), message);
            }
            state.push_shell_state_snapshot();
        }
    }
}

fn reject_xx_trigger(
    state: &mut KylverState,
    resource: &XxHotkeyV1,
    reason: HotkeyDenyReason,
    message: String,
) {
    let existing_id = state
        .xx_hotkey
        .hotkeys
        .get(&resource.id())
        .and_then(|rec| rec.engine_id);
    if let Some(prev) = existing_id {
        let now_ms = state.elapsed_ms();
        let actions = state.hotkeys.revoke(prev, reason, message, now_ms);
        state.dispatch_hotkey_actions(actions);
        state.push_shell_state_snapshot();
    } else if resource.is_alive() {
        resource.revoked(reason.to_xx_wire(), message);
    }
}

fn remove_xx_hotkey(state: &mut KylverState, obj_id: &ObjectId) {
    let Some(removed) = state.xx_hotkey.hotkeys.remove(obj_id) else {
        return;
    };
    if let Some(engine_id) = removed.engine_id {
        state.xx_hotkey.by_engine_id.remove(&engine_id);
        let _ = state.hotkeys.unregister(engine_id);
        state.push_shell_state_snapshot();
    }
}

impl GlobalDispatch<XxHotkeyManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        client: &Client,
        resource: New<XxHotkeyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
        debug!(client_id = ?client.id(), "client bound xx_hotkey_manager_v1");
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view_privileged_desktop(&client)
    }
}

impl Dispatch<XxHotkeyManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &XxHotkeyManagerV1,
        request: xx_hotkey_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xx_hotkey_manager_v1::Request::SetAppId { app_id } => {
                let Some(clean) = validate_text(&app_id, MAX_XX_HOTKEY_TEXT_BYTES) else {
                    resource.post_error(
                        ManagerError::InvalidAppId,
                        "app_id must be <= 256 bytes and contain no control characters",
                    );
                    return;
                };
                state.xx_hotkey.manager_app_ids.insert(resource.id(), clean);
            }
            xx_hotkey_manager_v1::Request::CreateHotkey { id } => {
                let mut dead_engine_ids = Vec::new();
                state.xx_hotkey.hotkeys.retain(|_, rec| {
                    if rec.resource.is_alive() {
                        true
                    } else {
                        if let Some(engine_id) = rec.engine_id {
                            dead_engine_ids.push(engine_id);
                        }
                        false
                    }
                });
                for engine_id in dead_engine_ids {
                    state.xx_hotkey.by_engine_id.remove(&engine_id);
                    let _ = state.hotkeys.unregister(engine_id);
                }
                let total = state.xx_hotkey.hotkeys.len();
                let per_client = state.xx_hotkey.client_hotkey_count(&client.id());
                if total >= MAX_XX_HOTKEYS_TOTAL || per_client >= MAX_XX_HOTKEYS_PER_CLIENT {
                    let _ = data_init.init(id, ());
                    resource.post_error(
                        ManagerError::LimitExceeded,
                        "maximum active xx_hotkey_v1 objects reached",
                    );
                    return;
                }
                let hk_resource = data_init.init(id, ());
                let hk_id = hk_resource.id();
                let app_id = state
                    .xx_hotkey
                    .manager_app_ids
                    .get(&resource.id())
                    .cloned()
                    .unwrap_or_default();
                state.xx_hotkey.hotkeys.insert(
                    hk_id,
                    XxHotkeyRecord {
                        client_id: client.id(),
                        resource: hk_resource,
                        app_id,
                        description: String::new(),
                        engine_id: None,
                    },
                );
            }
            xx_hotkey_manager_v1::Request::Destroy => {
                state.xx_hotkey.manager_app_ids.remove(&resource.id());
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client_id: ClientId, resource: &XxHotkeyManagerV1, _data: &()) {
        state.xx_hotkey.manager_app_ids.remove(&resource.id());
    }
}

impl Dispatch<XxHotkeyV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XxHotkeyV1,
        request: xx_hotkey_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xx_hotkey_v1::Request::SetDescription { description } => {
                let clean = truncate_clean_text(&description, MAX_XX_HOTKEY_TEXT_BYTES);
                if let Some(rec) = state.xx_hotkey.hotkeys.get_mut(&resource.id()) {
                    rec.description = clean.clone();
                    if let Some(engine_id) = rec.engine_id {
                        state.hotkeys.update_description(engine_id, clean);
                    }
                }
            }
            xx_hotkey_v1::Request::SetKeyTrigger { keysym, modifiers } => {
                let Some(mods) = modifiers_from_wire(modifiers) else {
                    reject_xx_trigger(
                        state,
                        resource,
                        HotkeyDenyReason::InvalidTrigger,
                        "unknown modifier bits".to_owned(),
                    );
                    return;
                };
                let trigger = HotkeyTrigger::canonical_key(mods, keysym);
                apply_xx_trigger(state, resource, trigger);
            }
            xx_hotkey_v1::Request::SetButtonTrigger { button, modifiers } => {
                let Some(mods) = modifiers_from_wire(modifiers) else {
                    reject_xx_trigger(
                        state,
                        resource,
                        HotkeyDenyReason::InvalidTrigger,
                        "unknown modifier bits".to_owned(),
                    );
                    return;
                };
                let trigger = HotkeyTrigger::canonical_button(mods, button);
                apply_xx_trigger(state, resource, trigger);
            }
            xx_hotkey_v1::Request::Destroy => {
                remove_xx_hotkey(state, &resource.id());
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client_id: ClientId, resource: &XxHotkeyV1, _data: &()) {
        remove_xx_hotkey(state, &resource.id());
    }
}
