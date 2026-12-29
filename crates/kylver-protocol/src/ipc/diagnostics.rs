// SPDX-License-Identifier: MIT

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiagnosticRequirement {
    Required,
    Optional,
}

impl DiagnosticRequirement {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Optional => "optional",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Required => "Required",
            Self::Optional => "Optional",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiagnosticStatus {
    Ok,
    Degraded,
    NotRunning,
    Missing,
    TimedOut,
}

impl DiagnosticStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Degraded => "degraded",
            Self::NotRunning => "not-running",
            Self::Missing => "missing",
            Self::TimedOut => "timed-out",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Degraded => "Degraded",
            Self::NotRunning => "Not running",
            Self::Missing => "Missing",
            Self::TimedOut => "Timed out",
        }
    }

    #[must_use]
    pub const fn is_healthy(self) -> bool {
        matches!(self, Self::Ok)
    }

    #[must_use]
    pub const fn is_timed_out(self) -> bool {
        matches!(self, Self::TimedOut)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiagnosticRunOutcome {
    Clean,
    Issues,
    Partial,
}

impl DiagnosticRunOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Issues => "issues",
            Self::Partial => "partial",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Clean => "Clean",
            Self::Issues => "Issues found",
            Self::Partial => "Partial run",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticCheck {
    pub id: String,
    pub category: String,
    pub name: String,
    pub requirement: DiagnosticRequirement,
    pub status: DiagnosticStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
}

impl DiagnosticCheck {
    #[must_use]
    pub const fn is_required_failure(&self) -> bool {
        matches!(self.requirement, DiagnosticRequirement::Required)
            && !matches!(self.status, DiagnosticStatus::Ok)
    }

    #[must_use]
    pub const fn is_optional_warning(&self) -> bool {
        matches!(self.requirement, DiagnosticRequirement::Optional)
            && !matches!(self.status, DiagnosticStatus::Ok)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticCounts {
    pub total: usize,
    pub ok: usize,
    pub degraded: usize,
    pub not_running: usize,
    pub missing: usize,
    pub timed_out: usize,
    pub required_issues: usize,
    pub optional_issues: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticReport {
    pub outcome: DiagnosticRunOutcome,
    pub duration_ms: u64,
    pub checks: Vec<DiagnosticCheck>,
}

impl DiagnosticReport {
    #[must_use]
    pub fn from_checks(checks: Vec<DiagnosticCheck>, duration_ms: u64) -> Self {
        let outcome = if checks.iter().any(|c| c.status.is_timed_out()) {
            DiagnosticRunOutcome::Partial
        } else if checks.iter().any(|c| !c.status.is_healthy()) {
            DiagnosticRunOutcome::Issues
        } else {
            DiagnosticRunOutcome::Clean
        };
        Self {
            outcome,
            duration_ms,
            checks,
        }
    }

    #[must_use]
    pub const fn is_clean(&self) -> bool {
        matches!(self.outcome, DiagnosticRunOutcome::Clean)
    }

    #[must_use]
    pub const fn is_partial(&self) -> bool {
        matches!(self.outcome, DiagnosticRunOutcome::Partial)
    }

    #[must_use]
    pub fn counts(&self) -> DiagnosticCounts {
        let mut counts = DiagnosticCounts {
            total: self.checks.len(),
            ..DiagnosticCounts::default()
        };
        for check in &self.checks {
            match check.status {
                DiagnosticStatus::Ok => counts.ok += 1,
                DiagnosticStatus::Degraded => counts.degraded += 1,
                DiagnosticStatus::NotRunning => counts.not_running += 1,
                DiagnosticStatus::Missing => counts.missing += 1,
                DiagnosticStatus::TimedOut => counts.timed_out += 1,
            }
            if check.is_required_failure() {
                counts.required_issues += 1;
            } else if check.is_optional_warning() {
                counts.optional_issues += 1;
            }
        }
        counts
    }

    #[must_use]
    pub fn summary_line(&self) -> String {
        let counts = self.counts();
        if counts.total == 0 {
            return "No checks executed".to_owned();
        }
        if self.is_clean() {
            return format!(
                "Clean run: all {} checks passed ({} ms)",
                counts.total, self.duration_ms
            );
        }
        let mut parts = Vec::new();
        if counts.timed_out > 0 {
            parts.push(format!("{} timed out", counts.timed_out));
        }
        if counts.required_issues > 0 {
            parts.push(plural(counts.required_issues, "required issue"));
        }
        if counts.optional_issues > 0 {
            parts.push(plural(counts.optional_issues, "optional warning"));
        }
        let prefix = if self.is_partial() {
            "Partial run"
        } else {
            "Completed with issues"
        };
        format!(
            "{prefix}: {} ({}/{} ok, {} ms)",
            parts.join(", "),
            counts.ok,
            counts.total,
            self.duration_ms
        )
    }

    #[must_use]
    pub fn to_sanitized_markdown(&self, ctx: &RedactionContext) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "## Kylver Diagnostics");
        let _ = writeln!(out);
        let _ = writeln!(out, "- Outcome: {}", self.outcome.label());
        let _ = writeln!(
            out,
            "- Summary: {}",
            sanitize_diagnostic_text(&self.summary_line(), ctx)
        );
        let _ = writeln!(out, "- Duration: {} ms", self.duration_ms);
        let _ = writeln!(out);
        let _ = writeln!(out, "| Check | Requirement | Status | Version | Summary |");
        let _ = writeln!(out, "| --- | --- | --- | --- | --- |");
        for check in &self.checks {
            let name = escape_md_cell(&sanitize_diagnostic_text(&check.name, ctx));
            let ver = check
                .version
                .as_deref()
                .map(|v| escape_md_cell(&sanitize_diagnostic_text(v, ctx)))
                .unwrap_or_else(|| "-".to_owned());
            let summary = escape_md_cell(&sanitize_diagnostic_text(&check.summary, ctx));
            let _ = writeln!(
                out,
                "| {name} | {} | {} | {ver} | {summary} |",
                check.requirement.label(),
                check.status.label(),
            );
        }
        append_sanitized_notes(&mut out, &self.checks, ctx);
        out.trim_end().to_owned()
    }
}

fn append_sanitized_notes(out: &mut String, checks: &[DiagnosticCheck], ctx: &RedactionContext) {
    let notes: Vec<&DiagnosticCheck> = checks
        .iter()
        .filter(|c| c.detail.is_some() || c.remediation.is_some())
        .collect();
    if notes.is_empty() {
        return;
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "### Details & Hints");
    for check in notes {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "- **{}** (`{}`, {})",
            sanitize_diagnostic_text(&check.name, ctx),
            check.id,
            check.status.label()
        );
        if let Some(detail) = check.detail.as_deref().filter(|s| !s.trim().is_empty()) {
            let _ = writeln!(out, "  - Detail: {}", sanitize_diagnostic_text(detail, ctx));
        }
        if let Some(hint) = check
            .remediation
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let _ = writeln!(out, "  - Hint: {}", sanitize_diagnostic_text(hint, ctx));
        }
    }
}

fn escape_md_cell(value: &str) -> String {
    value.replace('|', "\\|").replace(['\n', '\r'], " ")
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RedactionContext {
    pub home_dir: Option<String>,
    pub username: Option<String>,
}

impl RedactionContext {
    #[must_use]
    pub fn from_env() -> Self {
        let home_dir = std::env::var("HOME")
            .ok()
            .map(|s| s.trim_end_matches('/').to_owned())
            .filter(|s| s.len() > 1);
        let username = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        Self { home_dir, username }
    }
}

#[must_use]
pub fn sanitize_diagnostic_text(input: &str, ctx: &RedactionContext) -> String {
    let mut out = input.to_owned();
    if let Some(home) = ctx.home_dir.as_deref().filter(|h| h.len() > 1) {
        out = replace_home_dir(&out, home);
    }
    out = redact_home_segments(&out);
    if let Some(user) = ctx.username.as_deref().filter(|u| u.len() >= 3) {
        out = redact_word_token(&out, user, "[USER]");
    }
    out = redact_ssids(&out);
    out = redact_mac_addresses(&out);
    out = redact_ipv6_addresses(&out);
    redact_ipv4_addresses(&out)
}

fn replace_home_dir(input: &str, home: &str) -> String {
    let trimmed = home.trim_end_matches('/');
    if trimmed.is_empty() {
        return input.to_owned();
    }
    let mut rebuilt = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find(trimmed) {
        let start = cursor + rel;
        let end = start + trimmed.len();
        rebuilt.push_str(&input[cursor..start]);
        if is_home_boundary(input, start, end) {
            rebuilt.push('~');
        } else {
            rebuilt.push_str(trimmed);
        }
        cursor = end;
    }
    rebuilt.push_str(&input[cursor..]);
    rebuilt
}

fn is_home_boundary(input: &str, start: usize, end: usize) -> bool {
    let prev_ok = input[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !is_ident_char(c) && c != '/');
    let next_ok = input[end..]
        .chars()
        .next()
        .is_none_or(|c| c == '/' || (!is_ident_char(c) && c != '.'));
    prev_ok && next_ok
}

fn redact_home_segments(input: &str) -> String {
    let mut out = input.to_owned();
    for prefix in ["/home/", "/Users/"] {
        let mut cursor = 0;
        let mut rebuilt = String::with_capacity(out.len());
        while let Some(rel) = out[cursor..].find(prefix) {
            let start = cursor + rel;
            rebuilt.push_str(&out[cursor..start]);
            rebuilt.push_str(prefix);
            let name_start = start + prefix.len();
            let name_len = out[name_start..]
                .find(|c: char| c == '/' || c.is_whitespace() || matches!(c, ',' | ';' | ')' | '"'))
                .unwrap_or(out.len() - name_start);
            if name_len > 0 {
                rebuilt.push_str("[USER]");
                cursor = name_start + name_len;
            } else {
                cursor = name_start;
            }
        }
        rebuilt.push_str(&out[cursor..]);
        out = rebuilt;
    }
    out
}

fn redact_word_token(input: &str, needle: &str, replacement: &str) -> String {
    let mut rebuilt = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find(needle) {
        let start = cursor + rel;
        let end = start + needle.len();
        let prev_ok = input[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident_char(c));
        let next_ok = input[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_ident_char(c));
        rebuilt.push_str(&input[cursor..start]);
        if prev_ok && next_ok {
            rebuilt.push_str(replacement);
        } else {
            rebuilt.push_str(needle);
        }
        cursor = end;
    }
    rebuilt.push_str(&input[cursor..]);
    rebuilt
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn redact_ssids(input: &str) -> String {
    let mut out = input.to_owned();
    for key in ["SSID: ", "ssid: ", "SSID=", "ssid="] {
        out = redact_ssid_key(&out, key);
    }
    out
}

fn redact_ssid_key(input: &str, key: &str) -> String {
    let mut rebuilt = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = input[cursor..].find(key) {
        let start = cursor + rel;
        let val_start = start + key.len();
        let prev_ok = input[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ident_char(c));
        rebuilt.push_str(&input[cursor..val_start]);
        let val_len = if prev_ok {
            ssid_value_len(&input[val_start..])
        } else {
            0
        };
        if val_len > 0 {
            rebuilt.push_str("[SSID]");
            cursor = val_start + val_len;
        } else {
            cursor = val_start;
        }
    }
    rebuilt.push_str(&input[cursor..]);
    rebuilt
}

fn ssid_value_len(rest: &str) -> usize {
    if let Some(after_quote) = rest.strip_prefix('"') {
        return after_quote.find('"').map_or(rest.len(), |idx| idx + 2);
    }
    if let Some(after_quote) = rest.strip_prefix('\'') {
        return after_quote.find('\'').map_or(rest.len(), |idx| idx + 2);
    }
    rest.find([',', ';', '\n', '\r', ')']).unwrap_or(rest.len())
}

fn redact_mac_addresses(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if is_bounded_mac_at(bytes, i) {
            out.push_str("[MAC]");
            i += 17;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_bounded_mac_at(bytes: &[u8], i: usize) -> bool {
    let Some(candidate) = bytes.get(i..i + 17) else {
        return false;
    };
    let prev = i.checked_sub(1).and_then(|idx| bytes.get(idx)).copied();
    let next = bytes.get(i + 17).copied();
    is_boundary(prev) && is_boundary(next) && is_mac_bytes(candidate)
}

fn is_mac_bytes(slice: &[u8]) -> bool {
    if slice.len() != 17 {
        return false;
    }
    let sep = slice[2];
    if sep != b':' && sep != b'-' {
        return false;
    }
    (0..6).all(|group| is_mac_group(slice, group, sep))
}

fn is_mac_group(slice: &[u8], group: usize, sep: u8) -> bool {
    let base = group * 3;
    let hex_ok = slice[base].is_ascii_hexdigit() && slice[base + 1].is_ascii_hexdigit();
    let sep_ok = group == 5 || slice[base + 2] == sep;
    hex_ok && sep_ok
}

fn redact_ipv4_addresses(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(len) = bounded_ipv4_len(input, bytes, i) {
            out.push_str("[IP]");
            i += len;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn bounded_ipv4_len(input: &str, bytes: &[u8], i: usize) -> Option<usize> {
    if !bytes[i].is_ascii_digit() {
        return None;
    }
    let prev = i.checked_sub(1).and_then(|idx| bytes.get(idx)).copied();
    if !is_boundary(prev) {
        return None;
    }
    let len = ipv4_len(&input[i..])?;
    let next = bytes.get(i + len).copied();
    is_boundary(next).then_some(len)
}

fn ipv4_len(rest: &str) -> Option<usize> {
    let token_len = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(rest.len());
    let token = &rest[..token_len];
    let mut count = 0;
    for part in token.split('.') {
        if !is_valid_octet(part) {
            return None;
        }
        count += 1;
    }
    (count == 4).then_some(token_len)
}

fn is_valid_octet(part: &str) -> bool {
    !part.is_empty() && part.len() <= 3 && part.parse::<u8>().is_ok()
}

fn redact_ipv6_addresses(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while cursor < input.len() {
        let ch = input[cursor..].chars().next().unwrap_or('\0');
        if is_ipv6_char(ch) {
            let end = input[cursor..]
                .find(|c: char| !is_ipv6_char(c))
                .map_or(input.len(), |rel| cursor + rel);
            let token = &input[cursor..end];
            if is_bounded_ipv6(bytes, cursor, end, token) {
                out.push_str("[IP]");
            } else {
                out.push_str(token);
            }
            cursor = end;
        } else {
            out.push(ch);
            cursor += ch.len_utf8();
        }
    }
    out
}

fn is_bounded_ipv6(bytes: &[u8], start: usize, end: usize, token: &str) -> bool {
    let prev = start.checked_sub(1).and_then(|idx| bytes.get(idx)).copied();
    let next = bytes.get(end).copied();
    is_boundary(prev) && is_boundary(next) && looks_like_ipv6(token)
}

fn is_ipv6_char(c: char) -> bool {
    c.is_ascii_hexdigit() || c == ':'
}

fn looks_like_ipv6(token: &str) -> bool {
    if token.len() < 3 {
        return false;
    }
    let colons = token.bytes().filter(|&b| b == b':').count();
    let min_colons = if token.contains("::") { 2 } else { 3 };
    if colons < min_colons {
        return false;
    }
    let groups: Vec<&str> = token.split(':').collect();
    groups.iter().any(|g| !g.is_empty()) && groups.iter().all(|g| is_ipv6_group(g))
}

fn is_ipv6_group(group: &str) -> bool {
    group.len() <= 4 && group.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_boundary(byte: Option<u8>) -> bool {
    byte.is_none_or(|b| !b.is_ascii_alphanumeric())
}
