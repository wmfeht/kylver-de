// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::ServiceError;

pub const DEFAULT_EXPECT_TTL: Duration = Duration::from_secs(60);
pub const PKEXEC_TRUNCATED_LEN: usize = 80;
pub const PKEXEC_TRUNC_PREFIX_LEN: usize = 38;
pub const PKEXEC_TRUNC_SEP: &str = " ... ";
pub const PKEXEC_TRUNC_SUFFIX_LEN: usize = 37;

const MAX_PENDING_EXPECTATIONS: usize = 32;
const MAX_EXPECT_COMMAND_LEN: usize = 1024;
const MAX_EXPECT_REASON_LEN: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectationReceipt {
    pub command: String,
    pub reason: String,
    pub ttl_secs: u64,
}

#[derive(Clone, Debug)]
struct PendingExpectation {
    command: String,
    reason: String,
    expires_at: Instant,
}

#[derive(Debug)]
pub struct ExpectationStore {
    ttl: Duration,
    entries: VecDeque<PendingExpectation>,
}

impl Default for ExpectationStore {
    fn default() -> Self {
        Self::new(DEFAULT_EXPECT_TTL)
    }
}

impl ExpectationStore {
    #[must_use]
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: VecDeque::new(),
        }
    }

    pub fn register(
        &mut self,
        command: &str,
        reason: &str,
        now: Instant,
    ) -> Result<ExpectationReceipt, ServiceError> {
        let command = validate_field(command, "command", MAX_EXPECT_COMMAND_LEN)?;
        let reason = validate_field(reason, "reason", MAX_EXPECT_REASON_LEN)?;

        self.prune_expired(now);
        while self.entries.len() >= MAX_PENDING_EXPECTATIONS {
            self.entries.pop_front();
        }

        self.entries.push_back(PendingExpectation {
            command: command.to_owned(),
            reason: reason.to_owned(),
            expires_at: now + self.ttl,
        });

        Ok(ExpectationReceipt {
            command: command.to_owned(),
            reason: reason.to_owned(),
            ttl_secs: self.ttl.as_secs(),
        })
    }

    pub fn take_matching(
        &mut self,
        program: Option<&str>,
        command_line: Option<&str>,
        now: Instant,
    ) -> Option<String> {
        self.prune_expired(now);
        if program.is_none() && command_line.is_none() {
            return None;
        }
        // Match newest entry first so a re-registered expectation supersedes an aborted prior attempt.
        let pos = self
            .entries
            .iter()
            .rposition(|entry| command_matches(&entry.command, program, command_line))?;
        self.entries.remove(pos).map(|entry| entry.reason)
    }

    pub fn prune_expired(&mut self, now: Instant) {
        self.entries.retain(|entry| entry.expires_at > now);
    }

    #[cfg(test)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn is_forbidden_text_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

fn validate_field<'a>(raw: &'a str, label: &str, max_len: usize) -> Result<&'a str, ServiceError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ServiceError::InvalidArgs(format!(
            "polkit expect {label} cannot be empty"
        )));
    }
    if trimmed.len() > max_len {
        return Err(ServiceError::InvalidArgs(format!(
            "polkit expect {label} exceeds {max_len} bytes"
        )));
    }
    if trimmed.chars().any(is_forbidden_text_char) {
        return Err(ServiceError::InvalidArgs(format!(
            "polkit expect {label} cannot contain control or formatting characters"
        )));
    }
    Ok(trimmed)
}

#[must_use]
pub fn command_matches(expected: &str, program: Option<&str>, command_line: Option<&str>) -> bool {
    command_matches_mode(expected, program, command_line, true)
}

pub(super) fn command_matches_strict(
    candidate: &str,
    program: Option<&str>,
    command_line: Option<&str>,
) -> bool {
    command_matches_mode(candidate, program, command_line, false)
}

fn command_matches_mode(
    expected: &str,
    program: Option<&str>,
    command_line: Option<&str>,
    allow_argless_prefix: bool,
) -> bool {
    let expected = expected.trim();
    if expected.is_empty() {
        return false;
    }
    let program = program.map(str::trim).filter(|s| !s.is_empty());
    let command_line = command_line.map(str::trim).filter(|s| !s.is_empty());
    if program.is_none() && command_line.is_none() {
        return false;
    }

    let (expected_token, expected_rest) = split_first_token(expected, program);
    let expected_has_args = !expected_rest.is_empty();
    let expected_is_path = expected_token.contains('/');

    if expected_is_path {
        matches_path_command(
            expected,
            expected_has_args,
            program,
            command_line,
            allow_argless_prefix,
        )
    } else {
        matches_bare_command(
            expected,
            expected_token,
            expected_rest,
            expected_has_args,
            program,
            command_line,
            allow_argless_prefix,
        )
    }
}

fn matches_path_command(
    expected: &str,
    expected_has_args: bool,
    program: Option<&str>,
    command_line: Option<&str>,
    allow_argless_prefix: bool,
) -> bool {
    if let Some(cmdline) = command_line {
        if matches_exact_or_truncated(expected, cmdline) {
            return true;
        }
        if allow_argless_prefix && !expected_has_args {
            let (cmd_token, _) = split_first_token(cmdline, program);
            if cmd_token == expected {
                return true;
            }
        }
        if !allow_argless_prefix {
            return false;
        }
    }
    !expected_has_args && program == Some(expected)
}

fn matches_bare_command(
    expected: &str,
    expected_token: &str,
    expected_rest: &str,
    expected_has_args: bool,
    program: Option<&str>,
    command_line: Option<&str>,
    allow_argless_prefix: bool,
) -> bool {
    if !expected_has_args && (allow_argless_prefix || command_line.is_none()) {
        if program.is_some_and(|p| basename(p) == expected_token) {
            return true;
        }
        return allow_argless_prefix
            && command_line.is_some_and(|cmdline| {
                let (cmd_token, _) = split_first_token(cmdline, program);
                basename(cmd_token) == expected_token
            });
    }

    let Some(cmdline) = command_line else {
        return false;
    };
    if matches_exact_or_truncated(expected, cmdline) {
        return true;
    }
    let (cmd_token, cmd_rest) = split_first_token(cmdline, program);
    if basename(cmd_token) == expected_token && cmd_rest == expected_rest {
        return true;
    }
    if let Some(prog) = program
        && basename(prog) == expected_token
        && let Some(dir) = dirname_with_slash(prog)
    {
        let mut expanded = String::with_capacity(dir.len() + expected.len());
        expanded.push_str(dir);
        expanded.push_str(expected);
        return matches_exact_or_truncated(&expanded, cmdline);
    }
    false
}

fn matches_exact_or_truncated(candidate: &str, target: &str) -> bool {
    candidate == target || matches_pkexec_truncation(candidate, target)
}

// pkexec truncates command lines longer than 80 bytes to `first38 ... last37`.
fn matches_pkexec_truncation(candidate: &str, truncated: &str) -> bool {
    let trunc = truncated.as_bytes();
    let cand = candidate.as_bytes();
    if trunc.len() != PKEXEC_TRUNCATED_LEN || cand.len() <= PKEXEC_TRUNCATED_LEN {
        return false;
    }
    let sep = PKEXEC_TRUNC_SEP.as_bytes();
    let sep_end = PKEXEC_TRUNC_PREFIX_LEN + sep.len();
    debug_assert_eq!(sep_end + PKEXEC_TRUNC_SUFFIX_LEN, PKEXEC_TRUNCATED_LEN);
    if &trunc[PKEXEC_TRUNC_PREFIX_LEN..sep_end] != sep {
        return false;
    }
    let prefix = &trunc[..PKEXEC_TRUNC_PREFIX_LEN];
    let suffix = &trunc[sep_end..];
    cand.starts_with(prefix) && cand.ends_with(suffix)
}

fn split_first_token<'a>(cmd: &'a str, program: Option<&str>) -> (&'a str, &'a str) {
    if let Some(prog) = program
        && let Some(rest) = cmd.strip_prefix(prog)
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        return (&cmd[..prog.len()], rest);
    }
    match cmd.find(char::is_whitespace) {
        Some(idx) => (&cmd[..idx], &cmd[idx..]),
        None => (cmd, ""),
    }
}

pub(super) fn basename(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn dirname_with_slash(path: &str) -> Option<&str> {
    path.rfind('/').map(|idx| &path[..=idx])
}
