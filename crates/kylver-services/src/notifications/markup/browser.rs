// SPDX-License-Identifier: MIT

//! Detect browser notifications and lift the leading origin line.

use super::url::extract_host_from_url;
use super::{Attributes, TagScan, decode_entities_bounded, is_br_tag, validate_url};

const BROWSER_NAMES: &[&str] = &[
    "chromium",
    "google-chrome",
    "google chrome",
    "chrome",
    "brave",
    "brave-browser",
    "firefox",
    "mozilla firefox",
    "zen",
    "zen-browser",
    "zen browser",
    "vivaldi",
    "vivaldi-stable",
    "microsoft-edge",
    "edge",
    "opera",
    "librewolf",
    "waterfox",
    "floorp",
    "helium",
    "thorium",
    "ungoogled-chromium",
];

/// Returns `true` if `app_name` or `desktop_entry` identifies a known web browser whose
/// notifications include a leading site-origin line.
#[must_use]
pub fn is_known_browser(app_name: &str, desktop_entry: Option<&str>) -> bool {
    let matches_browser = |raw: &str| {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return false;
        }
        let stem = lower.strip_suffix(".desktop").unwrap_or(&lower);
        BROWSER_NAMES
            .iter()
            .any(|&b| stem == b || stem.ends_with(&format!(".{b}")))
    };
    matches_browser(app_name) || desktop_entry.is_some_and(matches_browser)
}

pub(super) fn lift_browser_origin(body: &str) -> (Option<String>, &str) {
    let Some(lines) = BrowserBody::split(body) else {
        return (None, body);
    };
    match lines.origin() {
        Some(host) => (Some(host), lines.message()),
        None => (None, body),
    }
}

struct BrowserBody<'a> {
    first_line: &'a str,
    rest: &'a str,
}

impl<'a> BrowserBody<'a> {
    fn split(body: &'a str) -> Option<Self> {
        let trimmed = body.trim_start_matches([' ', '\t']);
        let (end, next_start) = find_first_line_break(trimmed)?;
        let first_line = trimmed[..end].trim();
        if first_line.is_empty() {
            return None;
        }
        Some(Self {
            first_line,
            rest: &trimmed[next_start..],
        })
    }

    fn origin(&self) -> Option<String> {
        let decoded_origin =
            |raw: &str| extract_host_from_url(&validate_url(&decode_entities_bounded(raw))?);
        self.anchor_href()
            .and_then(decoded_origin)
            .or_else(|| decoded_origin(self.first_line))
    }

    fn anchor_href(&self) -> Option<&str> {
        let line = self.first_line;
        if line.len() < 10 || !line.as_bytes()[..2].eq_ignore_ascii_case(b"<a") {
            return None;
        }
        if !line.as_bytes()[2].is_ascii_whitespace() {
            return None;
        }
        let open_end = line.find('>')?;
        if !line.as_bytes()[line.len() - 4..].eq_ignore_ascii_case(b"</a>") {
            return None;
        }
        Attributes(&line[2..open_end]).href()
    }

    fn message(&self) -> &'a str {
        let mut rest = self.rest;
        while let Some(next) = rest
            .strip_prefix("\r\n")
            .or_else(|| rest.strip_prefix('\n'))
            .or_else(|| TagScan::BlankLine.br_end(rest, 0).map(|end| &rest[end..]))
        {
            rest = next;
        }
        rest
    }
}

fn find_first_line_break(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    for (i, &byte) in bytes.iter().enumerate() {
        if bytes[i..].starts_with(b"\r\n") {
            return Some((i, i + 2));
        }
        if byte == b'\n' {
            return Some((i, i + 1));
        }
        if byte == b'<'
            && let Some(end) = TagScan::FirstLine.br_end(s, i)
        {
            return Some((i, end));
        }
    }
    None
}

impl TagScan {
    fn br_end(self, s: &str, open: usize) -> Option<usize> {
        if s.as_bytes().get(open) != Some(&b'<') {
            return None;
        }
        let start = open + 1;
        let end = start + self.close(s.as_bytes(), open)?;
        is_br_tag(s[start..end].trim()).then_some(end + 1)
    }
}
