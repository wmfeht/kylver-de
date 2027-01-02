// SPDX-License-Identifier: MIT

use super::{LauncherAction, XbelSpec};
use kylver_services::launcher::{
    RecentFile, format_relative_time, parse_iso8601_unix, parse_recent_xbel,
};
use kylver_tear_support::composite::Choice;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn bookmarks(entries: &[XbelSpec]) -> String {
    let mut xml = String::from(r#"<?xml version="1.0" encoding="UTF-8"?><xbel version="1.0">"#);
    for spec in entries {
        let q = spec.attr_quote;
        xml.push_str("\n  <bookmark ");
        if let Some(ref extra) = spec.extra_attr {
            xml.push_str(extra);
            xml.push(' ');
        }
        xml.push_str(&format!("href={q}{}{q}", spec.href));
        if let Some(ref m) = spec.modified {
            xml.push_str(&format!(" modified={q}{m}{q}"));
        }
        if let Some(ref v) = spec.visited {
            xml.push_str(&format!(" visited={q}{v}{q}"));
        }
        xml.push_str("/>");
    }
    xml.push_str("\n</xbel>");
    xml
}

pub(super) fn check(
    entries: &[XbelSpec],
    limit: usize,
    now_unix: i64,
) -> Result<(), (String, String)> {
    let xml = bookmarks(entries);
    let parsed = parse_recent_xbel(&xml, Some(Path::new("/home/alice")), now_unix, false, limit);
    if parsed.len() > limit {
        return Err((
            "xbel-respects-limit".to_owned(),
            format!("returned {} entries > limit {limit}", parsed.len()),
        ));
    }
    check_paths(&parsed)?;
    check_order(&parsed)?;
    let newest = newest_by_href(entries);
    if limit >= entries.len() {
        check_duplicates(&parsed, newest)?;
    }
    check_relative_time(now_unix)
}

fn check_relative_time(now_unix: i64) -> Result<(), (String, String)> {
    // Exercise format_relative_time bounds without panicking.
    for ts in [i64::MIN, -1, 0, now_unix - 10, now_unix, now_unix + 3600] {
        let rel = format_relative_time(ts, now_unix);
        if rel.is_empty() {
            return Err((
                "relative-time-non-empty".to_owned(),
                format!("format_relative_time({ts}, {now_unix}) returned empty"),
            ));
        }
    }
    Ok(())
}

fn check_paths(parsed: &[RecentFile]) -> Result<(), (String, String)> {
    let mut seen_paths = BTreeSet::new();
    for item in parsed {
        if !seen_paths.insert(item.path.clone()) {
            return Err((
                "xbel-unique-paths".to_owned(),
                format!("duplicate path {:?} in parse_recent_xbel", item.path),
            ));
        }
        if item.path.to_string_lossy().contains('\0') {
            return Err((
                "xbel-no-nul-path".to_owned(),
                format!("NUL byte leaked into path {:?}", item.path),
            ));
        }
    }
    Ok(())
}

fn check_order(parsed: &[RecentFile]) -> Result<(), (String, String)> {
    for pair in parsed.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        let ord_ok = a.modified_unix > b.modified_unix
            || (a.modified_unix == b.modified_unix
                && a.name.to_lowercase() <= b.name.to_lowercase());
        if !ord_ok {
            return Err((
                "xbel-sorted-newest-first".to_owned(),
                format!("unsorted XBEL output: {a:?} before {b:?}"),
            ));
        }
    }
    Ok(())
}

fn plain_file_timestamp(spec: &XbelSpec) -> Option<i64> {
    if spec.extra_attr.is_some() || !spec.href.starts_with("file:///home/alice/") {
        return None;
    }
    if spec.href.contains('%') || spec.href.contains('&') {
        return None;
    }
    parse_iso8601_unix(spec.modified.as_deref()?)
}

fn newest_by_href(entries: &[XbelSpec]) -> BTreeMap<&str, i64> {
    // Check duplicate-path recency invariant: if the same valid file URI appears
    // multiple times with different valid ISO-8601 modified timestamps, the newest
    // timestamp should win (not blindly keeping an older duplicate).
    let mut max_ts_by_href: BTreeMap<&str, i64> = BTreeMap::new();
    for spec in entries {
        if let Some(ts) = plain_file_timestamp(spec) {
            let entry = max_ts_by_href.entry(spec.href.as_str()).or_insert(ts);
            if ts > *entry {
                *entry = ts;
            }
        }
    }
    max_ts_by_href
}

fn check_duplicates(
    parsed: &[RecentFile],
    max_ts_by_href: BTreeMap<&str, i64>,
) -> Result<(), (String, String)> {
    for (href, max_ts) in max_ts_by_href {
        let expected_path = PathBuf::from(&href["file://".len()..]);
        if let Some(found) = parsed.iter().find(|r| r.path == expected_path)
            && found.modified_unix < max_ts
        {
            return Err((
                "xbel-dup-keeps-newest-timestamp".to_owned(),
                format!(
                    "duplicate XBEL path {:?} kept modified_unix={} < max_ts={max_ts}",
                    expected_path, found.modified_unix
                ),
            ));
        }
    }
    Ok(())
}

fn valid_separators(s: &str) -> bool {
    s.len() >= 19
        && s.as_bytes().get(4) == Some(&b'-')
        && s.as_bytes().get(7) == Some(&b'-')
        && matches!(s.as_bytes().get(10), Some(b'T' | b't' | b' '))
        && s.as_bytes().get(13) == Some(&b':')
        && s.as_bytes().get(16) == Some(&b':')
}

pub(super) fn check_iso8601(raw_ts: &str) -> Result<(), (String, String)> {
    if let Some(ts) = parse_iso8601_unix(raw_ts) {
        // Verify that clearly invalid calendar/time strings are NOT accepted.
        let s = raw_ts.trim();
        let valid_seps = valid_separators(s);
        let hour_ok = time_field(s.get(11..13), 23);
        let min_ok = time_field(s.get(14..16), 59);
        let sec_ok = time_field(s.get(17..19), 60);
        let valid_time = hour_ok && min_ok && sec_ok;
        if !valid_seps || !valid_time {
            return Err((
                "iso8601-validates-time-fields".to_owned(),
                format!("parse_iso8601_unix({raw_ts:?}) accepted invalid timestamp as {ts}"),
            ));
        }
    }
    Ok(())
}

fn time_field(value: Option<&str>, max: u32) -> bool {
    value
        .and_then(|v| v.parse::<u32>().ok())
        .is_some_and(|v| v <= max)
}

pub(super) fn choices(out: &mut Vec<Choice<LauncherAction>>) {
    duplicate_paths(out);
    encoded_paths(out);
    attributes_and_limits(out);
    timestamps(out);
}

fn duplicate_paths(out: &mut Vec<Choice<LauncherAction>>) {
    // XBEL test payloads covering entities, percent-decoding, duplicate paths, quoting, limits.
    out.push(
        Choice::exact(LauncherAction::XbelParseCheck {
            entries: vec![
                XbelSpec {
                    href: "file:///home/alice/docs/a.txt".to_owned(),
                    modified: Some("2026-12-01T10:00:00Z".to_owned()),
                    visited: None,
                    attr_quote: '"',
                    extra_attr: None,
                },
                XbelSpec {
                    href: "file:///home/alice/docs/a.txt".to_owned(),
                    modified: Some("2026-12-02T17:00:00Z".to_owned()),
                    visited: None,
                    attr_quote: '"',
                    extra_attr: None,
                },
            ],
            limit: 5,
            now_unix: 1_796_234_400,
        })
        .weight(2),
    );
}

fn encoded_paths(out: &mut Vec<Choice<LauncherAction>>) {
    out.push(
        Choice::exact(LauncherAction::XbelParseCheck {
            entries: vec![
                XbelSpec {
                    href: "file:///home/alice/notes%20%26%20plan.md".to_owned(),
                    modified: Some("2026-12-02T17:50:00Z".to_owned()),
                    visited: None,
                    attr_quote: '"',
                    extra_attr: None,
                },
                XbelSpec {
                    href: "file://localhost/home/alice/Alice&#39;s &amp;lt;doc&amp;gt;.txt"
                        .to_owned(),
                    modified: None,
                    visited: Some("2026-12-02T17:40:00Z".to_owned()),
                    attr_quote: '\'',
                    extra_attr: None,
                },
                XbelSpec {
                    href: "file:///home/alice/bad%00nul.txt".to_owned(),
                    modified: Some("2026-12-02T17:55:00Z".to_owned()),
                    visited: None,
                    attr_quote: '"',
                    extra_attr: None,
                },
                XbelSpec {
                    href: "https://example.com/remote.pdf".to_owned(),
                    modified: Some("2026-12-02T17:59:00Z".to_owned()),
                    visited: None,
                    attr_quote: '"',
                    extra_attr: None,
                },
            ],
            limit: 2,
            now_unix: 1_796_234_400,
        })
        .weight(2),
    );
}

fn attributes_and_limits(out: &mut Vec<Choice<LauncherAction>>) {
    out.push(Choice::exact(LauncherAction::XbelParseCheck {
        entries: vec![XbelSpec {
            href: "file:///home/alice/real.txt".to_owned(),
            modified: Some("2026-12-02T17:50:00Z".to_owned()),
            visited: None,
            attr_quote: '\'',
            extra_attr: Some("title='href=\"file:///home/alice/fake.txt\"'".to_owned()),
        }],
        limit: 5,
        now_unix: 1_796_234_400,
    }));
    out.push(Choice::exact(LauncherAction::XbelParseCheck {
        entries: vec![XbelSpec {
            href: "file:///home/alice/one.txt".to_owned(),
            modified: Some("2026-12-02T17:50:00Z".to_owned()),
            visited: None,
            attr_quote: '"',
            extra_attr: None,
        }],
        limit: 0,
        now_unix: 1_796_234_400,
    }));
}

fn timestamps(out: &mut Vec<Choice<LauncherAction>>) {
    for ts in [
        "2026-12-02T18:00:00Z",
        "2026-12-02T25:99:99Z",
        "2026X12Y02Z18A00B00Z",
        "2026-02-31T12:00:00Z",
        "2026-12-02T12:00:00+02:00",
        "not-a-timestamp",
        "",
    ] {
        out.push(Choice::exact(LauncherAction::Iso8601Check(ts.to_owned())));
    }
}
