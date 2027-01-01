// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_protocol::wayland::server::{
    kylver_portal_bridge_manager_v1::{self, KylverPortalBridgeManagerV1},
    kylver_portal_input_capture_v1::{
        self, Axis as CaptureAxis, ButtonState as CaptureButtonState, KeyState as CaptureKeyState,
        KylverPortalInputCaptureV1,
    },
};
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    input::keyboard::SerializedMods,
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, New, Resource,
        backend::{ClientId, ObjectId},
    },
    utils::{Logical, Point},
};
use tracing::debug;

use crate::{
    input_capture::{
        BarrierSegment, CaptureZone, INPUT_CAPTURE_CAP_KEYBOARD, INPUT_CAPTURE_CAP_MASK,
        INPUT_CAPTURE_CAP_POINTER, ValidatedBarrier, check_barrier_crossing_with_t,
        validate_barrier_batch,
    },
    state::{KylverState, input_inhibit::ReleaseOsdKind},
};

pub const MAX_PORTAL_INPUT_CAPTURE_SESSIONS: usize = 16;
pub const MAX_PORTAL_INPUT_CAPTURE_BARRIERS: usize = 64;
pub const MAX_PORTAL_INPUT_CAPTURE_APP_ID_BYTES: usize = 256;

const MAX_PORTAL_INPUT_CAPTURE_OVERFLOW_IDS: usize = 4096;

#[derive(Debug)]
struct InputCaptureSessionRecord {
    seq: u64,
    resource: KylverPortalInputCaptureV1,
    _app_id: String,
    capabilities: u32,
    pending_barriers: Vec<BarrierSegment>,
    overflow_barrier_ids: Vec<u32>,
    overflow_truncated: bool,
    active_barriers: Vec<ValidatedBarrier>,
    barriers_zone_set: u32,
    enabled: bool,
}

#[derive(Debug, Clone)]
struct ActiveCapture {
    session_id: ObjectId,
    activation_id: u32,
    capabilities: u32,
    captured_keys: HashSet<Keycode>,
    captured_buttons: HashSet<u32>,
    last_mods: Option<SerializedMods>,
}

#[derive(Debug)]
pub(crate) struct PortalInputCaptureSessions {
    zone_set: u32,
    zones: Vec<CaptureZone>,
    sessions: HashMap<ObjectId, InputCaptureSessionRecord>,
    active: Option<ActiveCapture>,
    next_activation_id: u32,
    next_session_seq: u64,
}

impl Default for PortalInputCaptureSessions {
    fn default() -> Self {
        Self {
            zone_set: 1,
            zones: Vec::new(),
            sessions: HashMap::new(),
            active: None,
            next_activation_id: 1,
            next_session_seq: 1,
        }
    }
}

impl PortalInputCaptureSessions {
    pub(crate) fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn active_has_keyboard(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| (a.capabilities & INPUT_CAPTURE_CAP_KEYBOARD) != 0)
    }

    pub(crate) fn zone_set(&self) -> u32 {
        self.zone_set
    }

    fn alloc_activation_id(&mut self) -> u32 {
        let id = self.next_activation_id;
        self.next_activation_id = self.next_activation_id.wrapping_add(1).max(1);
        id
    }

    pub(crate) fn prune_dead(&mut self) {
        self.sessions.retain(|_, rec| rec.resource.is_alive());
        if self
            .active
            .as_ref()
            .is_some_and(|a| !self.sessions.contains_key(&a.session_id))
        {
            self.active = None;
        }
    }

    fn emit_zones_to(resource: &KylverPortalInputCaptureV1, zone_set: u32, zones: &[CaptureZone]) {
        if !resource.is_alive() {
            return;
        }
        for &zone in zones {
            resource.zone(zone_set, zone.x, zone.y, zone.width, zone.height);
        }
        resource.zones_changed(zone_set);
    }

    pub(crate) fn update_zones(&mut self, mut next_zones: Vec<CaptureZone>) -> bool {
        next_zones.sort();
        if self.zones == next_zones {
            return false;
        }
        self.zones = next_zones;
        self.zone_set = self.zone_set.wrapping_add(1).max(1);
        self.prune_dead();
        for rec in self.sessions.values_mut() {
            if rec.barriers_zone_set != self.zone_set {
                rec.active_barriers.clear();
            }
            Self::emit_zones_to(&rec.resource, self.zone_set, &self.zones);
        }
        true
    }

    fn release_held_inputs_for_active(
        resource: &KylverPortalInputCaptureV1,
        active: &ActiveCapture,
        time_ms: u32,
    ) {
        if !resource.is_alive() {
            return;
        }
        for &keycode in &active.captured_keys {
            resource.keyboard_key(
                time_ms,
                keycode.raw().saturating_sub(8),
                CaptureKeyState::Released,
            );
        }
        if !active.captured_buttons.is_empty() {
            for &button in &active.captured_buttons {
                resource.pointer_button(time_ms, button, CaptureButtonState::Released);
            }
            resource.pointer_frame();
        }
    }

    fn deactivate_active(&mut self, time_ms: u32, disable_session: bool) -> bool {
        let Some(active) = self.active.take() else {
            return false;
        };
        if let Some(rec) = self.sessions.get_mut(&active.session_id) {
            Self::release_held_inputs_for_active(&rec.resource, &active, time_ms);
            if rec.resource.is_alive() {
                rec.resource.deactivated(active.activation_id);
            }
            if disable_session {
                rec.enabled = false;
                if rec.resource.is_alive() {
                    rec.resource.disabled();
                }
            }
        }
        true
    }

    pub(crate) fn abort_all_for_lock(&mut self, time_ms: u32) -> bool {
        self.prune_dead();
        let mut changed = self.deactivate_active(time_ms, true);
        for rec in self.sessions.values_mut() {
            if rec.enabled {
                rec.enabled = false;
                if rec.resource.is_alive() {
                    rec.resource.disabled();
                }
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn release_via_chord(&mut self, time_ms: u32) -> bool {
        self.deactivate_active(time_ms, true)
    }

    pub(crate) fn record_captured_key(&mut self, keycode: Keycode) {
        if let Some(active) = self.active.as_mut() {
            active.captured_keys.insert(keycode);
        }
    }

    pub(crate) fn take_captured_key(&mut self, keycode: Keycode) -> bool {
        self.active
            .as_mut()
            .is_some_and(|a| a.captured_keys.remove(&keycode))
    }

    pub(crate) fn has_captured_button(&self, button: u32) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.captured_buttons.contains(&button))
    }

    pub(crate) fn record_captured_button(&mut self, button: u32, state: ButtonState) {
        if let Some(active) = self.active.as_mut() {
            match state {
                ButtonState::Pressed => {
                    active.captured_buttons.insert(button);
                }
                ButtonState::Released => {
                    active.captured_buttons.remove(&button);
                }
            }
        }
    }

    pub(crate) fn try_activate(
        &mut self,
        prev: (f64, f64),
        dx: f64,
        dy: f64,
        initial_mods: SerializedMods,
    ) -> Option<(f64, f64)> {
        if self.active.is_some() {
            return None;
        }
        self.prune_dead();
        let mut candidates: Vec<(u64, ObjectId)> = self
            .sessions
            .iter()
            .filter(|(_, rec)| {
                rec.enabled && rec.barriers_zone_set == self.zone_set && rec.resource.is_alive()
            })
            .map(|(id, rec)| (rec.seq, id.clone()))
            .collect();
        candidates.sort_by_key(|(seq, _)| *seq);
        let mut matched: Option<(f64, u64, ObjectId, u32, f64, f64)> = None;
        for (seq, session_id) in candidates {
            let Some(rec) = self.sessions.get(&session_id) else {
                continue;
            };
            if let Some((t, hit)) =
                check_barrier_crossing_with_t(prev, dx, dy, &rec.active_barriers)
                && matched.as_ref().is_none_or(|(best_t, best_seq, ..)| {
                    t < *best_t || ((t - *best_t).abs() <= f64::EPSILON && seq < *best_seq)
                })
            {
                matched = Some((t, seq, session_id, hit.barrier_id, hit.x, hit.y));
            }
        }
        let (_, _, session_id, barrier_id, x, y) = matched?;
        let activation_id = self.alloc_activation_id();
        let capabilities = self.sessions.get(&session_id)?.capabilities;
        let has_nonzero_mods = initial_mods.depressed != 0
            || initial_mods.latched != 0
            || initial_mods.locked != 0
            || initial_mods.layout_effective != 0;
        self.active = Some(ActiveCapture {
            session_id: session_id.clone(),
            activation_id,
            capabilities,
            captured_keys: HashSet::new(),
            captured_buttons: HashSet::new(),
            last_mods: Some(initial_mods),
        });
        if let Some(rec) = self.sessions.get(&session_id)
            && rec.resource.is_alive()
        {
            rec.resource.activated(activation_id, barrier_id, x, y);
            if has_nonzero_mods && (capabilities & INPUT_CAPTURE_CAP_KEYBOARD) != 0 {
                rec.resource.keyboard_modifiers(
                    initial_mods.depressed,
                    initial_mods.latched,
                    initial_mods.locked,
                    initial_mods.layout_effective,
                );
            }
        }
        Some((x, y))
    }

    fn active_resource_for(&self, cap: u32) -> Option<KylverPortalInputCaptureV1> {
        let active = self.active.as_ref()?;
        if (active.capabilities & cap) == 0 {
            return None;
        }
        let rec = self.sessions.get(&active.session_id)?;
        rec.resource.is_alive().then(|| rec.resource.clone())
    }

    pub(crate) fn forward_pointer_motion(&self, dx: f64, dy: f64, time_ms: u32) -> bool {
        let Some(res) = self.active_resource_for(INPUT_CAPTURE_CAP_POINTER) else {
            return false;
        };
        res.pointer_motion(time_ms, dx, dy);
        res.pointer_frame();
        true
    }

    pub(crate) fn forward_pointer_button(
        &mut self,
        button: u32,
        state: ButtonState,
        time_ms: u32,
    ) -> bool {
        let Some(res) = self.active_resource_for(INPUT_CAPTURE_CAP_POINTER) else {
            return false;
        };
        self.record_captured_button(button, state);
        let wire_state = match state {
            ButtonState::Pressed => CaptureButtonState::Pressed,
            ButtonState::Released => CaptureButtonState::Released,
        };
        res.pointer_button(time_ms, button, wire_state);
        res.pointer_frame();
        true
    }

    pub(crate) fn forward_pointer_axis(
        &self,
        horizontal: f64,
        vertical: f64,
        horizontal_v120: Option<f64>,
        vertical_v120: Option<f64>,
        time_ms: u32,
    ) -> bool {
        let Some(res) = self.active_resource_for(INPUT_CAPTURE_CAP_POINTER) else {
            return false;
        };
        let mut emitted = false;
        if let Some(v) = vertical_v120.filter(|v| v.is_finite() && *v != 0.0) {
            res.pointer_axis_discrete(time_ms, CaptureAxis::Vertical, v.round() as i32);
            emitted = true;
        } else if vertical.is_finite() && vertical != 0.0 {
            res.pointer_axis(time_ms, CaptureAxis::Vertical, vertical);
            emitted = true;
        }
        if let Some(h) = horizontal_v120.filter(|v| v.is_finite() && *v != 0.0) {
            res.pointer_axis_discrete(time_ms, CaptureAxis::Horizontal, h.round() as i32);
            emitted = true;
        } else if horizontal.is_finite() && horizontal != 0.0 {
            res.pointer_axis(time_ms, CaptureAxis::Horizontal, horizontal);
            emitted = true;
        }
        if emitted {
            res.pointer_frame();
        }
        true
    }

    pub(crate) fn forward_keyboard_key(
        &mut self,
        keycode: Keycode,
        state: KeyState,
        time_ms: u32,
        mods: SerializedMods,
    ) -> bool {
        let Some(res) = self.active_resource_for(INPUT_CAPTURE_CAP_KEYBOARD) else {
            return false;
        };
        let wire_state = match state {
            KeyState::Pressed => {
                self.record_captured_key(keycode);
                CaptureKeyState::Pressed
            }
            KeyState::Released => CaptureKeyState::Released,
        };
        res.keyboard_key(time_ms, keycode.raw().saturating_sub(8), wire_state);
        let send_mods = self
            .active
            .as_ref()
            .is_some_and(|a| a.last_mods != Some(mods));
        if send_mods && let Some(active) = self.active.as_mut() {
            active.last_mods = Some(mods);
            res.keyboard_modifiers(
                mods.depressed,
                mods.latched,
                mods.locked,
                mods.layout_effective,
            );
        }
        true
    }

    pub(crate) fn forward_keyboard_modifiers(&mut self, mods: SerializedMods) {
        let Some(res) = self.active_resource_for(INPUT_CAPTURE_CAP_KEYBOARD) else {
            return;
        };
        let changed = self
            .active
            .as_ref()
            .is_some_and(|a| a.last_mods != Some(mods));
        if changed && let Some(active) = self.active.as_mut() {
            active.last_mods = Some(mods);
            res.keyboard_modifiers(
                mods.depressed,
                mods.latched,
                mods.locked,
                mods.layout_effective,
            );
        }
    }

    fn remove_session(&mut self, session_id: &ObjectId, time_ms: u32) {
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.session_id == *session_id)
        {
            let _ = self.deactivate_active(time_ms, false);
        }
        let _ = self.sessions.remove(session_id);
    }
}

fn collect_output_zones(state: &KylverState) -> Vec<CaptureZone> {
    let mut zones: Vec<CaptureZone> = state
        .outputs
        .iter()
        .filter(|out| out.enabled && out.is_independent())
        .map(|out| CaptureZone {
            x: out.logical_rect.x.round() as i32,
            y: out.logical_rect.y.round() as i32,
            width: out.logical_rect.width.round().max(1.0) as u32,
            height: out.logical_rect.height.round().max(1.0) as u32,
        })
        .collect();
    if zones.is_empty() {
        let size = state.core.output_size();
        if size.width > 0 && size.height > 0 {
            zones.push(CaptureZone {
                x: 0,
                y: 0,
                width: u32::try_from(size.width).unwrap_or(1),
                height: u32::try_from(size.height).unwrap_or(1),
            });
        }
    }
    zones
}

impl KylverState {
    pub(crate) fn sync_portal_input_capture_zones(&mut self) {
        let zones = collect_output_zones(self);
        let _ = self.portal_bridge.input_capture.update_zones(zones);
    }

    #[must_use]
    pub fn is_input_capture_active(&self) -> bool {
        !self.is_session_locked() && self.portal_bridge.input_capture.is_active()
    }

    pub(crate) fn try_activate_input_capture_on_motion(
        &mut self,
        prev: Point<f64, Logical>,
        dx: f64,
        dy: f64,
    ) -> bool {
        if self.is_session_locked()
            || self.core.is_overview_active()
            || self.dnd_active
            || self.pointer.is_grabbed()
            || self.core.active_grab().is_some()
            || self.has_active_pointer_constraint()
            || self.portal_bridge.input_capture.is_active()
        {
            return false;
        }
        let initial_mods = self.keyboard.modifier_state().serialized;
        let Some((ax, ay)) =
            self.portal_bridge
                .input_capture
                .try_activate((prev.x, prev.y), dx, dy, initial_mods)
        else {
            return false;
        };
        self.pointer_location = self.clamp_pointer((ax, ay).into());
        self.pointer.set_location(self.pointer_location);
        self.clear_active_key_repeat();
        self.show_release_chord_osd(ReleaseOsdKind::InputCaptureActive);
        self.needs_redraw = true;
        true
    }

    pub(crate) fn forward_captured_pointer_motion(
        &mut self,
        dx: f64,
        dy: f64,
        time_ms: u32,
    ) -> bool {
        self.portal_bridge
            .input_capture
            .forward_pointer_motion(dx, dy, time_ms)
    }

    pub(crate) fn forward_captured_pointer_button(
        &mut self,
        button: u32,
        state: ButtonState,
        time_ms: u32,
    ) -> bool {
        self.portal_bridge
            .input_capture
            .forward_pointer_button(button, state, time_ms)
    }

    pub(crate) fn forward_captured_pointer_axis(
        &mut self,
        horizontal: f64,
        vertical: f64,
        horizontal_v120: Option<f64>,
        vertical_v120: Option<f64>,
        time_ms: u32,
    ) -> bool {
        self.portal_bridge.input_capture.forward_pointer_axis(
            horizontal,
            vertical,
            horizontal_v120,
            vertical_v120,
            time_ms,
        )
    }

    pub(crate) fn release_input_capture_via_chord(&mut self) {
        let time_ms = self.elapsed_ms();
        if self.portal_bridge.input_capture.release_via_chord(time_ms) {
            self.clear_active_key_repeat();
            self.show_release_chord_osd(ReleaseOsdKind::InputCaptureReleased);
            self.needs_redraw = true;
        }
    }

    pub(crate) fn abort_input_capture_for_lock(&mut self) {
        let time_ms = self.elapsed_ms();
        let _ = self.portal_bridge.input_capture.abort_all_for_lock(time_ms);
    }
}

pub(super) fn handle_create_input_capture_session(
    state: &mut KylverState,
    client: &Client,
    manager: &KylverPortalBridgeManagerV1,
    id: New<KylverPortalInputCaptureV1>,
    app_id: String,
    capabilities: u32,
    data_init: &mut DataInit<'_, KylverState>,
) {
    state.portal_bridge.input_capture.prune_dead();
    if capabilities == 0 || (capabilities & !INPUT_CAPTURE_CAP_MASK) != 0 {
        let _ = data_init.init(id, ());
        manager.post_error(
            kylver_portal_bridge_manager_v1::Error::InvalidFlags,
            "input capture capabilities must be non-empty and contain only known bits",
        );
        return;
    }
    if state.portal_bridge.input_capture.session_count() >= MAX_PORTAL_INPUT_CAPTURE_SESSIONS {
        let resource = data_init.init(id, ());
        debug!(
            client_id = ?client.id(),
            "rejected kylver_portal_input_capture_v1 non-fatally at session limit"
        );
        resource.disabled();
        return;
    }
    let zones = collect_output_zones(state);
    let _ = state.portal_bridge.input_capture.update_zones(zones);

    let resource = data_init.init(id, ());
    let session_id = resource.id();
    let seq = state.portal_bridge.input_capture.next_session_seq;
    state.portal_bridge.input_capture.next_session_seq = seq.wrapping_add(1).max(1);
    let clean_app = super::truncate_utf8(&app_id, MAX_PORTAL_INPUT_CAPTURE_APP_ID_BYTES);
    debug!(
        client_id = ?client.id(),
        app_id = %clean_app,
        capabilities,
        "created kylver_portal_input_capture_v1 session"
    );
    let zone_set = state.portal_bridge.input_capture.zone_set;
    PortalInputCaptureSessions::emit_zones_to(
        &resource,
        zone_set,
        &state.portal_bridge.input_capture.zones,
    );
    state.portal_bridge.input_capture.sessions.insert(
        session_id,
        InputCaptureSessionRecord {
            seq,
            resource,
            _app_id: clean_app,
            capabilities,
            pending_barriers: Vec::new(),
            overflow_barrier_ids: Vec::new(),
            overflow_truncated: false,
            active_barriers: Vec::new(),
            barriers_zone_set: 0,
            enabled: false,
        },
    );
}

fn handle_commit_barriers(
    state: &mut KylverState,
    resource: &KylverPortalInputCaptureV1,
    zone_set: u32,
    commit_id: u32,
) {
    let session_id = resource.id();
    let current_zone_set = state.portal_bridge.input_capture.zone_set;
    let zones = state.portal_bridge.input_capture.zones.clone();
    let Some(rec) = state
        .portal_bridge
        .input_capture
        .sessions
        .get_mut(&session_id)
    else {
        return;
    };
    let pending = std::mem::take(&mut rec.pending_barriers);
    let overflow = std::mem::take(&mut rec.overflow_barrier_ids);
    let overflow_truncated = std::mem::take(&mut rec.overflow_truncated);
    if zone_set != current_zone_set {
        for seg in pending {
            resource.barrier_failed(commit_id, seg.id);
        }
        for barrier_id in overflow {
            resource.barrier_failed(commit_id, barrier_id);
        }
        if overflow_truncated {
            resource.barrier_failed(commit_id, 0);
        }
        resource.barriers_committed(commit_id);
        return;
    }
    let (valid, failed) = validate_barrier_batch(&zones, &pending);
    rec.active_barriers = valid;
    rec.barriers_zone_set = zone_set;
    for barrier_id in failed {
        resource.barrier_failed(commit_id, barrier_id);
    }
    for barrier_id in overflow {
        resource.barrier_failed(commit_id, barrier_id);
    }
    if overflow_truncated {
        resource.barrier_failed(commit_id, 0);
    }
    resource.barriers_committed(commit_id);
}

impl Dispatch<KylverPortalInputCaptureV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverPortalInputCaptureV1,
        request: kylver_portal_input_capture_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let session_id = resource.id();
        match request {
            kylver_portal_input_capture_v1::Request::ClearPendingBarriers => {
                if let Some(rec) = state
                    .portal_bridge
                    .input_capture
                    .sessions
                    .get_mut(&session_id)
                {
                    rec.pending_barriers.clear();
                    rec.overflow_barrier_ids.clear();
                    rec.overflow_truncated = false;
                }
            }
            kylver_portal_input_capture_v1::Request::AddBarrier {
                barrier_id,
                x1,
                y1,
                x2,
                y2,
            } => {
                if let Some(rec) = state
                    .portal_bridge
                    .input_capture
                    .sessions
                    .get_mut(&session_id)
                {
                    if rec.pending_barriers.len() < MAX_PORTAL_INPUT_CAPTURE_BARRIERS {
                        rec.pending_barriers.push(BarrierSegment {
                            id: barrier_id,
                            x1,
                            y1,
                            x2,
                            y2,
                        });
                    } else if rec.overflow_barrier_ids.len() < MAX_PORTAL_INPUT_CAPTURE_OVERFLOW_IDS
                    {
                        rec.overflow_barrier_ids.push(barrier_id);
                    } else {
                        rec.overflow_truncated = true;
                    }
                }
            }
            kylver_portal_input_capture_v1::Request::CommitBarriers {
                zone_set,
                commit_id,
            } => {
                handle_commit_barriers(state, resource, zone_set, commit_id);
            }
            kylver_portal_input_capture_v1::Request::Enable => {
                if state.is_session_locked() {
                    resource.disabled();
                    return;
                }
                if let Some(rec) = state
                    .portal_bridge
                    .input_capture
                    .sessions
                    .get_mut(&session_id)
                {
                    rec.enabled = true;
                }
            }
            kylver_portal_input_capture_v1::Request::Disable => {
                let time_ms = state.elapsed_ms();
                let is_active_owner = state
                    .portal_bridge
                    .input_capture
                    .active
                    .as_ref()
                    .is_some_and(|a| a.session_id == session_id);
                if is_active_owner {
                    let _ = state
                        .portal_bridge
                        .input_capture
                        .deactivate_active(time_ms, true);
                } else if let Some(rec) = state
                    .portal_bridge
                    .input_capture
                    .sessions
                    .get_mut(&session_id)
                    && rec.enabled
                {
                    rec.enabled = false;
                    if rec.resource.is_alive() {
                        rec.resource.disabled();
                    }
                }
            }
            kylver_portal_input_capture_v1::Request::Release {
                activation_id,
                has_cursor_pos,
                cursor_x,
                cursor_y,
            } => {
                let matches_active = state
                    .portal_bridge
                    .input_capture
                    .active
                    .as_ref()
                    .is_some_and(|a| {
                        a.session_id == session_id
                            && (activation_id == 0 || a.activation_id == activation_id)
                    });
                if matches_active {
                    let time_ms = state.elapsed_ms();
                    let _ = state
                        .portal_bridge
                        .input_capture
                        .deactivate_active(time_ms, false);
                    if has_cursor_pos != 0 && cursor_x.is_finite() && cursor_y.is_finite() {
                        state.pointer_location = state.clamp_pointer((cursor_x, cursor_y).into());
                        state.pointer.set_location(state.pointer_location);
                        state.refresh_pointer_focus(time_ms);
                        state.sync_cursor_output_membership();
                    }
                    state.needs_redraw = true;
                }
            }
            kylver_portal_input_capture_v1::Request::Destroy => {
                let time_ms = state.elapsed_ms();
                state
                    .portal_bridge
                    .input_capture
                    .remove_session(&session_id, time_ms);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        resource: &KylverPortalInputCaptureV1,
        _data: &(),
    ) {
        let time_ms = state.elapsed_ms();
        state
            .portal_bridge
            .input_capture
            .remove_session(&resource.id(), time_ms);
    }
}
