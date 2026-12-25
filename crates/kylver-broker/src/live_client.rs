// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::ErrorKind;
use std::num::NonZeroU64;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{ErrorCode, write_frame};
use kylver_protocol::ipc::broker::TrustedExecutable;
use kylver_protocol::ipc::broker::live::{
    LIVE_FRAME_BYTES, LIVE_MAX_CAPTURE_BYTES, LIVE_PROTOCOL_VERSION, LiveActionResult,
    LiveDesktopAction, LiveDesktopSnapshot, LiveEvent, LiveInputEvent, LiveRequest,
    LiveWindowAction, is_sealed_memfd_within, receive_live_frame, send_live_request_with_fd,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::{SendFlags, send};

#[cfg(test)]
mod tests;

const PRESENT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const REVOKE_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Clone, Debug)]
pub struct ActivateInit {
    pub session_id: String,
    pub grant: NonZeroU64,
    pub capabilities: Vec<String>,
    pub duration_s: u64,
    pub deadline: Instant,
}

pub struct InputPerformParams {
    pub window_id: u64,
    pub expected_revision: Option<u64>,
    pub events: Vec<LiveInputEvent>,
}

pub struct WaitSettledParams {
    pub window_id: Option<u64>,
    pub stable_ms: u64,
    pub timeout_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturePayload {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub frame_seq: u64,
    pub structural_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveClientError {
    Revoked(String),
    Timeout,
    Protocol(ErrorCode, String),
    Transport,
}

pub struct LiveCompositorClient {
    stream: UnixStream,
    compositor: TrustedExecutable,
    grant: NonZeroU64,
    buffer: Vec<u8>,
    pending_fd: Option<OwnedFd>,
    revoked_reason: Option<String>,
    late_settled: usize,
}

impl Drop for LiveCompositorClient {
    fn drop(&mut self) {
        self.revoke();
    }
}

impl LiveCompositorClient {
    pub fn activate(
        socket: &Path,
        compositor: TrustedExecutable,
        client_fd: BorrowedFd<'_>,
        init: ActivateInit,
    ) -> Result<(Self, NonZeroU64, u32), LiveClientError> {
        let now = Instant::now();
        if now >= init.deadline {
            return Err(LiveClientError::Revoked("deadline_expired".into()));
        }
        let stream = UnixStream::connect(socket).map_err(|_| LiveClientError::Transport)?;
        stream
            .set_nonblocking(true)
            .map_err(|_| LiveClientError::Transport)?;
        if !compositor.authenticates(&stream) {
            return Err(LiveClientError::Revoked("untrusted_compositor".into()));
        }
        let grant = init.grant;
        let request = LiveRequest::ActivateSession {
            version: LIVE_PROTOCOL_VERSION,
            session_id: init.session_id,
            grant,
            capabilities: init.capabilities,
            duration_s: init.duration_s,
        };
        send_live_request_with_fd(&stream, &request, client_fd)
            .map_err(|_| LiveClientError::Transport)?;
        let mut client = Self {
            stream,
            compositor,
            grant,
            buffer: Vec::new(),
            pending_fd: None,
            revoked_reason: None,
            late_settled: 0,
        };
        let wait_until = init.deadline.min(now + PRESENT_TIMEOUT);
        let (event, fd) = client.recv_event(wait_until)?;
        drop(fd);
        match event {
            LiveEvent::Presented {
                activity,
                output_count,
            } => Ok((client, activity, output_count)),
            LiveEvent::Revoked { reason } => Err(client.mark_revoked(reason)),
            LiveEvent::Error { code, message } => Err(LiveClientError::Protocol(code, message)),
            _ => Err(client.mark_revoked("unexpected_activation_event".into())),
        }
    }

    pub const fn grant(&self) -> NonZeroU64 {
        self.grant
    }

    pub fn poll_revoked(&mut self) -> Option<String> {
        if let Some(reason) = &self.revoked_reason {
            return Some(reason.clone());
        }
        if !self.compositor.authenticates(&self.stream) {
            self.revoked_reason = Some("compositor_changed".into());
            return self.revoked_reason.clone();
        }
        loop {
            match self.try_read_chunk() {
                Ok(true) => {}
                Ok(false) => break,
                Err(reason) => {
                    self.revoked_reason = Some(reason);
                    return self.revoked_reason.clone();
                }
            }
        }
        self.drain_idle_events()
    }

    pub fn snapshot(&mut self, deadline: Instant) -> Result<LiveDesktopSnapshot, LiveClientError> {
        let req = LiveRequest::DesktopSnapshot {
            version: LIVE_PROTOCOL_VERSION,
            grant: self.grant,
        };
        let (event, fd) = self.exchange(&req, deadline.min(Instant::now() + REQUEST_TIMEOUT))?;
        drop(fd);
        match event {
            LiveEvent::Snapshot(snapshot) => Ok(snapshot),
            LiveEvent::Revoked { reason } => Err(self.mark_revoked(reason)),
            LiveEvent::Error { code, message } => Err(LiveClientError::Protocol(code, message)),
            _ => Err(LiveClientError::Transport),
        }
    }

    pub fn window_manage(
        &mut self,
        window_id: u64,
        action: LiveWindowAction,
        deadline: Instant,
    ) -> Result<LiveActionResult, LiveClientError> {
        let grant = self.grant;
        self.exchange_action(
            &LiveRequest::WindowManage {
                version: LIVE_PROTOCOL_VERSION,
                grant,
                window_id,
                action,
            },
            deadline,
        )
    }

    pub fn desktop_manage(
        &mut self,
        action: LiveDesktopAction,
        deadline: Instant,
    ) -> Result<LiveActionResult, LiveClientError> {
        let grant = self.grant;
        self.exchange_action(
            &LiveRequest::DesktopManage {
                version: LIVE_PROTOCOL_VERSION,
                grant,
                action,
            },
            deadline,
        )
    }

    pub fn input_perform(
        &mut self,
        params: InputPerformParams,
        deadline: Instant,
    ) -> Result<LiveActionResult, LiveClientError> {
        let grant = self.grant;
        self.exchange_action(
            &LiveRequest::InputPerform {
                version: LIVE_PROTOCOL_VERSION,
                grant,
                window_id: params.window_id,
                expected_revision: params.expected_revision,
                events: params.events,
            },
            deadline,
        )
    }

    pub fn capture_window(
        &mut self,
        window_id: u64,
        region_px: Option<[u32; 4]>,
        deadline: Instant,
    ) -> Result<CapturePayload, LiveClientError> {
        let req = LiveRequest::CaptureWindow {
            version: LIVE_PROTOCOL_VERSION,
            grant: self.grant,
            window_id,
            region_px,
        };
        let (event, fd) = self.exchange(&req, deadline.min(Instant::now() + REQUEST_TIMEOUT))?;
        match event {
            LiveEvent::CaptureReady {
                width,
                height,
                byte_len,
                frame_seq,
                structural_revision,
            } => {
                let fd = fd.ok_or(LiveClientError::Transport)?;
                let png = read_sealed_capture(fd, byte_len)?;
                Ok(CapturePayload {
                    png,
                    width,
                    height,
                    frame_seq,
                    structural_revision,
                })
            }
            LiveEvent::Revoked { reason } => Err(self.mark_revoked(reason)),
            LiveEvent::Error { code, message } => Err(LiveClientError::Protocol(code, message)),
            _ => Err(LiveClientError::Transport),
        }
    }

    pub fn wait_settled(
        &mut self,
        params: WaitSettledParams,
        deadline: Instant,
    ) -> Result<(u64, Option<u64>), LiveClientError> {
        let req = LiveRequest::WaitSettled {
            version: LIVE_PROTOCOL_VERSION,
            grant: self.grant,
            window_id: params.window_id,
            stable_ms: params.stable_ms,
            timeout_ms: params.timeout_ms,
        };
        let wait_limit = Duration::from_millis(params.timeout_ms.saturating_add(1000));
        let request_deadline = deadline.min(Instant::now() + wait_limit);
        let (event, fd) = match self.exchange(&req, request_deadline) {
            Ok(pair) => pair,
            Err(LiveClientError::Timeout) => {
                if Instant::now() < deadline {
                    self.late_settled = self.late_settled.saturating_add(1);
                    return Err(LiveClientError::Timeout);
                }
                return Err(self.mark_revoked("deadline_expired".into()));
            }
            Err(err) => return Err(err),
        };
        drop(fd);
        match event {
            LiveEvent::Settled {
                structural_revision,
                frame_seq,
            } => Ok((structural_revision, frame_seq)),
            LiveEvent::Revoked { reason } => Err(self.mark_revoked(reason)),
            LiveEvent::Error { code, message } => Err(LiveClientError::Protocol(code, message)),
            _ => Err(LiveClientError::Transport),
        }
    }

    pub fn revoke(&mut self) {
        if self.revoked_reason.is_some() {
            return;
        }
        self.revoked_reason = Some("broker_revoked".into());
        let req = LiveRequest::RevokeSession {
            version: LIVE_PROTOCOL_VERSION,
            grant: self.grant,
        };
        let _ = self.send_request(&req, Instant::now() + REVOKE_TIMEOUT);
    }

    fn exchange_action(
        &mut self,
        req: &LiveRequest,
        deadline: Instant,
    ) -> Result<LiveActionResult, LiveClientError> {
        let (event, fd) = self.exchange(req, deadline.min(Instant::now() + REQUEST_TIMEOUT))?;
        drop(fd);
        match event {
            LiveEvent::ActionResult(result) => Ok(result),
            LiveEvent::Revoked { reason } => Err(self.mark_revoked(reason)),
            LiveEvent::Error { code, message } => Err(LiveClientError::Protocol(code, message)),
            _ => Err(LiveClientError::Transport),
        }
    }

    fn exchange(
        &mut self,
        req: &LiveRequest,
        deadline: Instant,
    ) -> Result<(LiveEvent, Option<OwnedFd>), LiveClientError> {
        if let Some(reason) = self.poll_revoked() {
            return Err(LiveClientError::Revoked(reason));
        }
        let expect_settled = matches!(req, LiveRequest::WaitSettled { .. });
        if expect_settled && self.late_settled > 0 {
            return Err(self.mark_revoked("overlapping_wait_settled".into()));
        }
        self.send_request(req, deadline)
            .map_err(|err| self.revoke_on_non_wait_timeout(expect_settled, err))?;
        loop {
            let (event, fd) = self
                .recv_event(deadline)
                .map_err(|err| self.revoke_on_non_wait_timeout(expect_settled, err))?;
            if self.discard_if_stale_settled(expect_settled, &event) {
                continue;
            }
            return Ok((event, fd));
        }
    }

    fn revoke_on_non_wait_timeout(
        &mut self,
        expect_settled: bool,
        err: LiveClientError,
    ) -> LiveClientError {
        if !expect_settled && err == LiveClientError::Timeout {
            return self.mark_revoked("request_timeout".into());
        }
        err
    }

    fn discard_if_stale_settled(&mut self, expect_settled: bool, event: &LiveEvent) -> bool {
        if expect_settled || self.late_settled == 0 {
            return false;
        }
        if matches!(event, LiveEvent::Settled { .. }) {
            self.late_settled -= 1;
            return true;
        }
        false
    }

    fn send_request(
        &mut self,
        req: &LiveRequest,
        deadline: Instant,
    ) -> Result<(), LiveClientError> {
        let mut frame = Vec::new();
        write_frame(&mut frame, req, LIVE_FRAME_BYTES).map_err(|_| LiveClientError::Transport)?;
        let mut offset = 0;
        while offset < frame.len() {
            match send(
                &self.stream,
                &frame[offset..],
                SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
            ) {
                Ok(0) => return Err(self.mark_revoked("compositor_closed".into())),
                Ok(written) => offset += written,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    wait_poll(&self.stream, PollFlags::OUT, deadline)?;
                }
                Err(_) => return Err(self.mark_revoked("compositor_write_failed".into())),
            }
        }
        Ok(())
    }

    fn recv_event(
        &mut self,
        deadline: Instant,
    ) -> Result<(LiveEvent, Option<OwnedFd>), LiveClientError> {
        loop {
            if let Some(parsed) = self.pop_buffered_event()? {
                return Ok(parsed);
            }
            if !self.compositor.authenticates(&self.stream) {
                return Err(self.mark_revoked("compositor_changed".into()));
            }
            match self.try_read_chunk() {
                Ok(true) => continue,
                Ok(false) => wait_poll(&self.stream, PollFlags::IN | PollFlags::RDHUP, deadline)?,
                Err(reason) => return Err(self.mark_revoked(reason)),
            }
        }
    }

    fn try_read_chunk(&mut self) -> Result<bool, String> {
        let mut chunk = [0u8; 8192];
        match receive_live_frame(&self.stream, &mut chunk) {
            Ok((0, _)) => Err("compositor_closed".into()),
            Ok((n, fd)) => self.record_incoming_chunk(&chunk[..n], fd),
            Err(err) if err.kind() == ErrorKind::WouldBlock => Ok(false),
            Err(_) => Err("compositor_read_failed".into()),
        }
    }

    fn record_incoming_chunk(&mut self, bytes: &[u8], fd: Option<OwnedFd>) -> Result<bool, String> {
        if self.buffer.len().saturating_add(bytes.len()) > LIVE_FRAME_BYTES * 2 {
            return Err("frame_too_large".into());
        }
        if fd.is_some() && self.pending_fd.is_some() {
            return Err("unexpected_fd".into());
        }
        if let Some(fd) = fd {
            self.pending_fd = Some(fd);
        }
        self.buffer.extend_from_slice(bytes);
        Ok(true)
    }

    fn pop_buffered_event(
        &mut self,
    ) -> Result<Option<(LiveEvent, Option<OwnedFd>)>, LiveClientError> {
        let Some(pos) = self.buffer.iter().position(|&b| b == b'\n') else {
            if self.buffer.len() > LIVE_FRAME_BYTES {
                return Err(self.mark_revoked("frame_too_large".into()));
            }
            return Ok(None);
        };
        if pos + 1 > LIVE_FRAME_BYTES {
            return Err(self.mark_revoked("frame_too_large".into()));
        }
        let line: Vec<u8> = self.buffer.drain(..=pos).collect();
        let event: LiveEvent = serde_json::from_slice(&line)
            .map_err(|_| self.mark_revoked("malformed_frame".into()))?;
        let fd = self.pending_fd.take();
        Ok(Some((event, fd)))
    }

    fn drain_idle_events(&mut self) -> Option<String> {
        match self.pop_buffered_event() {
            Ok(Some((LiveEvent::Revoked { reason }, _))) => {
                self.revoked_reason = Some(reason);
                self.revoked_reason.clone()
            }
            Ok(Some((LiveEvent::Settled { .. }, _))) if self.late_settled > 0 => {
                self.late_settled -= 1;
                None
            }
            Ok(Some((_, _))) => {
                self.revoked_reason = Some("unexpected_event".into());
                self.revoked_reason.clone()
            }
            Ok(None) => None,
            Err(LiveClientError::Revoked(reason)) => Some(reason),
            Err(_) => {
                self.revoked_reason = Some("transport_error".into());
                self.revoked_reason.clone()
            }
        }
    }

    fn mark_revoked(&mut self, reason: String) -> LiveClientError {
        self.revoked_reason = Some(reason.clone());
        LiveClientError::Revoked(reason)
    }
}

fn wait_poll(
    stream: &UnixStream,
    flags: PollFlags,
    deadline: Instant,
) -> Result<(), LiveClientError> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or(LiveClientError::Timeout)?;
    let timeout = Timespec {
        tv_sec: i64::try_from(remaining.as_secs()).unwrap_or(i64::MAX),
        tv_nsec: i64::from(remaining.subsec_nanos()),
    };
    let mut fds = [PollFd::new(stream, flags)];
    let ready = poll(&mut fds, Some(&timeout)).map_err(|_| LiveClientError::Transport)?;
    if ready == 0 {
        return Err(LiveClientError::Timeout);
    }
    Ok(())
}

fn read_sealed_capture(fd: OwnedFd, byte_len: u64) -> Result<Vec<u8>, LiveClientError> {
    let limit = LIVE_MAX_CAPTURE_BYTES as u64;
    if byte_len == 0 || byte_len > limit {
        return Err(LiveClientError::Transport);
    }
    let sealed_len =
        is_sealed_memfd_within(fd.as_fd(), limit).map_err(|_| LiveClientError::Transport)?;
    if sealed_len != byte_len {
        return Err(LiveClientError::Transport);
    }
    let len = usize::try_from(byte_len).map_err(|_| LiveClientError::Transport)?;
    let mut bytes = vec![0u8; len];
    let file = File::from(fd);
    file.read_exact_at(&mut bytes, 0)
        .map_err(|_| LiveClientError::Transport)?;
    Ok(bytes)
}
