// SPDX-License-Identifier: MIT

use std::{
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

use rustix::{
    net::sockopt::socket_peercred,
    process::{Uid, getuid},
};
use tracing::{debug, info, warn};

use super::{resolve_shell_binary, spawn::resolve_shell_binary_with};
use crate::{shell_supervisor::ShellOwnershipMode, state::ClientState};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalShellTrustConfig {
    pub expected_uid: Uid,
    pub expected_exe: PathBuf,
    pub allow_dynamic_resolve: bool,
    pub require_systemd_unit: Option<String>,
}

impl ExternalShellTrustConfig {
    #[must_use]
    pub fn for_current_user(binary_hint: Option<&Path>) -> Self {
        let env_bin = std::env::var_os("KYLVER_SHELL_BIN").map(PathBuf::from);
        let invocation_id = std::env::var_os("INVOCATION_ID");
        Self::for_current_user_with(binary_hint, env_bin.as_deref(), invocation_id.as_deref())
    }

    pub(super) fn for_current_user_with(
        binary_hint: Option<&Path>,
        env_bin: Option<&Path>,
        invocation_id: Option<&std::ffi::OsStr>,
    ) -> Self {
        let has_env_bin = env_bin.is_some_and(|v| !v.as_os_str().is_empty());
        let allow_dynamic_resolve = binary_hint.is_none() && !has_env_bin;
        let require_systemd_unit = invocation_id
            .filter(|v| !v.is_empty())
            .map(|_| "kylver-shell.service".to_owned());
        Self {
            expected_uid: getuid(),
            expected_exe: resolve_shell_binary(binary_hint),
            allow_dynamic_resolve,
            require_systemd_unit,
        }
    }
}

pub(super) fn effective_expected_exe(
    trust: &ExternalShellTrustConfig,
    current_exe: Option<&Path>,
    home: Option<&Path>,
) -> PathBuf {
    if trust.allow_dynamic_resolve {
        resolve_shell_binary_with(None, None, current_exe, home)
    } else {
        trust.expected_exe.clone()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustRejectionReason {
    PeerCredUnavailable,
    MissingPeerPid,
    UidMismatch { actual: u32, expected: u32 },
    ProcExeUnavailable { pid: i32 },
    DeletedExecutable { exe: PathBuf },
    CanonicalizationFailed { path: PathBuf },
    ExecutableMismatch { actual: PathBuf, expected: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustDecision {
    TrustedShell { pid: i32, exe: PathBuf },
    Untrusted { reason: TrustRejectionReason },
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

    let current_exe = std::env::current_exe().ok();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let expected_exe = effective_expected_exe(trust, current_exe.as_deref(), home.as_deref());
    let Ok(expected_exe_canon) = canonicalize_expected_exe(&expected_exe) else {
        return TrustDecision::Untrusted {
            reason: TrustRejectionReason::CanonicalizationFailed { path: expected_exe },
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
