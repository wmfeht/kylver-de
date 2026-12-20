// SPDX-License-Identifier: MIT

//! Classify Wayland clients when the shell is supervised externally.

use std::{
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

use rustix::{
    net::sockopt::socket_peercred,
    process::{Uid, getuid},
};
use tracing::{debug, info, warn};

use super::resolve_shell_binary;
use crate::{shell_supervisor::ShellOwnershipMode, state::ClientState};

/// Verification policy used to authenticate an externally supervised `kylver-shell.service`
/// connection accepted on `WAYLAND_DISPLAY` in [`ShellOwnershipMode::ExternalSystemd`] mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalShellTrustConfig {
    /// Required Linux peer UID (must equal the compositor's own UID).
    pub expected_uid: Uid,
    /// Expected `kylver-shell` binary path (resolved & canonicalized for comparison against
    /// `/proc/<pid>/exe`).
    pub expected_exe: PathBuf,
    /// Optional systemd user unit name (e.g. `"kylver-shell.service"`) checked in
    /// `/proc/<pid>/cgroup`. Mismatches log a warning while UID + canonical executable equality
    /// remains mandatory.
    pub require_systemd_unit: Option<String>,
}

impl ExternalShellTrustConfig {
    /// Builds an [`ExternalShellTrustConfig`] for the current user's UID and resolved
    /// `kylver-shell` executable path.
    ///
    /// When `INVOCATION_ID` is present in the environment (running under `systemd --user`),
    /// enables advisory `/proc/<pid>/cgroup` checking for `"kylver-shell.service"`.
    #[must_use]
    pub fn for_current_user(binary_hint: Option<&Path>) -> Self {
        let require_systemd_unit = std::env::var_os("INVOCATION_ID")
            .filter(|v| !v.is_empty())
            .map(|_| "kylver-shell.service".to_owned());
        Self {
            expected_uid: getuid(),
            expected_exe: resolve_shell_binary(binary_hint),
            require_systemd_unit,
        }
    }
}

/// Structured reason an incoming Wayland peer was not granted trusted `kylver-shell` privileges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustRejectionReason {
    /// Failed to query `SO_PEERCRED` on the accepted Unix domain socket.
    PeerCredUnavailable,
    /// Kernel reported a non-positive peer PID in `SO_PEERCRED`.
    MissingPeerPid,
    /// Peer UID did not match the compositor's expected UID.
    UidMismatch {
        /// Peer UID reported by `SO_PEERCRED`.
        actual: u32,
        /// Required UID configured on the compositor.
        expected: u32,
    },
    /// Failed to read `/proc/<pid>/exe` for the connecting peer process.
    ProcExeUnavailable {
        /// Peer PID whose `/proc/<pid>/exe` symlink could not be read.
        pid: i32,
    },
    /// Peer executable was replaced or unlinked on disk (`/proc/<pid>/exe` ends with ` (deleted)`).
    DeletedExecutable {
        /// Raw symlink target read from `/proc/<pid>/exe`.
        exe: PathBuf,
    },
    /// Canonicalizing either the peer executable or expected `kylver-shell` path failed.
    CanonicalizationFailed {
        /// Path that failed canonicalization.
        path: PathBuf,
    },
    /// Canonical peer executable did not match the canonical expected `kylver-shell` binary.
    ExecutableMismatch {
        /// Canonical peer executable path.
        actual: PathBuf,
        /// Canonical expected `kylver-shell` path.
        expected: PathBuf,
    },
}

/// Result of authenticating an externally connecting Wayland client against
/// [`ExternalShellTrustConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustDecision {
    /// Client matched peer UID and canonical `kylver-shell` executable identity.
    TrustedShell {
        /// Verified OS process ID from `SO_PEERCRED`.
        pid: i32,
        /// Canonical executable path verified against `expected_exe`.
        exe: PathBuf,
    },
    /// Client did not satisfy external trusted-shell verification and remains unprivileged.
    Untrusted {
        /// Structured reason explaining why trust was not granted.
        reason: TrustRejectionReason,
    },
}

pub(super) struct PeerIdentity<'a> {
    pub pid: i32,
    pub uid: Uid,
    pub peer_exe_link: &'a Path,
}

pub(super) fn verify(
    peer: PeerIdentity<'_>,
    expected_uid: Uid,
    expected_exe_canon: &Path,
) -> TrustDecision {
    let PeerIdentity {
        pid,
        uid,
        peer_exe_link,
    } = peer;
    if uid != expected_uid {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::UidMismatch {
                actual: uid.as_raw(),
                expected: expected_uid.as_raw(),
            },
        };
    }

    if is_deleted_proc_exe(peer_exe_link) {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::DeletedExecutable {
                exe: peer_exe_link.to_path_buf(),
            },
        };
    }

    let Ok(peer_canon) = std::fs::canonicalize(peer_exe_link) else {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::CanonicalizationFailed {
                path: peer_exe_link.to_path_buf(),
            },
        };
    };

    if peer_canon != expected_exe_canon {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::ExecutableMismatch {
                actual: peer_canon,
                expected: expected_exe_canon.to_path_buf(),
            },
        };
    }

    TrustDecision::TrustedShell {
        pid,
        exe: peer_canon,
    }
}

/// Verifies whether an accepted Unix domain socket peer is the expected external
/// `kylver-shell.service` process using safe `rustix::net::sockopt::socket_peercred`,
/// `/proc/<pid>/exe` canonical path equality, and an advisory `/proc/<pid>/cgroup` unit check.
#[must_use]
pub fn verify_external_shell_peer(
    stream: &UnixStream,
    trust: &ExternalShellTrustConfig,
) -> TrustDecision {
    let Ok(ucred) = socket_peercred(stream) else {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::PeerCredUnavailable,
        };
    };

    let pid = ucred.pid.as_raw_pid();
    if pid <= 0 {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::MissingPeerPid,
        };
    }

    if ucred.uid != trust.expected_uid {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::UidMismatch {
                actual: ucred.uid.as_raw(),
                expected: trust.expected_uid.as_raw(),
            },
        };
    }

    let Ok(expected_exe_canon) = canonicalize_expected_exe(&trust.expected_exe) else {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::CanonicalizationFailed {
                path: trust.expected_exe.clone(),
            },
        };
    };

    let proc_exe_path = PathBuf::from(format!("/proc/{pid}/exe"));
    let Ok(peer_exe_link) = std::fs::read_link(&proc_exe_path) else {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::ProcExeUnavailable { pid },
        };
    };

    let decision = verify(
        PeerIdentity {
            pid,
            uid: ucred.uid,
            peer_exe_link: &peer_exe_link,
        },
        trust.expected_uid,
        &expected_exe_canon,
    );

    if let TrustDecision::TrustedShell { pid, .. } = &decision
        && let Some(expected_unit) = trust.require_systemd_unit.as_deref()
    {
        check_unit(*pid, expected_unit);
    }
    decision
}

fn check_unit(pid: i32, expected_unit: &str) {
    let cgroup_path = PathBuf::from(format!("/proc/{pid}/cgroup"));
    match std::fs::read_to_string(&cgroup_path) {
        Ok(contents) if cgroup_mentions_unit(&contents, expected_unit) => {}
        Ok(_) => {
            warn!(
                pid,
                expected_unit,
                "external kylver-shell peer matched UID and binary but cgroup did not contain expected systemd unit"
            );
        }
        Err(err) => {
            warn!(
                pid,
                expected_unit,
                error = %err,
                "failed to inspect /proc/<pid>/cgroup for external kylver-shell peer"
            );
        }
    }
}

/// Classifies an incoming Wayland client accepted on `WAYLAND_DISPLAY` according to the active
/// [`ShellOwnershipMode`] and optional [`ExternalShellTrustConfig`].
///
/// - In [`ShellOwnershipMode::CompositorOwned`] and [`ShellOwnershipMode::Disabled`], regular
///   `ListeningSocket` connections ALWAYS receive `ClientState::default()` (`is_trusted_shell =
///   false`).
/// - In [`ShellOwnershipMode::ExternalSystemd`], peers authenticated by
///   [`verify_external_shell_peer`] receive [`ClientState::trusted_external_shell`]; all other
///   clients receive `ClientState::default()`.
#[must_use]
pub fn classify_accepted_client(
    stream: &UnixStream,
    mode: ShellOwnershipMode,
    trust: Option<&ExternalShellTrustConfig>,
) -> ClientState {
    if mode != ShellOwnershipMode::ExternalSystemd {
        return ClientState::default();
    }
    let Some(trust) = trust else {
        warn!(
            "ExternalSystemd shell ownership active without ExternalShellTrustConfig; treating client as untrusted"
        );
        return ClientState::default();
    };
    match verify_external_shell_peer(stream, trust) {
        TrustDecision::TrustedShell { pid, exe } => {
            info!(
                pid,
                exe = %exe.display(),
                "authenticated external kylver-shell peer via SO_PEERCRED"
            );
            ClientState::trusted_external_shell(pid)
        }
        TrustDecision::Untrusted { reason } => {
            if let TrustRejectionReason::DeletedExecutable { ref exe } = reason {
                warn!(
                    exe = %exe.display(),
                    "rejected external shell peer running a deleted/upgraded executable; restart kylver.service and kylver-shell.service"
                );
            } else {
                debug!(?reason, "accepted regular (untrusted) Wayland client");
            }
            ClientState::default()
        }
    }
}

fn is_deleted_proc_exe(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().ends_with(b" (deleted)")
}

fn canonicalize_expected_exe(path: &Path) -> std::io::Result<PathBuf> {
    if path.components().count() == 1
        && let Some(path_env) = std::env::var_os("PATH")
    {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(path);
            if candidate.is_file() {
                return std::fs::canonicalize(candidate);
            }
        }
    }
    std::fs::canonicalize(path)
}

pub(super) fn cgroup_mentions_unit(cgroup_contents: &str, unit: &str) -> bool {
    cgroup_contents.lines().any(|line| {
        line.splitn(3, ':')
            .nth(2)
            .is_some_and(|path| path.split('/').any(|segment| segment == unit))
    })
}
