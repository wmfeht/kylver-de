// SPDX-License-Identifier: MIT

mod dispatch;
mod snapshot;
#[cfg(test)]
mod tests;

use std::io::{ErrorKind, Write};
use std::num::NonZeroU64;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{ErrorCode, read_frame, write_frame};
use kylver_protocol::ipc::broker::{
    TrustedExecutable,
    live::{
        LIVE_FRAME_BYTES, LIVE_MAX_CAPTURE_BYTES, LIVE_PROTOCOL_VERSION, LiveEvent, LiveRequest,
        create_sealed_memfd, is_connected_stream_socket, is_valid_session_id, receive_live_frame,
        send_live_event_with_fd, validate_capabilities, validate_duration_s,
    },
    scene::HANDSHAKE,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use super::actions::ActionChannel;
use crate::capture::LiveCaptureOutcome;
use crate::state::KylverState;
use dispatch::{
    ActiveContext, InputPerformParams, PendingCapture, PendingWait, WindowManageParams,
    action_error_event, error_event,
};
use snapshot::{build_desktop_snapshot, enabled_independent_output_ids};

const MAX_PENDING_CONNS: usize = 4;

fn send_event(peer: &mut UnixStream, event: &LiveEvent) -> bool {
    let mut frame = Vec::new();
    write_frame(&mut frame, event, LIVE_FRAME_BYTES).is_ok()
        && peer.write(&frame).is_ok_and(|n| n == frame.len())
}

fn client_socket_alive(fd: &OwnedFd) -> bool {
    matches!(
        poll(
            &mut [PollFd::new(fd, PollFlags::RDHUP)],
            Some(&Timespec::default()),
        ),
        Ok(0)
    )
}

fn peer_authenticated(peer: &UnixStream, executable: &TrustedExecutable) -> bool {
    executable.authenticates(peer)
}

struct FrameReader {
    buf: Vec<u8>,
    client_fd: Option<OwnedFd>,
}

impl FrameReader {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            client_fd: None,
        }
    }

    fn needs_initial_fd_read(&self, allow_fd: bool) -> bool {
        self.buf.is_empty() && allow_fd && self.client_fd.is_none()
    }

    // A stream recvmsg can coalesce a descriptor-bearing write with earlier plain bytes.
    fn read_initial_byte(&mut self, peer: &UnixStream) -> Result<bool, ()> {
        let mut first = [0_u8; 1];
        match receive_live_frame(peer, &mut first) {
            Ok((0, _)) => Err(()),
            Ok((n, fd)) => {
                self.client_fd = fd;
                self.buf.extend_from_slice(&first[..n]);
                Ok(true)
            }
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                Ok(false)
            }
            Err(_) => Err(()),
        }
    }

    fn read_more(&mut self, peer: &UnixStream, buf: &mut [u8]) -> Result<Option<usize>, ()> {
        let space = LIVE_FRAME_BYTES
            .saturating_sub(self.buf.len())
            .min(buf.len());
        if space == 0 {
            return if self.buf.contains(&b'\n') {
                Ok(None)
            } else {
                Err(())
            };
        }
        match receive_live_frame(peer, &mut buf[..space]) {
            Ok((0, _)) | Ok((_, Some(_))) => Err(()),
            Ok((n, None)) => Ok(Some(n)),
            Err(err) if err.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(err) if err.kind() == ErrorKind::Interrupted => Ok(Some(0)),
            Err(_) => Err(()),
        }
    }

    fn read_chunk(&mut self, peer: &UnixStream, allow_fd: bool) -> Result<bool, ()> {
        if self.buf.contains(&b'\n') {
            return Ok(true);
        }
        if self.needs_initial_fd_read(allow_fd) && !self.read_initial_byte(peer)? {
            return Ok(false);
        }
        let mut temp = [0_u8; 4096];
        loop {
            match self.read_more(peer, &mut temp) {
                Ok(Some(n)) => {
                    self.buf.extend_from_slice(&temp[..n]);
                    if self.buf.contains(&b'\n') {
                        return Ok(true);
                    }
                }
                Ok(None) => return Ok(self.buf.contains(&b'\n')),
                Err(()) if self.buf.contains(&b'\n') => return Ok(true),
                Err(()) => return Err(()),
            }
        }
    }

    fn next_request(&mut self) -> Result<Option<(LiveRequest, Option<OwnedFd>)>, ErrorCode> {
        let Some(nl) = self.buf.iter().position(|&b| b == b'\n') else {
            return Ok(None);
        };
        let drained = self.buf.drain(..=nl).collect::<Vec<u8>>();
        let fd = self.client_fd.take();
        let mut frame = drained.as_slice();
        let request = read_frame::<LiveRequest>(&mut frame, LIVE_FRAME_BYTES)
            .map_err(|err| match err {
                kylver_protocol::automation::FrameError::TooLarge => ErrorCode::FrameTooLarge,
                _ => ErrorCode::MalformedFrame,
            })?
            .ok_or(ErrorCode::MalformedFrame)?;
        if !frame.is_empty() {
            return Err(ErrorCode::MalformedFrame);
        }
        Ok(Some((request, fd)))
    }
}

struct ActivationSpec {
    version: u32,
    session_id: String,
    grant: NonZeroU64,
    capabilities: Vec<String>,
    duration_s: u64,
}

impl ActivationSpec {
    fn validate(&self) -> Result<Duration, (ErrorCode, &'static str)> {
        if self.version != LIVE_PROTOCOL_VERSION {
            return Err((
                ErrorCode::UnsupportedVersion,
                "unsupported live protocol version",
            ));
        }
        if !is_valid_session_id(&self.session_id) {
            return Err((ErrorCode::InvalidArgument, "invalid session_id"));
        }
        validate_capabilities(&self.capabilities)
            .map_err(|msg| (ErrorCode::InvalidArgument, msg))?;
        let secs = validate_duration_s(self.duration_s)
            .map_err(|msg| (ErrorCode::InvalidArgument, msg))?;
        Ok(Duration::from_secs(secs))
    }
}

fn validate_client_fd(client_fd: Option<OwnedFd>) -> Result<OwnedFd, (ErrorCode, &'static str)> {
    let Some(fd) = client_fd.filter(|fd| is_connected_stream_socket(fd.as_fd())) else {
        return Err((ErrorCode::Denied, "connected client socket fd is required"));
    };
    if !client_socket_alive(&fd) {
        return Err((ErrorCode::Denied, "client socket is already disconnected"));
    }
    Ok(fd)
}

fn validate_session_state(
    state: &KylverState,
    badge_in_use: bool,
) -> Result<(), (ErrorCode, &'static str)> {
    if state.core.is_locked() {
        return Err((ErrorCode::SessionLocked, "session is locked"));
    }
    if state.capture_blocked() {
        return Err((ErrorCode::ProtectedSurface, "protected surface is visible"));
    }
    if badge_in_use || state.broker_activity {
        return Err((
            ErrorCode::Blocked,
            "a live session or STOP badge is already active",
        ));
    }
    Ok(())
}

struct ReadyCapture {
    width: u32,
    height: u32,
    png_bytes: Vec<u8>,
    frame_seq: u64,
    structural_revision: u64,
}

struct PendingConn {
    peer: UnixStream,
    reader: FrameReader,
    deadline: Instant,
}

enum SessionPhase {
    AwaitingBadge { deadline: Instant },
    Active,
}

pub(super) struct LivePollCtx<'a> {
    pub(super) listener: &'a UnixListener,
    pub(super) executable: &'a TrustedExecutable,
    pub(super) actions: &'a mut ActionChannel,
    pub(super) state: &'a mut KylverState,
    pub(super) other_badge_active: bool,
}

struct RequestEnv<'a> {
    executable: &'a TrustedExecutable,
    actions: &'a mut ActionChannel,
    state: &'a mut KylverState,
}

struct LiveSession {
    peer: UnixStream,
    reader: FrameReader,
    client_fd: OwnedFd,
    grant: NonZeroU64,
    capabilities: Vec<String>,
    badge_epoch: NonZeroU64,
    deadline: Instant,
    phase: SessionPhase,
    pending_capture: Option<PendingCapture>,
    pending_wait: Option<PendingWait>,
}

impl LiveSession {
    fn environment_revoke_reason(&self, state: &KylverState) -> Option<&'static str> {
        if state.core.is_locked() {
            return Some("session_locked");
        }
        if state.capture_blocked() {
            return Some("protected_surface");
        }
        if state.broker_badge_epoch() != Some(self.badge_epoch) {
            return Some("badge_lost");
        }
        None
    }

    fn deadline_revoke_reason(&self) -> Option<&'static str> {
        let now = Instant::now();
        if matches!(self.phase, SessionPhase::AwaitingBadge { deadline } if now >= deadline) {
            return Some("badge_presentation_timeout");
        }
        (now >= self.deadline).then_some("duration_expired")
    }

    fn revoke_reason(
        &self,
        state: &KylverState,
        executable: &TrustedExecutable,
    ) -> Option<&'static str> {
        if !peer_authenticated(&self.peer, executable) {
            return Some("broker_disconnected");
        }
        if !client_socket_alive(&self.client_fd) {
            return Some("client_disconnected");
        }
        self.environment_revoke_reason(state)
            .or_else(|| self.deadline_revoke_reason())
    }

    fn is_presented(&self, state: &KylverState) -> bool {
        matches!(self.phase, SessionPhase::Active)
            && state.broker_badge_epoch() == Some(self.badge_epoch)
            && state.broker_badge_presented()
    }

    fn promote_if_presented(&mut self, state: &KylverState) -> Result<bool, ()> {
        let awaiting = matches!(self.phase, SessionPhase::AwaitingBadge { .. });
        if !awaiting || !state.broker_badge_presented() {
            return Ok(false);
        }
        if state.broker_badge_epoch() != Some(self.badge_epoch) {
            return Ok(false);
        }
        let output_count =
            u32::try_from(enabled_independent_output_ids(state).len()).unwrap_or(u32::MAX);
        let event = LiveEvent::Presented {
            activity: self.grant,
            output_count,
        };
        if !send_event(&mut self.peer, &event) {
            return Err(());
        }
        self.phase = SessionPhase::Active;
        Ok(true)
    }

    fn send_capture_ready(&mut self, capture: ReadyCapture) -> bool {
        let fd = match create_sealed_memfd(
            "kylver-live-capture",
            &capture.png_bytes,
            LIVE_MAX_CAPTURE_BYTES,
        ) {
            Ok(fd) => fd,
            Err(err) => {
                return send_event(
                    &mut self.peer,
                    &error_event(ErrorCode::Internal, format!("memfd creation failed: {err}")),
                );
            }
        };
        let event = LiveEvent::CaptureReady {
            width: capture.width,
            height: capture.height,
            byte_len: capture.png_bytes.len() as u64,
            frame_seq: capture.frame_seq,
            structural_revision: capture.structural_revision,
        };
        send_live_event_with_fd(&self.peer, &event, fd.as_fd()).is_ok()
    }

    fn poll_capture(&mut self, state: &KylverState) -> Result<bool, &'static str> {
        let Some(pending) = self.pending_capture.take() else {
            return Ok(false);
        };
        match pending.rx.try_recv() {
            Ok(LiveCaptureOutcome::Ready {
                width,
                height,
                png_bytes,
                frame_seq,
                structural_revision,
            }) => {
                if state.capture_blocked() || !self.is_presented(state) {
                    let msg = "capture blocked before delivery";
                    let _ = send_event(
                        &mut self.peer,
                        &error_event(ErrorCode::ProtectedSurface, msg),
                    );
                    return Ok(true);
                }
                if !self.send_capture_ready(ReadyCapture {
                    width,
                    height,
                    png_bytes,
                    frame_seq,
                    structural_revision,
                }) {
                    return Err("broker_disconnected");
                }
                Ok(true)
            }
            Ok(LiveCaptureOutcome::Failed { code, message }) => {
                let _ = send_event(&mut self.peer, &error_event(code, message));
                Ok(true)
            }
            Err(TryRecvError::Empty) => {
                self.pending_capture = Some(pending);
                Ok(false)
            }
            Err(TryRecvError::Disconnected) => {
                let msg = "capture worker disconnected";
                let _ = send_event(&mut self.peer, &error_event(ErrorCode::Internal, msg));
                Ok(true)
            }
        }
    }

    fn poll_wait(&mut self, state: &KylverState) -> bool {
        let Some(mut wait) = self.pending_wait.take() else {
            return false;
        };
        if let Some(event) = wait.poll(state) {
            let _ = send_event(&mut self.peer, &event);
            return true;
        }
        self.pending_wait = Some(wait);
        false
    }

    fn drain_requests(&mut self, env: &mut RequestEnv<'_>) -> Result<bool, &'static str> {
        if self.reader.read_chunk(&self.peer, false).is_err() {
            return Err("broker_disconnected");
        }
        let mut changed = false;
        loop {
            let request = match self.reader.next_request() {
                Ok(Some((req, None))) => req,
                Ok(Some((_, Some(_)))) => {
                    let err = error_event(ErrorCode::MalformedFrame, "unexpected attached fd");
                    let _ = send_event(&mut self.peer, &err);
                    continue;
                }
                Ok(None) => return Ok(changed),
                Err(code) => {
                    let _ =
                        send_event(&mut self.peer, &error_event(code, "malformed live request"));
                    return Err("malformed_frame");
                }
            };
            changed = true;
            if let Some(reason) = dispatch_session_request(self, request, env) {
                return Err(reason);
            }
        }
    }
}

fn check_request_envelope(
    session: &LiveSession,
    request: &LiveRequest,
) -> Result<(), (ErrorCode, &'static str)> {
    if request.version() != LIVE_PROTOCOL_VERSION {
        return Err((
            ErrorCode::UnsupportedVersion,
            "unsupported live protocol version",
        ));
    }
    if request.grant() != session.grant {
        return Err((
            ErrorCode::Denied,
            "grant does not match active live session",
        ));
    }
    if matches!(request, LiveRequest::ActivateSession { .. }) {
        return Err((ErrorCode::Blocked, "a live session is already active"));
    }
    Ok(())
}

fn start_capture(
    pending_capture: &mut Option<PendingCapture>,
    ctx: &ActiveContext<'_>,
    state: &mut KylverState,
    target: (u64, Option<[u32; 4]>),
) -> Option<LiveEvent> {
    if pending_capture.is_some() {
        return Some(error_event(
            ErrorCode::RequestConflict,
            "a capture request is already in flight",
        ));
    }
    match dispatch::queue_capture_window(ctx, state, target.0, target.1) {
        Ok(pending) => {
            *pending_capture = Some(pending);
            None
        }
        Err(err) => Some(action_error_event(err)),
    }
}

fn start_wait(
    pending_wait: &mut Option<PendingWait>,
    ctx: &ActiveContext<'_>,
    state: &KylverState,
    params: (Option<u64>, u64, u64),
) -> Option<LiveEvent> {
    if let Err(err) = ctx.require_cap("inspect") {
        return Some(action_error_event(err));
    }
    if pending_wait.is_some() {
        return Some(error_event(
            ErrorCode::RequestConflict,
            "a wait_settled request is already in flight",
        ));
    }
    match PendingWait::new(params.0, params.1, params.2) {
        Ok(mut wait) => match wait.poll(state) {
            Some(ready) => Some(ready),
            None => {
                *pending_wait = Some(wait);
                None
            }
        },
        Err(err) => Some(action_error_event(err)),
    }
}

fn run_manage_or_input(
    ctx: &ActiveContext<'_>,
    env: &mut RequestEnv<'_>,
    request: LiveRequest,
) -> Option<LiveEvent> {
    match request {
        LiveRequest::WindowManage {
            window_id, action, ..
        } => Some(dispatch::handle_window_manage(
            ctx,
            env.actions,
            env.state,
            WindowManageParams { window_id, action },
        )),
        LiveRequest::DesktopManage { action, .. } => Some(dispatch::handle_desktop_manage(
            ctx,
            env.actions,
            env.state,
            action,
        )),
        LiveRequest::InputPerform {
            window_id,
            expected_revision,
            events,
            ..
        } => Some(dispatch::handle_input_perform(
            ctx,
            env.actions,
            env.state,
            InputPerformParams {
                window_id,
                expected_revision,
                events,
            },
        )),
        _ => None,
    }
}

fn dispatch_active_op(
    session: &mut LiveSession,
    request: LiveRequest,
    env: &mut RequestEnv<'_>,
) -> Option<LiveEvent> {
    let alive = || {
        client_socket_alive(&session.client_fd) && peer_authenticated(&session.peer, env.executable)
    };
    let ctx = ActiveContext {
        grant: session.grant,
        capabilities: &session.capabilities,
        deadline: session.deadline,
        peer_alive: &alive,
    };
    match request {
        LiveRequest::DesktopSnapshot { .. } => Some(
            ctx.require_cap("inspect")
                .map_or_else(action_error_event, |()| {
                    LiveEvent::Snapshot(build_desktop_snapshot(env.state))
                }),
        ),
        LiveRequest::CaptureWindow {
            window_id,
            region_px,
            ..
        } => start_capture(
            &mut session.pending_capture,
            &ctx,
            env.state,
            (window_id, region_px),
        ),
        LiveRequest::WaitSettled {
            window_id,
            stable_ms,
            timeout_ms,
            ..
        } => start_wait(
            &mut session.pending_wait,
            &ctx,
            env.state,
            (window_id, stable_ms, timeout_ms),
        ),
        other => run_manage_or_input(&ctx, env, other),
    }
}

fn dispatch_session_request(
    session: &mut LiveSession,
    request: LiveRequest,
    env: &mut RequestEnv<'_>,
) -> Option<&'static str> {
    if let Err((code, msg)) = check_request_envelope(session, &request) {
        let _ = send_event(&mut session.peer, &error_event(code, msg));
        return None;
    }
    if matches!(request, LiveRequest::RevokeSession { .. }) {
        return Some("revoked_by_broker");
    }
    if !session.is_presented(env.state) {
        let err = error_event(ErrorCode::Blocked, "STOP badge is not yet presented");
        let _ = send_event(&mut session.peer, &err);
        return None;
    }
    if let Some(event) = dispatch_active_op(session, request, env) {
        let _ = send_event(&mut session.peer, &event);
    }
    None
}

#[derive(Default)]
pub(super) struct LiveChannel {
    pending: Vec<PendingConn>,
    session: Option<LiveSession>,
}

impl LiveChannel {
    pub(super) fn shows_badge(&self) -> bool {
        self.session.is_some()
    }

    pub(super) fn needs_poll(&self) -> bool {
        self.session.is_some()
    }

    pub(super) fn active(&self) -> bool {
        self.session.is_some() || !self.pending.is_empty()
    }

    pub(super) fn revoke(&mut self, reason: &str) -> bool {
        let Some(mut session) = self.session.take() else {
            return false;
        };
        let _ = send_event(
            &mut session.peer,
            &LiveEvent::Revoked {
                reason: reason.to_owned(),
            },
        );
        true
    }

    pub(super) fn poll(&mut self, ctx: LivePollCtx<'_>) -> bool {
        let mut changed = self.poll_active_session(ctx.executable, ctx.actions, ctx.state);
        self.accept(ctx.listener, ctx.executable);
        changed |= self.poll_pending(ctx.executable, ctx.state, ctx.other_badge_active);
        changed
    }

    fn accept(&mut self, listener: &UnixListener, executable: &TrustedExecutable) {
        for _ in 0..MAX_PENDING_CONNS {
            let Ok((peer, _)) = listener.accept() else {
                break;
            };
            if self.pending.len() >= MAX_PENDING_CONNS {
                break;
            }
            if peer.set_nonblocking(true).is_ok() && executable.authenticates(&peer) {
                self.pending.push(PendingConn {
                    peer,
                    reader: FrameReader::new(),
                    deadline: Instant::now() + HANDSHAKE,
                });
            }
        }
    }

    fn poll_pending(
        &mut self,
        executable: &TrustedExecutable,
        state: &mut KylverState,
        other_badge_active: bool,
    ) -> bool {
        let mut changed = false;
        for idx in (0..self.pending.len()).rev() {
            if !self.pending_ready_to_read(idx, executable) {
                continue;
            }
            let conn = self.pending.swap_remove(idx);
            changed |= self.handle_pending_conn(conn, state, other_badge_active);
        }
        changed
    }

    fn pending_ready_to_read(&mut self, idx: usize, executable: &TrustedExecutable) -> bool {
        let expired = Instant::now() >= self.pending[idx].deadline;
        if expired || !peer_authenticated(&self.pending[idx].peer, executable) {
            self.pending.swap_remove(idx);
            return false;
        }
        let read = {
            let conn = &mut self.pending[idx];
            conn.reader.read_chunk(&conn.peer, true)
        };
        match read {
            Ok(true) => true,
            Ok(false) => false,
            Err(()) => {
                self.pending.swap_remove(idx);
                false
            }
        }
    }

    fn handle_pending_conn(
        &mut self,
        mut conn: PendingConn,
        state: &mut KylverState,
        other_badge_active: bool,
    ) -> bool {
        let (request, client_fd) = match conn.reader.next_request() {
            Ok(Some(pair)) => pair,
            Ok(None) => return false,
            Err(code) => {
                let _ = send_event(&mut conn.peer, &error_event(code, "malformed live request"));
                return false;
            }
        };
        let LiveRequest::ActivateSession {
            version,
            session_id,
            grant,
            capabilities,
            duration_s,
        } = request
        else {
            let _ = send_event(
                &mut conn.peer,
                &error_event(ErrorCode::Denied, "no active live session"),
            );
            return false;
        };
        let spec = ActivationSpec {
            version,
            session_id,
            grant,
            capabilities,
            duration_s,
        };
        self.activate_session(state, conn, (spec, client_fd, other_badge_active))
    }

    fn activate_session(
        &mut self,
        state: &mut KylverState,
        mut conn: PendingConn,
        (spec, client_fd, other_badge_active): (ActivationSpec, Option<OwnedFd>, bool),
    ) -> bool {
        let badge_in_use = self.session.is_some() || other_badge_active;
        let checked = spec
            .validate()
            .and_then(|duration| Ok((duration, validate_client_fd(client_fd)?)))
            .and_then(|pair| {
                validate_session_state(state, badge_in_use)?;
                Ok(pair)
            });
        let (duration, client_fd) = match checked {
            Ok(pair) => pair,
            Err((code, msg)) => {
                let _ = send_event(&mut conn.peer, &error_event(code, msg));
                return false;
            }
        };
        state.set_broker_activity(true);
        let Some(badge_epoch) = state.broker_badge_epoch() else {
            if !other_badge_active {
                state.set_broker_activity(false);
            }
            let msg = "STOP badge cannot be presented on this backend or output configuration";
            let _ = send_event(&mut conn.peer, &error_event(ErrorCode::Blocked, msg));
            return false;
        };
        let now = Instant::now();
        self.session = Some(LiveSession {
            peer: conn.peer,
            reader: conn.reader,
            client_fd,
            grant: spec.grant,
            capabilities: spec.capabilities,
            badge_epoch,
            deadline: now + duration,
            phase: SessionPhase::AwaitingBadge {
                deadline: now + HANDSHAKE,
            },
            pending_capture: None,
            pending_wait: None,
        });
        state.needs_redraw = true;
        true
    }

    fn poll_active_session(
        &mut self,
        executable: &TrustedExecutable,
        actions: &mut ActionChannel,
        state: &mut KylverState,
    ) -> bool {
        let reason = self
            .session
            .as_ref()
            .and_then(|session| session.revoke_reason(state, executable));
        if let Some(reason) = reason {
            actions.revoke_and_release(state);
            self.revoke(reason);
            state.needs_redraw = true;
            return true;
        }
        self.advance_active_session(executable, actions, state)
    }

    fn advance_active_session(
        &mut self,
        executable: &TrustedExecutable,
        actions: &mut ActionChannel,
        state: &mut KylverState,
    ) -> bool {
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        let mut changed = match session.promote_if_presented(state) {
            Ok(promoted) => promoted,
            Err(()) => {
                actions.revoke_and_release(state);
                self.session = None;
                state.needs_redraw = true;
                return true;
            }
        };
        match session.poll_capture(state) {
            Ok(cap_changed) => changed |= cap_changed,
            Err(reason) => {
                actions.revoke_and_release(state);
                self.revoke(reason);
                state.needs_redraw = true;
                return true;
            }
        }
        changed |= session.poll_wait(state);
        let mut env = RequestEnv {
            executable,
            actions,
            state,
        };
        match session.drain_requests(&mut env) {
            Ok(drained) => changed || drained,
            Err(reason) => {
                env.actions.revoke_and_release(env.state);
                env.state.needs_redraw = true;
                self.revoke(reason);
                true
            }
        }
    }
}
