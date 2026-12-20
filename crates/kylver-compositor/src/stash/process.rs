// SPDX-License-Identifier: MIT

use rustix::process::{Pid, PidfdFlags, pidfd_open};
use smithay::reexports::rustix::event::{PollFd, PollFlags, Timespec, poll as rustix_poll};
use std::{
    fs,
    os::fd::{BorrowedFd, OwnedFd},
};

/// Returns `true` strictly when `unit` is a dedicated per-application `systemd --user` scope or
/// service (`app-*.scope` or `app-*.service`) that is safe to freeze atomically.
///
/// Always rejects shared session scopes (`session-*.scope`), compositor/shell/portal units, slices,
/// and malformed unit strings.
#[must_use]
pub fn is_isolated_app_systemd_unit(unit: &str) -> bool {
    let trimmed = unit.trim();
    if malformed_unit(trimmed) || protected_unit(&trimmed.to_ascii_lowercase()) {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("app-") else {
        return false;
    };
    if let Some(stem) = rest.strip_suffix(".scope") {
        !stem.is_empty()
    } else if let Some(stem) = rest.strip_suffix(".service") {
        !stem.is_empty()
    } else {
        false
    }
}

fn malformed_unit(unit: &str) -> bool {
    unit.is_empty()
        || unit.contains('/')
        || unit
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
}

fn protected_unit(lower: &str) -> bool {
    ["session-", "user@", "dbus-", "xdg-desktop-portal"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
        || matches!(
            lower,
            "init.scope" | "kylver.service" | "kylver-shell.service" | "kylver-portal.service"
        )
        || lower.contains("kylver-shell")
        || lower.contains("kylver-portal")
        || lower.ends_with(".slice")
}

/// Extracts the leaf systemd unit name (e.g. `"app-firefox-1234.scope"`) from `/proc/<pid>/cgroup`.
///
/// Handles hybrid cgroup v1+v2 hosts safely: prefers the unified cgroup v2 (`0::`) hierarchy line
/// first, skips root-only lines (`/`), and falls back to v1 hierarchy lines if no v2 line yields
/// a `.scope` or `.service` unit.
#[must_use]
pub fn parse_systemd_unit_from_cgroup(cgroup_contents: &str) -> Option<String> {
    let extract_unit = |path: &str| -> Option<String> {
        let leaf = path
            .trim()
            .rsplit('/')
            .find(|segment| !segment.is_empty())?;
        (leaf.ends_with(".scope") || leaf.ends_with(".service")).then(|| leaf.to_owned())
    };

    // Pass 1: prefer the unified cgroup v2 (`0::...`) entry.
    for line in cgroup_contents.lines() {
        if let Some(path) = line.strip_prefix("0::")
            && let Some(unit) = extract_unit(path)
        {
            return Some(unit);
        }
    }

    // Pass 2: fallback to legacy cgroup v1 lines, skipping empty/root-only paths cleanly.
    for line in cgroup_contents.lines() {
        let Some(path) = line.splitn(3, ':').nth(2) else {
            continue;
        };
        if let Some(unit) = extract_unit(path) {
            return Some(unit);
        }
    }
    None
}

/// Opens a non-blocking Linux `pidfd` for `pid` using safe `rustix::process::pidfd_open`.
#[must_use]
pub fn open_pidfd(pid: u32) -> Option<OwnedFd> {
    let raw_pid = i32::try_from(pid).ok()?;
    let pid_obj = Pid::from_raw(raw_pid)?;
    pidfd_open(pid_obj, PidfdFlags::NONBLOCK).ok()
}

/// Returns `true` if `pidfd` still refers to a live (non-exited) process.
///
/// On Linux, a `pidfd` becomes readable (`POLLIN`) once the referenced process exits.
#[must_use]
pub fn is_pidfd_alive(pidfd: BorrowedFd<'_>) -> bool {
    let mut fds = [PollFd::new(&pidfd, PollFlags::IN)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    match rustix_poll(&mut fds, Some(&zero)) {
        Ok(0) => true,
        Ok(_) => {
            let revents = fds[0].revents();
            !revents.intersects(PollFlags::IN | PollFlags::ERR | PollFlags::NVAL)
        }
        Err(_) => false,
    }
}

/// Parses a `/proc/<pid>/stat` line and returns `true` when the process state is `'R'` (running /
/// runnable on CPU).
#[must_use]
pub fn proc_stat_is_running_state(stat_line: &str) -> bool {
    let Some(after_comm) = stat_line.rfind(')') else {
        return false;
    };
    stat_line
        .get(after_comm + 1..)
        .and_then(|rest| rest.trim_start().chars().next())
        == Some('R')
}

/// Inspects `/proc/<pid>` to detect whether the process has an open foreground PTY (`/dev/pts/*`)
/// or an actively running (`R`) child task, preventing `FreezeUnit` from freezing active shell
/// sessions or background build/agent workloads.
#[must_use]
pub fn process_has_active_pty_or_child_workload(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    has_open_pty(pid) || has_running_child(pid)
}

fn has_open_pty(pid: u32) -> bool {
    let Ok(entries) = fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    entries.flatten().take(32).any(|entry| {
        fs::read_link(entry.path())
            .is_ok_and(|target| target.to_string_lossy().starts_with("/dev/pts/"))
    })
}

fn has_running_child(pid: u32) -> bool {
    let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
        return false;
    };
    tasks.flatten().take(64).any(|task| {
        fs::read_to_string(task.path().join("children")).is_ok_and(|children| {
            children
                .split_whitespace()
                .take(64)
                .filter_map(|child| child.parse::<u32>().ok())
                .any(child_is_running)
        })
    })
}

fn child_is_running(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| proc_stat_is_running_state(&stat))
}
