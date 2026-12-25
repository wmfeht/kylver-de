// SPDX-License-Identifier: MIT

use std::ffi::CString;
use std::fs::File;
use std::io::{self, ErrorKind, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::num::NonZeroU64;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, fcntl_get_seals, fstat, memfd_create};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketType, getpeername, getsockname, recvmsg,
    sendmsg, sockopt,
};
use serde::{Deserialize, Serialize};

use crate::automation::{ErrorCode, write_frame};

#[cfg(test)]
mod tests;

pub const LIVE_PROTOCOL_VERSION: u32 = 1;
pub const LIVE_FRAME_BYTES: usize = 65536;
pub const LIVE_MAX_CAPTURE_BYTES: usize = 16 * 1024 * 1024;
pub const LIVE_MAX_CAPABILITIES: usize = 16;
pub const LIVE_MAX_DURATION_S: u64 = 3600;
pub const LIVE_DEFAULT_DURATION_S: u64 = 120;
pub const LIVE_ALLOWED_CAPABILITIES: &[&str] = &[
    "inspect",
    "capture",
    "window_manage",
    "desktop_manage",
    "foreground_input",
    "semantic_act",
    "audio.inspect",
    "audio.set_muted",
];

const REQUIRED_CAPTURE_SEALS: SealFlags = SealFlags::SEAL
    .union(SealFlags::SHRINK)
    .union(SealFlags::GROW)
    .union(SealFlags::WRITE);

#[must_use]
pub fn path(control: &Path) -> PathBuf {
    let mut name = super::readiness_path(control).into_os_string();
    name.push(".live");
    name.into()
}

#[must_use]
pub fn live_channel_socket_path(control: &Path) -> PathBuf {
    path(control)
}

pub fn validate_capabilities(capabilities: &[String]) -> Result<(), &'static str> {
    if capabilities.is_empty() {
        return Err("capabilities must not be empty");
    }
    if capabilities.len() > LIVE_MAX_CAPABILITIES {
        return Err("too many capabilities requested");
    }
    for (index, cap) in capabilities.iter().enumerate() {
        if !LIVE_ALLOWED_CAPABILITIES.contains(&cap.as_str()) {
            return Err("unknown capability requested");
        }
        if capabilities[..index].iter().any(|seen| seen == cap) {
            return Err("duplicate capability requested");
        }
    }
    Ok(())
}

pub fn validate_duration_s(duration_s: u64) -> Result<u64, &'static str> {
    if duration_s == 0 || duration_s > LIVE_MAX_DURATION_S {
        return Err("duration_s must be between 1 and 3600");
    }
    Ok(duration_s)
}

pub fn normalize_isolation(raw: &str) -> Result<&'static str, &'static str> {
    match raw {
        "sandboxed" => Ok("sandboxed"),
        "local-unconfined" => Ok("local-unconfined"),
        _ => Err("isolation must be 'sandboxed' or 'local-unconfined'"),
    }
}

#[must_use]
pub fn is_valid_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && !session_id.starts_with('.')
        && session_id.len() <= 128
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LivePointerButton {
    Primary,
    Secondary,
    Middle,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LiveWindowAction {
    Focus,
    Close,
    ToggleFloat,
    Stash,
    Unstash,
    MoveWorkspace { workspace: u32 },
    MoveOutput { output_id: u64 },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LiveDesktopAction {
    SetLayout { output_id: u64, layout: String },
    CycleLayout { output_id: u64 },
    SwitchWorkspace { output_id: u64, workspace: u32 },
    OverviewOpen,
    OverviewClose { confirm: bool },
    OverviewToggle,
    OverviewSetFilter { filter: String },
    OverviewMoveSelection { direction: String },
    LauncherShow,
    LauncherClose,
    LauncherToggle,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum LiveInputEvent {
    Text {
        text: String,
    },
    Key {
        key: String,
        mods: Vec<String>,
    },
    PointerMove {
        x: f64,
        y: f64,
    },
    PointerClick {
        x: f64,
        y: f64,
        button: LivePointerButton,
        count: u8,
    },
    PointerScroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    PointerDrag {
        from: [f64; 2],
        to: [f64; 2],
        button: LivePointerButton,
    },
    KeyDown {
        key: String,
        mods: Vec<String>,
    },
    KeyUp {
        key: String,
        mods: Vec<String>,
    },
    PointerDown {
        x: f64,
        y: f64,
        button: LivePointerButton,
    },
    PointerUp {
        x: f64,
        y: f64,
        button: LivePointerButton,
    },
    ReleaseAll,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum LiveRequest {
    ActivateSession {
        version: u32,
        session_id: String,
        grant: NonZeroU64,
        capabilities: Vec<String>,
        duration_s: u64,
    },
    DesktopSnapshot {
        version: u32,
        grant: NonZeroU64,
    },
    WindowManage {
        version: u32,
        grant: NonZeroU64,
        window_id: u64,
        action: LiveWindowAction,
    },
    DesktopManage {
        version: u32,
        grant: NonZeroU64,
        action: LiveDesktopAction,
    },
    InputPerform {
        version: u32,
        grant: NonZeroU64,
        window_id: u64,
        expected_revision: Option<u64>,
        events: Vec<LiveInputEvent>,
    },
    CaptureWindow {
        version: u32,
        grant: NonZeroU64,
        window_id: u64,
        region_px: Option<[u32; 4]>,
    },
    WaitSettled {
        version: u32,
        grant: NonZeroU64,
        window_id: Option<u64>,
        stable_ms: u64,
        timeout_ms: u64,
    },
    RevokeSession {
        version: u32,
        grant: NonZeroU64,
    },
}

impl LiveRequest {
    const fn header(&self) -> (u32, NonZeroU64) {
        match self {
            Self::ActivateSession { version, grant, .. }
            | Self::DesktopSnapshot { version, grant }
            | Self::WindowManage { version, grant, .. }
            | Self::DesktopManage { version, grant, .. }
            | Self::InputPerform { version, grant, .. }
            | Self::CaptureWindow { version, grant, .. }
            | Self::WaitSettled { version, grant, .. }
            | Self::RevokeSession { version, grant } => (*version, *grant),
        }
    }

    #[must_use]
    pub const fn version(&self) -> u32 {
        self.header().0
    }

    #[must_use]
    pub const fn grant(&self) -> NonZeroU64 {
        self.header().1
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveOutputInfo {
    pub id: u64,
    pub name: String,
    pub bounds_logical: [i32; 4],
    pub usable_bounds_logical: [i32; 4],
    pub scale_120: u32,
    pub transform: u8,
    pub active_workspace: u32,
    pub layout: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveWindowInfo {
    pub id: u64,
    pub pid: u32,
    pub app_id: String,
    pub title: String,
    pub workspace: u32,
    pub output_id: u64,
    pub bounds_logical: [i32; 4],
    pub visual_bounds_logical: [i32; 4],
    pub floating: bool,
    pub stashed: bool,
    pub focused: bool,
    pub modal_parent: Option<u64>,
    pub xwayland: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveOverviewInfo {
    pub filter: String,
    pub visible_windows: Vec<u64>,
    pub selected_window: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveDesktopSnapshot {
    pub structural_revision: u64,
    pub output_epoch: u64,
    pub outputs: Vec<LiveOutputInfo>,
    pub windows: Vec<LiveWindowInfo>,
    pub focused_window: Option<u64>,
    pub keyboard_owner: Option<u64>,
    pub pointer_target: Option<u64>,
    pub blocking_modal: Option<u64>,
    pub overview_state: Option<LiveOverviewInfo>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveActionResult {
    pub ok: bool,
    pub structural_revision: u64,
    pub window_id: Option<u64>,
    pub workspace: Option<u32>,
    pub output_id: Option<u64>,
    pub floating: Option<bool>,
    pub stashed: Option<bool>,
    pub close_requested: bool,
    pub layout: Option<String>,
    pub overview_active: Option<bool>,
    pub overview_filter: Option<String>,
    pub overview_selected: Option<u64>,
    pub delivered_events: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum LiveEvent {
    Presented {
        activity: NonZeroU64,
        output_count: u32,
    },
    Snapshot(LiveDesktopSnapshot),
    ActionResult(LiveActionResult),
    CaptureReady {
        width: u32,
        height: u32,
        byte_len: u64,
        frame_seq: u64,
        structural_revision: u64,
    },
    Settled {
        structural_revision: u64,
        frame_seq: Option<u64>,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
    Revoked {
        reason: String,
    },
}

#[must_use]
pub fn is_connected_stream_socket(fd: BorrowedFd<'_>) -> bool {
    sockopt::socket_type(fd) == Ok(SocketType::STREAM)
        && getpeername(fd).is_ok_and(|peer| peer.is_some())
}

#[must_use]
pub fn is_named_stream_socket(fd: BorrowedFd<'_>) -> bool {
    is_connected_stream_socket(fd)
        && getsockname(fd)
            .and_then(SocketAddrUnix::try_from)
            .is_ok_and(|addr| addr.path_bytes().is_some())
}

pub fn create_sealed_memfd(name: &str, bytes: &[u8], max_bytes: usize) -> io::Result<OwnedFd> {
    if bytes.len() > max_bytes {
        return Err(ErrorKind::InvalidInput.into());
    }
    let cname = CString::new(name).map_err(|_| ErrorKind::InvalidInput)?;
    let fd = memfd_create(&cname, MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
    let file = File::from(fd);
    file.write_all_at(bytes, 0)?;
    let fd = OwnedFd::from(file);
    fcntl_add_seals(&fd, REQUIRED_CAPTURE_SEALS)?;
    Ok(fd)
}

pub fn is_sealed_memfd_within(fd: BorrowedFd<'_>, max_bytes: u64) -> io::Result<u64> {
    let seals = fcntl_get_seals(fd)?;
    if !seals.contains(REQUIRED_CAPTURE_SEALS) {
        return Err(ErrorKind::InvalidData.into());
    }
    let stat = fstat(fd)?;
    if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::RegularFile {
        return Err(ErrorKind::InvalidData.into());
    }
    let size = u64::try_from(stat.st_size).map_err(|_| ErrorKind::InvalidData)?;
    if size > max_bytes {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(size)
}

pub fn send_live_request_with_fd(
    peer: impl AsFd,
    request: &LiveRequest,
    fd: BorrowedFd<'_>,
) -> io::Result<()> {
    if request.version() != LIVE_PROTOCOL_VERSION {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut frame = Vec::new();
    write_frame(&mut frame, request, LIVE_FRAME_BYTES).map_err(io::Error::other)?;
    send_frame_with_fd(peer, &frame, fd)
}

pub fn send_live_event_with_fd(
    peer: impl AsFd,
    event: &LiveEvent,
    fd: BorrowedFd<'_>,
) -> io::Result<()> {
    let mut frame = Vec::new();
    write_frame(&mut frame, event, LIVE_FRAME_BYTES).map_err(io::Error::other)?;
    send_frame_with_fd(peer, &frame, fd)
}

pub fn send_frame_with_fd(peer: impl AsFd, frame: &[u8], fd: BorrowedFd<'_>) -> io::Result<()> {
    if frame.is_empty() || frame.len() > LIVE_FRAME_BYTES {
        return Err(ErrorKind::InvalidInput.into());
    }
    let descriptors = [fd];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(&descriptors)) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let sent = sendmsg(
        peer,
        &[IoSlice::new(frame)],
        &mut control,
        SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
    )?;
    if sent != frame.len() {
        return Err(ErrorKind::WriteZero.into());
    }
    Ok(())
}

pub fn receive_live_frame(
    peer: impl AsFd,
    bytes: &mut [u8],
) -> io::Result<(usize, Option<OwnedFd>)> {
    if bytes.is_empty() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let msg = recvmsg(
        peer,
        &mut [IoSliceMut::new(bytes)],
        &mut control,
        RecvFlags::DONTWAIT | RecvFlags::CMSG_CLOEXEC,
    )?;
    let mut messages = control.drain();
    if msg
        .flags
        .intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC)
    {
        for message in messages {
            drop(message);
        }
        return Err(ErrorKind::InvalidData.into());
    }
    let Some(message) = messages.next() else {
        return Ok((msg.bytes, None));
    };
    let RecvAncillaryMessage::ScmRights(mut rights) = message else {
        return Err(ErrorKind::InvalidData.into());
    };
    let fd = rights.next().ok_or(ErrorKind::InvalidData)?;
    if rights.next().is_some() || messages.next().is_some() {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok((msg.bytes, Some(fd)))
}
