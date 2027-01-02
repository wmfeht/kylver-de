// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use kylver_core::{OutputId, WindowId};
use kylver_protocol::automation::ErrorCode;
use kylver_protocol::ipc::Direction;
use kylver_protocol::ipc::broker::live::{
    LIVE_MAX_CAPTURE_BYTES, LiveActionResult, LiveDesktopAction, LiveEvent, LiveInputEvent,
    LiveWindowAction,
};
use smithay::reexports::wayland_server::Resource;

use super::snapshot::enabled_independent_output_ids;
use crate::capture::{LiveCaptureOutcome, PendingLiveCapture, validate_live_capture_crop};
use crate::image_capture::{resolve_window_geometry, unrotated_window_render_target};
use crate::ipc::broker::actions::{
    ActionChannel, ActionError, ActionReply, DesktopManageGrant, DesktopManageRequest,
    InputPerformGrant, WindowManageGrant, WindowManageRequest, validate_live_output,
    window_kind_and_surface,
};
use crate::state::{KylverState, logical_bounds, surface_content_commit_seq};

const MAX_WAIT_TIMEOUT_MS: u64 = 60_000;

pub(super) struct ActiveContext<'a> {
    pub(super) grant: NonZeroU64,
    pub(super) capabilities: &'a [String],
    pub(super) deadline: Instant,
    pub(super) peer_alive: &'a dyn Fn() -> bool,
}

impl ActiveContext<'_> {
    pub(super) fn require_cap(&self, cap: &str) -> Result<(), ActionError> {
        if self.capabilities.iter().any(|c| c == cap) {
            return Ok(());
        }
        Err(ActionError::new(
            ErrorCode::Denied,
            format!("session missing required capability `{cap}`"),
        ))
    }
}

pub(super) fn error_event(code: ErrorCode, message: impl Into<String>) -> LiveEvent {
    LiveEvent::Error {
        code,
        message: message.into(),
    }
}

pub(super) fn action_error_event(err: ActionError) -> LiveEvent {
    error_event(err.code, err.message)
}

pub(super) fn action_reply_to_event(reply: ActionReply) -> LiveEvent {
    LiveEvent::ActionResult(LiveActionResult {
        ok: true,
        structural_revision: reply.structural_revision,
        window_id: reply.window_id,
        workspace: reply.workspace,
        output_id: reply.output_id,
        floating: reply.floating,
        stashed: reply.stashed,
        close_requested: reply.close_requested,
        layout: reply.layout,
        overview_active: reply.overview_active,
        overview_filter: reply.overview_filter,
        overview_selected: reply.overview_selected,
        delivered_events: reply.delivered_events,
    })
}

fn parse_output_id(raw: u64) -> Result<OutputId, ActionError> {
    u32::try_from(raw)
        .map(OutputId)
        .map_err(|_| ActionError::new(ErrorCode::InvalidArgument, "output id out of range"))
}

fn parse_direction(raw: &str) -> Result<Direction, ActionError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" => Ok(Direction::Left),
        "right" => Ok(Direction::Right),
        "up" => Ok(Direction::Up),
        "down" => Ok(Direction::Down),
        other => Err(ActionError::new(
            ErrorCode::InvalidArgument,
            format!("unknown overview direction `{other}`"),
        )),
    }
}

fn translate_window_action(
    state: &KylverState,
    window: WindowId,
    action: LiveWindowAction,
) -> Result<WindowManageRequest, ActionError> {
    match action {
        LiveWindowAction::Focus => Ok(WindowManageRequest::Focus {
            window: Some(window),
        }),
        LiveWindowAction::Close => Ok(WindowManageRequest::Close {
            window: Some(window),
        }),
        LiveWindowAction::ToggleFloat => Ok(WindowManageRequest::ToggleFloat {
            window: Some(window),
        }),
        LiveWindowAction::Stash => Ok(WindowManageRequest::Stash {
            window: Some(window),
        }),
        LiveWindowAction::Unstash => {
            let workspace = state.core.output_for_window(window).map_or_else(
                || state.core.active_workspace(),
                |o| state.core.active_workspace_on(o),
            );
            Ok(WindowManageRequest::Unstash {
                window: Some(window),
                workspace: Some(workspace),
            })
        }
        LiveWindowAction::MoveWorkspace { workspace } => Ok(WindowManageRequest::MoveWorkspace {
            window: Some(window),
            workspace: Some(workspace),
        }),
        LiveWindowAction::MoveOutput { output_id } => Ok(WindowManageRequest::MoveOutput {
            window: Some(window),
            output: Some(parse_output_id(output_id)?),
        }),
    }
}

fn translate_desktop_action(
    action: LiveDesktopAction,
) -> Result<DesktopManageRequest, ActionError> {
    match action {
        LiveDesktopAction::SetLayout { output_id, layout } => Ok(DesktopManageRequest::SetLayout {
            output: Some(parse_output_id(output_id)?),
            layout: Some(layout),
        }),
        LiveDesktopAction::CycleLayout { output_id } => Ok(DesktopManageRequest::CycleLayout {
            output: Some(parse_output_id(output_id)?),
        }),
        LiveDesktopAction::SwitchWorkspace {
            output_id,
            workspace,
        } => Ok(DesktopManageRequest::SwitchWorkspace {
            output: Some(parse_output_id(output_id)?),
            workspace: Some(workspace),
        }),
        LiveDesktopAction::OverviewOpen => Ok(DesktopManageRequest::OverviewOpen),
        LiveDesktopAction::OverviewClose { confirm } => {
            Ok(DesktopManageRequest::OverviewClose { confirm })
        }
        LiveDesktopAction::OverviewToggle => Ok(DesktopManageRequest::OverviewToggle),
        LiveDesktopAction::OverviewSetFilter { filter } => {
            Ok(DesktopManageRequest::OverviewSetFilter { filter })
        }
        LiveDesktopAction::OverviewMoveSelection { direction } => {
            Ok(DesktopManageRequest::OverviewMoveSelection {
                direction: parse_direction(&direction)?,
            })
        }
        LiveDesktopAction::LauncherShow => Ok(DesktopManageRequest::LauncherOpen),
        LiveDesktopAction::LauncherClose => Ok(DesktopManageRequest::LauncherClose),
        LiveDesktopAction::LauncherToggle => Ok(DesktopManageRequest::LauncherToggle),
    }
}

pub(super) struct WindowManageParams {
    pub(super) window_id: u64,
    pub(super) action: LiveWindowAction,
}

pub(super) struct InputPerformParams {
    pub(super) window_id: u64,
    pub(super) expected_revision: Option<u64>,
    pub(super) events: Vec<LiveInputEvent>,
}

pub(super) fn handle_window_manage(
    ctx: &ActiveContext<'_>,
    actions: &mut ActionChannel,
    state: &mut KylverState,
    params: WindowManageParams,
) -> LiveEvent {
    let WindowManageParams { window_id, action } = params;
    if let Err(err) = ctx.require_cap("window_manage") {
        return action_error_event(err);
    }
    let window = WindowId(window_id);
    let build = (|| -> Result<(WindowManageGrant, WindowManageRequest), ActionError> {
        let output_id = state
            .core
            .output_for_window(window)
            .ok_or_else(|| ActionError::new(ErrorCode::NotFound, "window not found"))?;
        validate_live_output(state, output_id)?;
        let (kind, surface) = window_kind_and_surface(state, window)?;
        let grant = WindowManageGrant {
            grant: ctx.grant,
            window,
            surface_id: surface.id(),
            structural_revision: state.structural_revision,
            output_id,
            output_epoch: u64::from(state.output_management.serial()),
            expected_focus: state.core.focused_window(),
            kind,
            deadline: ctx.deadline,
        };
        let req = translate_window_action(state, window, action)?;
        Ok((grant, req))
    })();
    let (grant, req) = match build {
        Ok(pair) => pair,
        Err(err) => return action_error_event(err),
    };
    actions.grant_window_manage(grant);
    let result = actions.handle_window_manage(state, req);
    actions.clear_window_manage();
    if result.is_ok() {
        state.needs_redraw = true;
    }
    result.map_or_else(action_error_event, action_reply_to_event)
}

pub(super) fn handle_desktop_manage(
    ctx: &ActiveContext<'_>,
    actions: &mut ActionChannel,
    state: &mut KylverState,
    action: LiveDesktopAction,
) -> LiveEvent {
    if let Err(err) = ctx.require_cap("desktop_manage") {
        return action_error_event(err);
    }
    let req = match translate_desktop_action(action) {
        Ok(req) => req,
        Err(err) => return action_error_event(err),
    };
    let grant = DesktopManageGrant {
        grant: ctx.grant,
        structural_revision: state.structural_revision,
        output_epoch: u64::from(state.output_management.serial()),
        allowed_outputs: enabled_independent_output_ids(state),
        deadline: ctx.deadline,
    };
    actions.grant_desktop_manage(grant);
    let result = actions.handle_desktop_manage(state, req);
    actions.clear_desktop_manage();
    if result.is_ok() {
        state.needs_redraw = true;
    }
    result.map_or_else(action_error_event, action_reply_to_event)
}

fn build_input_grant(
    ctx: &ActiveContext<'_>,
    state: &KylverState,
    window: WindowId,
) -> Result<InputPerformGrant, ActionError> {
    let output_id = state
        .core
        .output_for_window(window)
        .ok_or_else(|| ActionError::new(ErrorCode::NotFound, "window not found"))?;
    validate_live_output(state, output_id)?;
    let (kind, surface) = window_kind_and_surface(state, window)?;
    Ok(InputPerformGrant {
        grant: ctx.grant,
        window,
        surface_id: surface.id(),
        kind,
        structural_revision: state.structural_revision,
        output_id,
        output_epoch: u64::from(state.output_management.serial()),
        expected_content_seq: None,
        deadline: ctx.deadline,
    })
}

fn prepare_input_grant(
    ctx: &ActiveContext<'_>,
    actions: &mut ActionChannel,
    state: &mut KylverState,
    window: WindowId,
) -> Result<InputPerformGrant, ActionError> {
    let grant = build_input_grant(ctx, state, window)?;
    if actions.has_held_for_other(&grant.surface_id) {
        return Err(ActionError::new(
            ErrorCode::RequestConflict,
            "cannot switch input target while keys or buttons are held",
        ));
    }
    Ok(grant)
}

pub(super) fn handle_input_perform(
    ctx: &ActiveContext<'_>,
    actions: &mut ActionChannel,
    state: &mut KylverState,
    params: InputPerformParams,
) -> LiveEvent {
    let InputPerformParams {
        window_id,
        expected_revision,
        events,
    } = params;
    if let Err(err) = ctx.require_cap("foreground_input") {
        return action_error_event(err);
    }
    if expected_revision.is_some_and(|expected| state.structural_revision != expected) {
        actions.release_held_inputs(state);
        return error_event(ErrorCode::StaleTarget, "structural revision changed");
    }
    if events.len() == 1 && matches!(events.first(), Some(LiveInputEvent::ReleaseAll)) {
        actions.release_held_inputs(state);
        return action_reply_to_event(ActionReply {
            structural_revision: state.structural_revision,
            window_id: Some(window_id),
            delivered_events: 1,
            ..ActionReply::default()
        });
    }
    let grant = match prepare_input_grant(ctx, actions, state, WindowId(window_id)) {
        Ok(grant) => grant,
        Err(err) => {
            actions.release_held_inputs(state);
            return action_error_event(err);
        }
    };
    actions.grant_input_perform(grant);
    let result = actions.handle_live_input_perform(state, events, ctx.peer_alive);
    if result.is_ok() {
        state.needs_redraw = true;
    }
    result.map_or_else(action_error_event, action_reply_to_event)
}

pub(super) struct PendingCapture {
    pub(super) rx: mpsc::Receiver<LiveCaptureOutcome>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for PendingCapture {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

pub(super) fn queue_capture_window(
    ctx: &ActiveContext<'_>,
    state: &mut KylverState,
    window_id: u64,
    region_px: Option<[u32; 4]>,
) -> Result<PendingCapture, ActionError> {
    ctx.require_cap("capture")?;
    if state.core.is_locked() {
        return Err(ActionError::new(
            ErrorCode::SessionLocked,
            "session is locked",
        ));
    }
    if state.capture_blocked() {
        return Err(ActionError::new(
            ErrorCode::ProtectedSurface,
            "capture is blocked by protected surface",
        ));
    }
    if state.headless_mode {
        return Err(ActionError::new(
            ErrorCode::Blocked,
            "headless backend has no real pixel readback",
        ));
    }
    let window = WindowId(window_id);
    let (_kind, surface) = window_kind_and_surface(state, window)?;
    if state
        .core
        .window(window)
        .is_none_or(kylver_core::WindowState::is_hidden)
    {
        return Err(ActionError::new(ErrorCode::Blocked, "window is hidden"));
    }
    let geom = resolve_window_geometry(state, window)
        .ok_or_else(|| ActionError::new(ErrorCode::Blocked, "window has no capturable geometry"))?;
    let (_spec, base_crop) = unrotated_window_render_target(&geom);
    validate_live_capture_crop(base_crop, region_px)
        .map_err(|(code, msg)| ActionError::new(code, msg))?;

    let (tx, rx) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    state.capture.queue_live_capture(PendingLiveCapture {
        window_id: window,
        region_px,
        expected_surface: surface.id(),
        expected_revision: state.structural_revision,
        frame_seq: surface_content_commit_seq(&surface),
        max_bytes: LIVE_MAX_CAPTURE_BYTES,
        cancelled: Arc::clone(&cancelled),
        tx,
    });
    state.needs_redraw = true;
    Ok(PendingCapture { rx, cancelled })
}

#[derive(Clone, Eq, PartialEq)]
struct SettledKey {
    revision: u64,
    visual_bounds: Option<[i32; 4]>,
    desired_bounds: Option<[i32; 4]>,
    frame_seq: Option<u64>,
}

pub(super) struct PendingWait {
    window_id: Option<WindowId>,
    stable_duration: Duration,
    deadline: Instant,
    stable_since: Option<Instant>,
    last_key: Option<SettledKey>,
}

impl PendingWait {
    pub(super) fn new(
        window_id: Option<u64>,
        stable_ms: u64,
        timeout_ms: u64,
    ) -> Result<Self, ActionError> {
        if timeout_ms > MAX_WAIT_TIMEOUT_MS {
            return Err(ActionError::new(
                ErrorCode::InvalidArgument,
                format!("timeout_ms must be at most {MAX_WAIT_TIMEOUT_MS}"),
            ));
        }
        Ok(Self {
            window_id: window_id.map(WindowId),
            stable_duration: Duration::from_millis(stable_ms),
            deadline: Instant::now() + Duration::from_millis(timeout_ms),
            stable_since: None,
            last_key: None,
        })
    }

    pub(super) fn poll(&mut self, state: &KylverState) -> Option<LiveEvent> {
        let now = Instant::now();
        if let Some(wid) = self.window_id {
            let Some(win_state) = state.core.window(wid) else {
                return Some(error_event(ErrorCode::NotFound, "window not found"));
            };
            let visual = state
                .visual_pose(wid)
                .unwrap_or_else(|| win_state.desired_pose.clone());
            let frame_seq = state
                .windows
                .get(&wid)
                .and_then(|m| m.wl_surface())
                .map(|s| surface_content_commit_seq(&s));
            let animating = state.reconciler.is_window_geometry_animating(wid);
            let desired_bounds = logical_bounds(&win_state.desired_pose);
            let visual_bounds = logical_bounds(&visual);
            if animating || visual_bounds != desired_bounds {
                self.stable_since = None;
                self.last_key = None;
                return self.check_timeout(now);
            }
            let key = SettledKey {
                revision: state.structural_revision,
                visual_bounds: Some(visual_bounds),
                desired_bounds: Some(desired_bounds),
                frame_seq,
            };
            return self.advance(now, key, frame_seq);
        }

        if state.reconciler.is_animating() {
            self.stable_since = None;
            self.last_key = None;
            return self.check_timeout(now);
        }
        let key = SettledKey {
            revision: state.structural_revision,
            visual_bounds: None,
            desired_bounds: None,
            frame_seq: None,
        };
        self.advance(now, key, None)
    }

    fn advance(
        &mut self,
        now: Instant,
        key: SettledKey,
        frame_seq: Option<u64>,
    ) -> Option<LiveEvent> {
        if self.last_key.as_ref() != Some(&key) {
            let revision = key.revision;
            self.last_key = Some(key);
            self.stable_since = Some(now);
            if self.stable_duration.is_zero() {
                return Some(LiveEvent::Settled {
                    structural_revision: revision,
                    frame_seq,
                });
            }
            return self.check_timeout(now);
        }
        if let Some(since) = self.stable_since
            && now.duration_since(since) >= self.stable_duration
        {
            return Some(LiveEvent::Settled {
                structural_revision: key.revision,
                frame_seq,
            });
        }
        self.check_timeout(now)
    }

    fn check_timeout(&self, now: Instant) -> Option<LiveEvent> {
        (now >= self.deadline)
            .then(|| error_event(ErrorCode::Timeout, "timed out waiting for settled scene"))
    }
}
