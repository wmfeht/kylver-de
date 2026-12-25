// SPDX-License-Identifier: MIT

mod input;
mod input_live;
mod manage;
#[cfg(test)]
mod tests;

use std::num::NonZeroU64;
use std::time::Instant;

use kylver_core::{OutputId, WindowId};
use kylver_protocol::automation::ErrorCode;
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelRole;
use smithay::reexports::wayland_server::{
    Resource, backend::ObjectId, protocol::wl_surface::WlSurface,
};

#[cfg(test)]
pub(super) use input::InputPerformRequest;
pub(super) use input::InputTracker;
pub(super) use manage::{DesktopManageRequest, WindowManageRequest};
#[cfg(test)]
pub(super) use manage::{SessionPowerAction, is_session_power_action};

use crate::state::{KylverState, surface_content_commit_seq};
use crate::xwayland::ManagedWindow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TargetWindowKind {
    Wayland,
    Xwayland {
        xwm: smithay::xwayland::xwm::XwmId,
        xid: u32,
        frame: u32,
        serial: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WindowManageGrant {
    pub(super) grant: NonZeroU64,
    pub(super) window: WindowId,
    pub(super) surface_id: ObjectId,
    pub(super) structural_revision: u64,
    pub(super) output_id: OutputId,
    pub(super) output_epoch: u64,
    pub(super) expected_focus: Option<WindowId>,
    pub(super) kind: TargetWindowKind,
    pub(super) deadline: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DesktopManageGrant {
    pub(super) grant: NonZeroU64,
    pub(super) structural_revision: u64,
    pub(super) output_epoch: u64,
    pub(super) allowed_outputs: Vec<OutputId>,
    pub(super) deadline: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct InputPerformGrant {
    pub(super) grant: NonZeroU64,
    pub(super) window: WindowId,
    pub(super) surface_id: ObjectId,
    pub(super) kind: TargetWindowKind,
    pub(super) structural_revision: u64,
    pub(super) output_id: OutputId,
    pub(super) output_epoch: u64,
    pub(super) expected_content_seq: Option<u64>,
    pub(super) deadline: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActionError {
    pub(super) code: ErrorCode,
    pub(super) message: String,
}

impl ActionError {
    pub(super) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ActionReply {
    pub(super) structural_revision: u64,
    pub(super) window_id: Option<u64>,
    pub(super) workspace: Option<u32>,
    pub(super) output_id: Option<u64>,
    pub(super) floating: Option<bool>,
    pub(super) stashed: Option<bool>,
    pub(super) close_requested: bool,
    pub(super) layout: Option<String>,
    pub(super) overview_active: Option<bool>,
    pub(super) overview_filter: Option<String>,
    pub(super) overview_selected: Option<u64>,
    pub(super) launcher_action: Option<&'static str>,
    pub(super) delivered_events: usize,
}

impl ActionReply {
    pub(super) fn from_state(state: &KylverState) -> Self {
        Self {
            structural_revision: state.structural_revision,
            ..Self::default()
        }
    }
}

pub(super) type ActionResult = Result<ActionReply, ActionError>;

pub(super) struct ActionChannel {
    live_mode: bool,
    window_manage: Option<WindowManageGrant>,
    desktop_manage: Option<DesktopManageGrant>,
    input_perform: Option<InputPerformGrant>,
    tracker: InputTracker,
    pending_release: bool,
}

impl Default for ActionChannel {
    fn default() -> Self {
        Self {
            live_mode: true,
            window_manage: None,
            desktop_manage: None,
            input_perform: None,
            tracker: InputTracker::default(),
            pending_release: false,
        }
    }
}

impl ActionChannel {
    pub(super) fn revoke(&mut self) -> bool {
        let had_state = self.window_manage.is_some()
            || self.desktop_manage.is_some()
            || self.input_perform.is_some()
            || self.tracker.has_held();
        self.window_manage = None;
        self.desktop_manage = None;
        self.input_perform = None;
        if self.tracker.has_held() {
            self.pending_release = true;
        }
        had_state
    }

    pub(super) fn revoke_and_release(&mut self, state: &mut KylverState) -> bool {
        let had = self.revoke();
        self.flush_pending_release(state);
        had
    }

    pub(super) fn flush_pending_release(&mut self, state: &mut KylverState) {
        if self.pending_release {
            self.pending_release = false;
            self.tracker.release_all(state);
        }
    }

    pub(super) fn has_grants(&self) -> bool {
        self.window_manage.is_some()
            || self.desktop_manage.is_some()
            || self.input_perform.is_some()
    }

    pub(super) fn shows_badge(&self) -> bool {
        self.has_grants() || self.tracker.has_held()
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.pending_release || self.shows_badge()
    }

    pub(super) fn active(&self) -> bool {
        self.pending_release || self.tracker.has_held()
    }

    pub(super) fn poll(&mut self, state: &mut KylverState) {
        if self.pending_release {
            self.flush_pending_release(state);
        }
        if state.core.is_locked() {
            self.window_manage = None;
            self.desktop_manage = None;
        }
        if self.input_perform.is_some() && !self.input_grant_still_valid(state) {
            self.input_perform = None;
            if self.tracker.has_held() {
                self.tracker.release_all(state);
            }
        }
        let now = Instant::now();
        self.window_manage.take_if(|g| now >= g.deadline);
        self.desktop_manage.take_if(|g| now >= g.deadline);
    }

    fn input_grant_still_valid(&self, state: &KylverState) -> bool {
        let Some(grant) = &self.input_perform else {
            return false;
        };
        if Instant::now() >= grant.deadline {
            return false;
        }
        if state.core.is_locked() || state.capture_blocked() {
            return false;
        }
        if state.structural_revision != grant.structural_revision {
            return false;
        }
        if u64::from(state.output_management.serial()) != grant.output_epoch {
            return false;
        }
        validate_live_output(state, grant.output_id).is_ok()
            && verify_window_identity(state, grant.window, &grant.surface_id, grant.kind).is_ok()
    }

    pub(super) fn grant_window_manage(&mut self, grant: WindowManageGrant) {
        self.window_manage = Some(grant);
    }

    pub(super) fn clear_window_manage(&mut self) {
        self.window_manage = None;
    }

    pub(super) fn grant_desktop_manage(&mut self, grant: DesktopManageGrant) {
        self.desktop_manage = Some(grant);
    }

    pub(super) fn clear_desktop_manage(&mut self) {
        self.desktop_manage = None;
    }

    pub(super) fn grant_input_perform(&mut self, grant: InputPerformGrant) {
        self.input_perform = Some(grant);
    }

    pub(super) fn clear_input_grant_if_idle(&mut self) {
        if !self.tracker.has_held() {
            self.input_perform = None;
        }
    }

    pub(super) fn release_held_inputs(&mut self, state: &mut KylverState) {
        self.pending_release = false;
        self.input_perform = None;
        self.tracker.release_all(state);
    }

    pub(super) fn has_held_for_other(&self, surface_id: &ObjectId) -> bool {
        self.tracker
            .held_target()
            .is_some_and(|held| held != surface_id)
    }

    #[cfg(test)]
    pub(super) fn held_counts(&self) -> (usize, usize) {
        self.tracker.held_counts()
    }

    pub(super) fn handle_window_manage(
        &mut self,
        state: &mut KylverState,
        request: WindowManageRequest,
    ) -> ActionResult {
        let grant = self
            .window_manage
            .clone()
            .ok_or_else(|| ActionError::new(ErrorCode::Denied, "window.manage not granted"))?;
        if Instant::now() >= grant.deadline {
            self.window_manage = None;
            return Err(ActionError::new(
                ErrorCode::Revoked,
                "window.manage grant expired",
            ));
        }
        manage::execute_window_manage(state, &grant, request)
    }

    pub(super) fn handle_desktop_manage(
        &mut self,
        state: &mut KylverState,
        request: DesktopManageRequest,
    ) -> ActionResult {
        #[cfg(test)]
        if let DesktopManageRequest::SessionPower(action) = request {
            return Err(ActionError::new(
                ErrorCode::Denied,
                format!("session power action {:?} is forbidden", action),
            ));
        }
        let grant = self
            .desktop_manage
            .clone()
            .ok_or_else(|| ActionError::new(ErrorCode::Denied, "desktop.manage not granted"))?;
        if Instant::now() >= grant.deadline {
            self.desktop_manage = None;
            return Err(ActionError::new(
                ErrorCode::Revoked,
                "desktop.manage grant expired",
            ));
        }
        manage::execute_desktop_manage(state, &grant, request)
    }

    #[cfg(test)]
    pub(super) fn handle_input_perform(
        &mut self,
        state: &mut KylverState,
        request: InputPerformRequest,
        peer_alive: impl Fn() -> bool,
    ) -> ActionResult {
        if request.route == Some(kylver_protocol::automation::command::Route::Compositor)
            && self.live_mode
        {
            return Err(ActionError::new(
                ErrorCode::Unsupported,
                "route compositor is unsupported in live mode",
            ));
        }
        let grant = self
            .input_perform
            .clone()
            .ok_or_else(|| ActionError::new(ErrorCode::Denied, "input.perform not granted"))?;
        if Instant::now() >= grant.deadline {
            self.input_perform = None;
            self.tracker.release_all(state);
            return Err(ActionError::new(
                ErrorCode::Revoked,
                "input.perform grant expired",
            ));
        }
        let mut ctx = input::InputCtx {
            state,
            grant: &grant,
            tracker: &mut self.tracker,
            peer_alive: &peer_alive,
        };
        let result = input::execute_input_perform(&mut ctx, request);
        if result.is_err() {
            self.tracker.release_all(state);
        }
        result
    }

    pub(super) fn handle_live_input_perform(
        &mut self,
        state: &mut KylverState,
        events: Vec<kylver_protocol::ipc::broker::live::LiveInputEvent>,
        peer_alive: impl Fn() -> bool,
    ) -> ActionResult {
        if !self.live_mode {
            return Err(ActionError::new(
                ErrorCode::Denied,
                "live input mode is disabled",
            ));
        }
        let grant = self
            .input_perform
            .clone()
            .ok_or_else(|| ActionError::new(ErrorCode::Denied, "input.perform not granted"))?;
        if Instant::now() >= grant.deadline {
            self.input_perform = None;
            self.tracker.release_all(state);
            return Err(ActionError::new(
                ErrorCode::Revoked,
                "input.perform grant expired",
            ));
        }
        let mut ctx = input::InputCtx {
            state,
            grant: &grant,
            tracker: &mut self.tracker,
            peer_alive: &peer_alive,
        };
        let result = input_live::execute_live_input_perform(&mut ctx, events);
        if result.is_err() {
            self.input_perform = None;
            self.tracker.release_all(state);
        } else {
            self.clear_input_grant_if_idle();
        }
        result
    }
}

pub(super) fn check_session_accessible(state: &KylverState) -> Result<(), ActionError> {
    if state.core.is_locked() {
        return Err(ActionError::new(
            ErrorCode::SessionLocked,
            "session is locked",
        ));
    }
    if state.shell.protected_visible() {
        return Err(ActionError::new(
            ErrorCode::ProtectedSurface,
            "protected shell surface is visible",
        ));
    }
    Ok(())
}

pub(super) fn has_visible_shell_modal(state: &KylverState) -> bool {
    state
        .shell
        .visible_panels_front_to_back()
        .into_iter()
        .any(|p| p.role == PanelRole::Modal)
}

pub(super) fn check_revision_and_epoch(
    state: &KylverState,
    expected_revision: u64,
    expected_output_epoch: u64,
) -> Result<(), ActionError> {
    if state.structural_revision != expected_revision {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "structural revision changed",
        ));
    }
    if u64::from(state.output_management.serial()) != expected_output_epoch {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "output topology epoch changed",
        ));
    }
    Ok(())
}

pub(super) fn validate_live_output(
    state: &KylverState,
    output: OutputId,
) -> Result<(), ActionError> {
    let Some(managed) = state.outputs.get(output) else {
        return Err(ActionError::new(
            ErrorCode::NotFound,
            format!("output {} not found", output.0),
        ));
    };
    let available = managed.enabled && managed.is_independent();
    if !available || managed.pending_change.is_some() {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            format!("output {} is unavailable or pending change", output.0),
        ));
    }
    Ok(())
}

pub(super) fn window_kind_and_surface(
    state: &KylverState,
    window: WindowId,
) -> Result<(TargetWindowKind, WlSurface), ActionError> {
    let managed = state
        .windows
        .get(&window)
        .ok_or_else(|| ActionError::new(ErrorCode::NotFound, "window not found"))?;
    let surface = managed
        .wl_surface()
        .ok_or_else(|| ActionError::new(ErrorCode::StaleTarget, "window has no surface"))?;
    if !surface.is_alive() {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "window surface is no longer alive",
        ));
    }
    if state.surface_to_window.get(&surface.id()) != Some(&window) {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "surface does not map to authorized window",
        ));
    }
    let client = surface
        .client()
        .ok_or_else(|| ActionError::new(ErrorCode::StaleTarget, "window client disconnected"))?;
    if state.shell.is_shell_client(&client) {
        return Err(ActionError::new(
            ErrorCode::ProtectedSurface,
            "shell panel surfaces cannot be targeted as app windows",
        ));
    }
    let kind = match managed {
        ManagedWindow::Wayland(tl) if tl.alive() => TargetWindowKind::Wayland,
        ManagedWindow::Wayland(_) => {
            return Err(ActionError::new(
                ErrorCode::StaleTarget,
                "wayland toplevel is no longer alive",
            ));
        }
        ManagedWindow::X11(xw) => verify_xwayland_target(state, window, xw, &client.id())?,
    };
    Ok((kind, surface))
}

fn xwayland_identity_matches(
    state: &KylverState,
    window: WindowId,
    xw: &smithay::xwayland::X11Surface,
    client_id: &smithay::reexports::wayland_server::backend::ClientId,
) -> bool {
    let xwm_id = state.xwm.as_ref().map(smithay::xwayland::X11Wm::id);
    let xw_client_id = state.xwayland_client.as_ref().map(|c| c.id());
    if !xw.alive() || xw.is_override_redirect() {
        return false;
    }
    if xw.xwm_id().is_none() || xw.xwm_id() != xwm_id {
        return false;
    }
    if state.x11_to_window.get(&xw.window_id()) != Some(&window) {
        return false;
    }
    xw_client_id.as_ref() == Some(client_id)
}

fn verify_xwayland_target(
    state: &KylverState,
    window: WindowId,
    xw: &smithay::xwayland::X11Surface,
    client_id: &smithay::reexports::wayland_server::backend::ClientId,
) -> Result<TargetWindowKind, ActionError> {
    if !xwayland_identity_matches(state, window, xw, client_id) {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "xwayland window identity mismatch",
        ));
    }
    let xwm = state
        .xwm
        .as_ref()
        .map(smithay::xwayland::X11Wm::id)
        .ok_or_else(|| {
            ActionError::new(ErrorCode::StaleTarget, "xwayland window manager missing")
        })?;
    let frame = xw
        .mapped_window_id()
        .ok_or_else(|| ActionError::new(ErrorCode::StaleTarget, "xwayland window unmapped"))?;
    Ok(TargetWindowKind::Xwayland {
        xwm,
        xid: xw.window_id(),
        frame,
        serial: xw.wl_surface_serial(),
    })
}

pub(super) fn verify_window_identity(
    state: &KylverState,
    window: WindowId,
    expected_surface: &ObjectId,
    expected_kind: TargetWindowKind,
) -> Result<WlSurface, ActionError> {
    let (kind, surface) = window_kind_and_surface(state, window)?;
    if surface.id() != *expected_surface || kind != expected_kind {
        return Err(ActionError::new(
            ErrorCode::StaleTarget,
            "window was replaced or changed identity",
        ));
    }
    Ok(surface)
}

pub(super) fn verify_content_frame(
    surface: &WlSurface,
    expected_content_seq: Option<u64>,
) -> Result<(), ActionError> {
    if let Some(expected) = expected_content_seq
        && surface_content_commit_seq(surface) != expected
    {
        return Err(ActionError::new(
            ErrorCode::StaleFrame,
            "window surface frame sequence changed",
        ));
    }
    Ok(())
}

pub(super) fn check_modal_unblocked(
    state: &KylverState,
    window: WindowId,
) -> Result<(), ActionError> {
    if has_visible_shell_modal(state) {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "shell modal panel is active",
        ));
    }
    if state.topmost_modal_descendant(window).is_some() {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "window is blocked by an active modal dialog",
        ));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn capture_target_kind(
    state: &KylverState,
    window: WindowId,
) -> Option<(TargetWindowKind, ObjectId, u64)> {
    let (kind, surface) = window_kind_and_surface(state, window).ok()?;
    let seq = surface_content_commit_seq(&surface);
    Some((kind, surface.id(), seq))
}
