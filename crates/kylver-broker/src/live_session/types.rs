// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Instant;

use kylver_protocol::automation::ErrorCode;
use kylver_protocol::ipc::broker::TrustedExecutable;
use kylver_protocol::ipc::broker::live::path as live_socket_path;
use kylver_protocol::ipc::default_socket_path;
use zbus::Address;

use crate::consent::live::LiveConsentError;
use crate::images::ImageError;
use crate::live_client::LiveClientError;

#[derive(Clone, Debug)]
pub struct LiveEndpoints {
    pub dbus_address: Address,
    pub shell_exe: PathBuf,
    pub compositor_socket: PathBuf,
    pub compositor_exe: Option<PathBuf>,
}

impl LiveEndpoints {
    pub fn from_environment() -> Option<Self> {
        let broker = std::env::current_exe().ok()?;
        let dbus_address = Address::session().ok()?;
        let shell_exe = broker.with_file_name("kylver-shell");
        let compositor_socket = live_socket_path(&default_socket_path());
        Some(Self {
            dbus_address,
            shell_exe,
            compositor_socket,
            compositor_exe: None,
        })
    }

    pub(super) fn resolve_compositor(&self) -> Option<TrustedExecutable> {
        TrustedExecutable::sibling("kylver", self.compositor_exe.as_deref())
    }
}

pub struct LiveOpenRequest<'a> {
    pub client: &'a UnixStream,
    pub session_id: &'a str,
    pub isolation: &'a str,
    pub capabilities: &'a [String],
    pub deadline: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveError {
    Revoked,
    Code(ErrorCode),
    Image(ErrorCode, Option<(usize, usize)>),
}

impl From<ErrorCode> for LiveError {
    fn from(code: ErrorCode) -> Self {
        Self::Code(code)
    }
}

impl LiveError {
    pub fn from_consent(err: LiveConsentError) -> Self {
        match err {
            LiveConsentError::Revoked => Self::Revoked,
            LiveConsentError::Denied => Self::Code(ErrorCode::Denied),
            LiveConsentError::StaleTarget => Self::Code(ErrorCode::StaleTarget),
            LiveConsentError::InvalidArgument => Self::Code(ErrorCode::InvalidArgument),
            LiveConsentError::Unavailable => Self::Code(ErrorCode::Unavailable),
        }
    }

    pub fn from_client(err: LiveClientError) -> Self {
        match err {
            LiveClientError::Revoked(_) => Self::Revoked,
            LiveClientError::Timeout => Self::Code(ErrorCode::Timeout),
            LiveClientError::Protocol(code, _) => Self::Code(code),
            LiveClientError::Transport => Self::Code(ErrorCode::Unavailable),
        }
    }

    pub fn from_image(err: ImageError) -> Self {
        match err {
            ImageError::Code(ErrorCode::Revoked) => Self::Revoked,
            ImageError::Code(code) => Self::Code(code),
            ImageError::Size { bytes, limit } => {
                Self::Image(ErrorCode::ImageTooLarge, Some((bytes, limit)))
            }
        }
    }
}

pub struct LiveMuteResult {
    pub changed: bool,
    pub muted: bool,
    pub volume_pct: u32,
}
