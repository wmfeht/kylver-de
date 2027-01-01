// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::expect::{basename, command_matches_strict};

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

    let (_pkexec_pid, ppid, starttime) =
        find_matching_pkexec(proc_root, target_uid, program, command_line)?;
    walk_parent_chain(proc_root, target_uid, ppid, starttime)
}

fn find_matching_pkexec(
    proc_root: &Path,
    target_uid: u32,
    program: Option<&str>,
    command_line: Option<&str>,
) -> Option<(u32, u32, Option<u64>)> {
    let entries = fs::read_dir(proc_root).ok()?;
    let mut best: Option<((u64, u32), u32, Option<u64>)> = None;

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
            let key = (starttime.unwrap_or(0), pid);
            if best.is_none_or(|(best_key, _, _)| key > best_key) {
                best = Some((key, ppid, starttime));
            }
        }
    }

    best.map(|((_, pid), ppid, starttime)| (pid, ppid, starttime))
}

fn read_stat_info(proc_dir: &Path) -> Option<StatInfo> {
    read_bounded(&proc_dir.join("stat"), MAX_STAT_BYTES)
        .and_then(|bytes| parse_stat_info(&String::from_utf8_lossy(&bytes)))
}

fn stat_changed(before: Option<StatInfo>, after: Option<StatInfo>) -> bool {
    after.is_some_and(|s| is_exited_state(s.state))
        || before.map(|s| s.starttime) != after.map(|s| s.starttime)
}

fn inspect_pkexec_candidate(
    proc_dir: &Path,
    target_uid: u32,
    program: Option<&str>,
    command_line: Option<&str>,
) -> Option<(Option<u64>, u32)> {
    let stat_before = read_stat_info(proc_dir);
    if stat_before.is_some_and(|s| is_exited_state(s.state)) {
        return None;
    }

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
    let args = parse_nul_args(&cmdline_bytes);
    let target_cmd = extract_pkexec_command(&args)?;
    if !command_matches_strict(&target_cmd, program, command_line) {
        return None;
    }

    let stat_after = read_stat_info(proc_dir);
    if stat_changed(stat_before, stat_after) {
        return None;
    }
    Some((stat_after.map(|s| s.starttime), ppid))
}

fn walk_parent_chain(
    proc_root: &Path,
    target_uid: u32,
    start_ppid: u32,
    mut child_starttime: Option<u64>,
) -> Option<PolkitRequester> {
    let mut visited = HashSet::new();
    let mut current_pid = start_ppid;
    let mut env_match: Option<PolkitRequester> = None;

    for _ in 0..MAX_PARENT_DEPTH {
        if current_pid <= 1 || !visited.insert(current_pid) {
            break;
        }
        let proc_dir = proc_root.join(current_pid.to_string());
        let stat_before = read_stat_info(&proc_dir);
        if stat_before.is_some_and(|s| is_exited_state(s.state)) {
            break;
        }
        if let (Some(parent_start), Some(child_start)) =
            (stat_before.map(|s| s.starttime), child_starttime)
            && parent_start > child_start
        {
            break;
        }

        let Some(status_bytes) = read_bounded(&proc_dir.join("status"), MAX_STATUS_BYTES) else {
            break;
        };
        let (real_uid, next_ppid) = parse_status_uid_ppid(&String::from_utf8_lossy(&status_bytes));
        if real_uid != Some(target_uid) {
            break;
        }

        let proc_hit = detect_process_agent(&proc_dir);
        let env_hit = if proc_hit.is_none() && env_match.is_none() {
            read_bounded(&proc_dir.join("environ"), MAX_ENVIRON_BYTES)
                .and_then(|bytes| detect_agent_from_env(&bytes))
        } else {
            None
        };

        let stat_after = read_stat_info(&proc_dir);
        if stat_changed(stat_before, stat_after) {
            break;
        }

        if let Some((id, name)) = proc_hit {
            return match env_match {
                Some(ref matched) if matched.id != id => env_match,
                _ => Some(PolkitRequester {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    pid: Some(current_pid),
                }),
            };
        }

        if let Some((id, name)) = env_hit {
            env_match = Some(PolkitRequester {
                id: id.to_owned(),
                name: name.to_owned(),
                pid: Some(current_pid),
            });
        }

        child_starttime = stat_after.map(|s| s.starttime).or(child_starttime);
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
    let args = parse_nul_args(&cmdline_bytes);
    let argv0 = std::str::from_utf8(args.first()?).ok()?;
    if argv0.is_empty() {
        return None;
    }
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
    let complete = if environ_bytes.len() >= MAX_ENVIRON_BYTES && environ_bytes.last() != Some(&0) {
        let end = environ_bytes.iter().rposition(|&b| b == 0)?;
        &environ_bytes[..=end]
    } else {
        environ_bytes
    };
    for entry in parse_nul_utf8(complete) {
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

fn extract_pkexec_command(args: &[&[u8]]) -> Option<String> {
    let argv0 = std::str::from_utf8(args.first()?).ok()?;
    if basename(argv0) != "pkexec" {
        return None;
    }
    let mut idx = 1;
    while idx < args.len() {
        let arg = std::str::from_utf8(args[idx]).ok()?;
        match arg {
            "--" => {
                idx += 1;
                break;
            }
            "--version" | "--help" => return None,
            "--disable-internal-agent" | "--keep-cwd" => idx += 1,
            "--user" => {
                if args
                    .get(idx + 1)
                    .is_some_and(|v| std::str::from_utf8(v).is_err())
                {
                    return None;
                }
                idx += 2;
            }
            _ if arg.starts_with("--user=") => idx += 1,
            _ if arg.starts_with('-') => idx += 1,
            "" => return None,
            _ => break,
        }
    }
    let rest = args.get(idx..)?;
    if rest.is_empty() {
        return None;
    }
    let mut parts = Vec::with_capacity(rest.len());
    for part in rest {
        parts.push(std::str::from_utf8(part).ok()?);
    }
    let joined = parts.join(" ");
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StatInfo {
    state: char,
    starttime: u64,
}

fn is_exited_state(state: char) -> bool {
    matches!(state, 'Z' | 'X' | 'x')
}

fn parse_stat_info(stat: &str) -> Option<StatInfo> {
    let after_comm = stat.rsplit_once(')')?.1;
    let mut fields = after_comm.split_whitespace();
    let state = fields.next()?.chars().next()?;
    // Field 3 (state) is index 0 after ')'; field 22 (starttime) is index 19.
    let starttime = fields.nth(18)?.parse().ok()?;
    Some(StatInfo { state, starttime })
}

fn parse_nul_args(bytes: &[u8]) -> Vec<&[u8]> {
    let trimmed = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed.split(|&b| b == 0).collect()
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
