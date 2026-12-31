// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::expect::{basename, command_matches};

const MAX_PARENT_DEPTH: usize = 32;
const MAX_COMM_BYTES: usize = 128;
const MAX_STATUS_BYTES: usize = 16 * 1024;
const MAX_STAT_BYTES: usize = 4 * 1024;
const MAX_CMDLINE_BYTES: usize = 16 * 1024;
const MAX_ENVIRON_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolkitRequester {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

const EXACT_ONE_ENV_MARKERS: &[(&str, &str, &str)] = &[
    ("CLAUDECODE", "claude-code", "Claude Code"),
    ("ANTIGRAVITY_AGENT", "antigravity", "Antigravity"),
    ("OPENCODE", "opencode", "OpenCode"),
    ("CURSOR_AGENT", "cursor", "Cursor"),
];

const NON_EMPTY_ENV_MARKERS: &[(&str, &str, &str)] = &[
    ("CODEX_THREAD_ID", "codex", "Codex"),
    ("CODEX_SANDBOX", "codex", "Codex"),
];

#[must_use]
pub fn detect_pkexec_requester(
    program: Option<&str>,
    command_line: Option<&str>,
) -> Option<PolkitRequester> {
    let uid = rustix::process::getuid().as_raw();
    detect_pkexec_requester_in(Path::new("/proc"), uid, program, command_line)
}

#[must_use]
pub fn detect_pkexec_requester_in(
    proc_root: &Path,
    target_uid: u32,
    program: Option<&str>,
    command_line: Option<&str>,
) -> Option<PolkitRequester> {
    let program = program.map(str::trim).filter(|s| !s.is_empty());
    let command_line = command_line.map(str::trim).filter(|s| !s.is_empty());
    if program.is_none() && command_line.is_none() {
        return None;
    }

    let (_pkexec_pid, ppid) = find_matching_pkexec(proc_root, target_uid, program, command_line)?;
    walk_parent_chain(proc_root, target_uid, ppid)
}

fn find_matching_pkexec(
    proc_root: &Path,
    target_uid: u32,
    program: Option<&str>,
    command_line: Option<&str>,
) -> Option<(u32, u32)> {
    let entries = fs::read_dir(proc_root).ok()?;
    let mut best: Option<((u64, u32), u32)> = None;

    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let proc_dir = entry.path();
        if let Some((starttime, ppid)) =
            inspect_pkexec_candidate(&proc_dir, target_uid, program, command_line)
        {
            let key = (starttime, pid);
            if best.is_none_or(|(best_key, _)| key > best_key) {
                best = Some((key, ppid));
            }
        }
    }

    best.map(|((_, pid), ppid)| (pid, ppid))
}

fn inspect_pkexec_candidate(
    proc_dir: &Path,
    target_uid: u32,
    program: Option<&str>,
    command_line: Option<&str>,
) -> Option<(u64, u32)> {
    let comm_bytes = read_bounded(&proc_dir.join("comm"), MAX_COMM_BYTES)?;
    let comm = std::str::from_utf8(&comm_bytes).ok()?.trim();
    if comm != "pkexec" {
        return None;
    }

    // pkexec is setuid root, so compare real UID rather than effective UID.
    let status_bytes = read_bounded(&proc_dir.join("status"), MAX_STATUS_BYTES)?;
    let (real_uid, ppid) = parse_status_uid_ppid(&String::from_utf8_lossy(&status_bytes));
    if real_uid != Some(target_uid) {
        return None;
    }
    let ppid = ppid.filter(|&p| p > 0)?;

    let cmdline_bytes = read_bounded(&proc_dir.join("cmdline"), MAX_CMDLINE_BYTES)?;
    let args = parse_nul_utf8(&cmdline_bytes);
    let target_cmd = extract_pkexec_command(&args)?;
    if !command_matches(&target_cmd, program, command_line) {
        return None;
    }

    let starttime = read_bounded(&proc_dir.join("stat"), MAX_STAT_BYTES)
        .and_then(|bytes| parse_stat_starttime(&String::from_utf8_lossy(&bytes)))
        .unwrap_or(0);
    Some((starttime, ppid))
}

fn walk_parent_chain(
    proc_root: &Path,
    target_uid: u32,
    start_ppid: u32,
) -> Option<PolkitRequester> {
    let mut visited = HashSet::new();
    let mut current_pid = start_ppid;
    let mut env_match: Option<PolkitRequester> = None;

    for _ in 0..MAX_PARENT_DEPTH {
        if current_pid <= 1 || !visited.insert(current_pid) {
            break;
        }
        let proc_dir = proc_root.join(current_pid.to_string());
        let Some(status_bytes) = read_bounded(&proc_dir.join("status"), MAX_STATUS_BYTES) else {
            break;
        };
        let (real_uid, next_ppid) = parse_status_uid_ppid(&String::from_utf8_lossy(&status_bytes));
        if real_uid != Some(target_uid) {
            break;
        }

        if let Some((id, name)) = detect_process_agent(&proc_dir) {
            return match env_match {
                Some(ref matched) if matched.id != id => env_match,
                _ => Some(PolkitRequester {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    pid: Some(current_pid),
                }),
            };
        }

        if env_match.is_none()
            && let Some(environ_bytes) = read_bounded(&proc_dir.join("environ"), MAX_ENVIRON_BYTES)
            && let Some((id, name)) = detect_agent_from_env(&environ_bytes)
        {
            env_match = Some(PolkitRequester {
                id: id.to_owned(),
                name: name.to_owned(),
                pid: Some(current_pid),
            });
        }

        let Some(ppid) = next_ppid else {
            break;
        };
        current_pid = ppid;
    }

    env_match
}

fn detect_process_agent(proc_dir: &Path) -> Option<(&'static str, &'static str)> {
    let comm_hit = read_bounded(&proc_dir.join("comm"), MAX_COMM_BYTES).and_then(|bytes| {
        let comm = std::str::from_utf8(&bytes).ok()?.trim();
        agent_from_binary_name(comm)
    });
    if comm_hit.is_some() {
        return comm_hit;
    }
    let cmdline_bytes = read_bounded(&proc_dir.join("cmdline"), MAX_CMDLINE_BYTES)?;
    let args = parse_nul_utf8(&cmdline_bytes);
    let argv0 = args.first()?;
    agent_from_binary_name(basename(argv0))
}

fn agent_from_binary_name(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "claude" | "claude-code" => Some(("claude-code", "Claude Code")),
        "antigravity" | "antigravity-agent" => Some(("antigravity", "Antigravity")),
        "opencode" => Some(("opencode", "OpenCode")),
        "cursor-agent" => Some(("cursor", "Cursor")),
        "codex" => Some(("codex", "Codex")),
        "aider" => Some(("aider", "Aider")),
        _ => None,
    }
}

fn detect_agent_from_env(environ_bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    for entry in parse_nul_utf8(environ_bytes) {
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        for &(marker, id, name) in EXACT_ONE_ENV_MARKERS {
            if key == marker && value == "1" {
                return Some((id, name));
            }
        }
        for &(marker, id, name) in NON_EMPTY_ENV_MARKERS {
            if key == marker && !value.is_empty() {
                return Some((id, name));
            }
        }
    }
    None
}

fn extract_pkexec_command(args: &[&str]) -> Option<String> {
    let argv0 = args.first()?;
    if basename(argv0) != "pkexec" {
        return None;
    }
    let mut idx = 1;
    while idx < args.len() {
        let arg = args[idx];
        match arg {
            "--" => {
                idx += 1;
                break;
            }
            "--version" | "--help" => return None,
            "--disable-internal-agent" | "--keep-cwd" => idx += 1,
            "--user" => {
                idx += 2;
            }
            _ if arg.starts_with("--user=") => idx += 1,
            _ if arg.starts_with('-') => idx += 1,
            _ => break,
        }
    }
    let rest = args.get(idx..)?;
    if rest.is_empty() {
        return None;
    }
    let joined = rest.join(" ");
    let trimmed = joined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_status_uid_ppid(status: &str) -> (Option<u32>, Option<u32>) {
    let mut real_uid = None;
    let mut ppid = None;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            real_uid = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        } else if let Some(rest) = line.strip_prefix("PPid:") {
            ppid = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        }
        if real_uid.is_some() && ppid.is_some() {
            break;
        }
    }
    (real_uid, ppid)
}

fn parse_stat_starttime(stat: &str) -> Option<u64> {
    let after_comm = stat.rsplit_once(')')?.1;
    // Field 3 (state) is index 0 after ')'; field 22 (starttime) is index 19.
    after_comm.split_whitespace().nth(19)?.parse().ok()
}

fn parse_nul_utf8(bytes: &[u8]) -> Vec<&str> {
    bytes
        .split(|&b| b == 0)
        .filter(|part| !part.is_empty())
        .filter_map(|part| std::str::from_utf8(part).ok())
        .collect()
}

fn read_bounded(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut buf = Vec::new();
    file.take(limit as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}
