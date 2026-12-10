//! Pure-Rust XDG recently-used files parser (`~/.local/share/recently-used.xbel`).
//!
//! Reads the standard Freedesktop XBEL bookmark file written by desktop applications, verifying
//! local paths exist on disk and formatting relative timestamps + `~/` parent paths.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub use crate::launcher::model::RecentFile;

/// Discovers the standard XDG `recently-used.xbel` location.
#[must_use]
pub fn default_recent_xbel_path() -> PathBuf {
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(data_home).join("recently-used.xbel");
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from);
    home.join(".local/share/recently-used.xbel")
}

/// Loads up to `limit` newest existing local recent files from `xbel_path`.
#[must_use]
pub fn load_recent_files(xbel_path: &Path, limit: usize) -> Vec<RecentFile> {
    if limit == 0 {
        return Vec::new();
    }
    let Ok(raw) = fs::read_to_string(xbel_path) else {
        return Vec::new();
    };
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let now = now_unix_seconds();
    parse_recent_xbel(&raw, home.as_deref(), now, true, limit)
}

/// Parses raw XBEL XML content into up to `limit` newest [`RecentFile`] entries.
///
/// When `check_exists` is `true`, entries whose paths do not currently exist on disk are skipped.
#[must_use]
pub fn parse_recent_xbel(
    raw: &str,
    home: Option<&Path>,
    now_unix: i64,
    check_exists: bool,
    limit: usize,
) -> Vec<RecentFile> {
    if limit == 0 {
        return Vec::new();
    }
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut rest = raw;

    while let Some(start) = rest.find("<bookmark ") {
        let after_open = &rest[start + "<bookmark ".len()..];
        let Some(tag_end) = after_open.find('>') else {
            break;
        };
        let attrs = &after_open[..tag_end];
        rest = &after_open[tag_end + 1..];

        let Some(href_raw) = extract_xml_attr(attrs, "href") else {
            continue;
        };
        let href = unescape_xml(&href_raw);
        let Some(path) = file_uri_to_path(&href) else {
            continue;
        };
        if !seen.insert(path.clone()) {
            continue;
        }
        let is_dir = if check_exists {
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            meta.is_dir()
        } else {
            false
        };

        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
        else {
            continue;
        };

        let modified_unix = extract_xml_attr(attrs, "modified")
            .or_else(|| extract_xml_attr(attrs, "visited"))
            .or_else(|| extract_xml_attr(attrs, "added"))
            .and_then(|ts| parse_iso8601_unix(&ts))
            .unwrap_or(0);

        let parent_display = path
            .parent()
            .map_or_else(String::new, |p| contract_home(p, home));
        let relative_time = format_relative_time(modified_unix, now_unix);

        entries.push(RecentFile {
            path,
            name,
            parent_display,
            is_dir,
            modified_unix,
            relative_time,
        });
    }

    entries.sort_by(|a, b| {
        b.modified_unix
            .cmp(&a.modified_unix)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    entries.truncate(limit);
    entries
}

fn extract_xml_attr(attrs: &str, key: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let needle = format!("{key}={quote}");
        if let Some(idx) = attrs.find(&needle) {
            let value_start = idx + needle.len();
            let tail = &attrs[value_start..];
            if let Some(end) = tail.find(quote) {
                return Some(tail[..end].to_owned());
            }
        }
    }
    None
}

/// Single-pass XML entity decoder supporting standard named entities and decimal/hex numeric
/// character references without double-unescaping (e.g. `&amp;lt;` decodes to literal `&lt;`).
fn unescape_xml(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'&' {
            let search_end = (i + 16).min(bytes.len());
            if let Some(rel_semi) = bytes[i + 1..search_end].iter().position(|&b| b == b';') {
                let semi = i + 1 + rel_semi;
                let entity = &input[i + 1..semi];
                if let Some(decoded) = decode_xml_entity(entity) {
                    out.push(decoded);
                    i = semi + 1;
                    continue;
                }
            }
        }
        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn decode_xml_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "apos" => Some('\''),
        "quot" => Some('"'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        _ => {
            let numeric = entity.strip_prefix('#')?;
            let code_point = if let Some(hex) = numeric
                .strip_prefix('x')
                .or_else(|| numeric.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                numeric.parse::<u32>().ok()?
            };
            if code_point == 0 {
                return None;
            }
            char::from_u32(code_point)
        }
    }
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .strip_prefix("file://localhost/")
        .map(|s| format!("/{s}"))
        .or_else(|| uri.strip_prefix("file:///").map(|s| format!("/{s}")))?;
    let decoded = percent_decode(&rest)?;
    if decoded.contains('\0') {
        return None;
    }
    Some(PathBuf::from(decoded))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex_digit(bytes[i + 1])?;
            let lo = hex_digit(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn contract_home(path: &Path, home: Option<&Path>) -> String {
    if let Some(home_dir) = home {
        if path == home_dir {
            return "~".to_owned();
        }
        if let Ok(stripped) = path.strip_prefix(home_dir) {
            return format!("~/{}", stripped.display());
        }
    }
    path.display().to_string()
}

fn now_unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Parses an RFC-3339 / ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SS(.frac)?Z`) into Unix seconds.
#[must_use]
pub fn parse_iso8601_unix(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let min: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

/// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    let month = u32::try_from(m).unwrap_or(1);
    let day = u32::try_from(d).unwrap_or(1);
    (year, month, day)
}

/// Formats a compact relative timestamp (`just now`, `12 min ago`, `1h ago`, `yesterday`, `Mon`,
/// `Oct 13`).
#[must_use]
pub fn format_relative_time(timestamp: i64, now: i64) -> String {
    if timestamp <= 0 || now <= 0 {
        return "recently".to_owned();
    }
    let delta = now.saturating_sub(timestamp);
    if delta < 60 {
        return "just now".to_owned();
    }
    if delta < 3_600 {
        return format!("{} min ago", delta / 60);
    }
    if delta < 86_400 {
        return format!("{}h ago", delta / 3_600);
    }
    let days = delta / 86_400;
    if days == 1 {
        return "yesterday".to_owned();
    }
    if days < 7 {
        const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
        let day_num = timestamp.div_euclid(86_400);
        let wd = usize::try_from((day_num + 4).rem_euclid(7)).unwrap_or(0);
        return WEEKDAYS[wd].to_owned();
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (_year, month, day) = civil_from_days(timestamp.div_euclid(86_400));
    let month_name = MONTHS
        .get(usize::try_from(month.saturating_sub(1)).unwrap_or(0))
        .copied()
        .unwrap_or("Jan");
    format!("{month_name} {day}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xbel_bookmarks_and_formats_relative_time() {
        let now = parse_iso8601_unix("2026-12-02T18:00:00Z").expect("now");
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="file:///home/alice/work/reviews/Q4-capacity-review.pdf" modified="2026-12-02T17:48:00Z"/>
  <bookmark href="file:///home/alice/Pictures/datacenter/rack%20B7.jpg" modified="2026-12-02T17:00:00Z"/>
  <bookmark href="file:///home/alice/work/infra/values-prod.yaml" modified="2026-12-01T15:00:00Z"/>
  <bookmark href="file:///home/alice/notes/incident-2291.md" modified="2026-11-30T10:00:00Z"/>
  <bookmark href="https://example.com/ignored" modified="2026-12-02T17:59:00Z"/>
</xbel>"#;

        let files = parse_recent_xbel(xml, Some(Path::new("/home/alice")), now, false, 10);
        assert_eq!(files.len(), 4);
        assert_eq!(files[0].name, "Q4-capacity-review.pdf");
        assert_eq!(files[0].relative_time, "12 min ago");
        assert_eq!(files[0].parent_display, "~/work/reviews");
        assert_eq!(files[0].subtitle(), "12 min ago · ~/work/reviews");
        assert_eq!(files[1].name, "rack B7.jpg");
        assert_eq!(files[1].relative_time, "1h ago");
        assert_eq!(files[2].relative_time, "yesterday");
        assert_eq!(files[3].relative_time, "Mon");
    }

    #[test]
    fn load_recent_files_filters_nonexistent_disk_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let existing = dir.path().join("notes & plan.md");
        fs::write(&existing, b"# Notes").expect("write existing");
        let missing = dir.path().join("deleted.txt");

        let xbel_path = dir.path().join("recently-used.xbel");
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="file://{}" modified="2026-12-02T17:55:00Z"/>
  <bookmark href="file://{}" modified="2026-12-02T17:59:00Z"/>
</xbel>"#,
            existing.display().to_string().replace('&', "&amp;"),
            missing.display()
        );
        fs::write(&xbel_path, xml).expect("write xbel");

        let files = load_recent_files(&xbel_path, 5);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, existing);
        assert_eq!(files[0].name, "notes & plan.md");
    }

    #[test]
    fn unescape_xml_decodes_single_pass_and_numeric_entities() {
        assert_eq!(unescape_xml("&amp;lt;"), "&lt;");
        assert_eq!(
            unescape_xml("Alice&#39;s &amp; Bob&#x27;s"),
            "Alice's & Bob's"
        );
        assert_eq!(unescape_xml("&amp;#39;"), "&#39;");
        assert_eq!(unescape_xml("&unknown; &"), "&unknown; &");
    }
}
