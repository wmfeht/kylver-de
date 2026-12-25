// SPDX-License-Identifier: MIT

//! Pure-Rust XDG recently-used files parser (`~/.local/share/recently-used.xbel`).
//!
//! Reads the standard Freedesktop XBEL bookmark file written by desktop applications, verifying
//! local paths exist on disk and formatting relative timestamps + `~/` parent paths.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::write_file_atomic;
pub use crate::launcher::model::RecentFile;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecentFilesStatus {
    #[default]
    Empty,
    Loaded,
    Disabled,
    Unavailable,
}

impl RecentFilesStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Loaded => "loaded",
            Self::Disabled => "disabled",
            Self::Unavailable => "unavailable",
        }
    }
}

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
    load_recent_files_with_status(xbel_path, limit).0
}

#[must_use]
pub fn load_recent_files_with_status(
    xbel_path: &Path,
    limit: usize,
) -> (Vec<RecentFile>, RecentFilesStatus) {
    if limit == 0 {
        return (Vec::new(), RecentFilesStatus::Disabled);
    }
    let raw = match fs::read_to_string(xbel_path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), RecentFilesStatus::Empty);
        }
        Err(_) => return (Vec::new(), RecentFilesStatus::Unavailable),
    };
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let now = now_unix_seconds();
    let files = parse_recent_xbel(&raw, home.as_deref(), now, true, limit);
    let status = if files.is_empty() {
        RecentFilesStatus::Empty
    } else {
        RecentFilesStatus::Loaded
    };
    (files, status)
}

pub fn remove_recent_file(xbel_path: &Path, target_path: &Path) -> Result<bool, ServiceError> {
    let raw = match fs::read_to_string(xbel_path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(source) => return Err(ServiceError::Io(source)),
    };
    let (updated, removed) = remove_recent_xbel_entry(&raw, target_path);
    if removed {
        write_file_atomic(xbel_path, updated.as_bytes())?;
    }
    Ok(removed)
}

#[must_use]
pub fn remove_recent_xbel_entry(raw: &str, target_path: &Path) -> (String, bool) {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    let mut removed = false;
    while let Some(start) = rest.find("<bookmark ") {
        let Some((attrs, tag_end, end_offset)) = bookmark_span(&rest[start..]) else {
            break;
        };
        let matches = Bookmark(attrs)
            .path()
            .is_some_and(|path| path == target_path);
        if matches {
            out.push_str(strip_trailing_indent(&rest[..start]));
            rest = strip_leading_newline(&rest[start + end_offset..]);
            removed = true;
        } else {
            out.push_str(&rest[..start + tag_end]);
            rest = &rest[start + tag_end..];
        }
    }
    out.push_str(rest);
    (out, removed)
}

fn bookmark_span(slice: &str) -> Option<(&str, usize, usize)> {
    let open_end = slice.find('>')?;
    let attrs = &slice["<bookmark ".len()..open_end];
    let after_open = open_end + 1;
    if attrs.trim_end().ends_with('/') {
        return Some((attrs, after_open, after_open));
    }
    let close_rel = slice[after_open..].find("</bookmark>")?;
    let end_offset = after_open + close_rel + "</bookmark>".len();
    Some((attrs, end_offset, end_offset))
}

fn strip_trailing_indent(prefix: &str) -> &str {
    let trimmed = prefix.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() || trimmed.ends_with('\n') {
        trimmed
    } else {
        prefix
    }
}

fn strip_leading_newline(suffix: &str) -> &str {
    suffix
        .strip_prefix("\r\n")
        .or_else(|| suffix.strip_prefix('\n'))
        .unwrap_or(suffix)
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
    let mut index = RecentIndex {
        home,
        now_unix,
        check_exists,
        entries: Vec::new(),
        seen_indices: HashMap::new(),
    };
    let mut rest = raw;
    while let Some((_, after_open)) = rest.split_once("<bookmark ") {
        let Some((attrs, remaining)) = after_open.split_once('>') else {
            break;
        };
        rest = remaining;
        index.record(Bookmark(attrs));
    }
    index.newest(limit)
}

struct RecentIndex<'a> {
    home: Option<&'a Path>,
    now_unix: i64,
    check_exists: bool,
    entries: Vec<RecentFile>,
    // Cache rejected paths too, so duplicates never retry a failed metadata lookup.
    seen_indices: HashMap<PathBuf, Option<usize>>,
}

impl RecentIndex<'_> {
    fn record(&mut self, bookmark: Bookmark<'_>) {
        let Some(path) = bookmark.path() else {
            return;
        };
        if let Some(&index) = self.seen_indices.get(&path) {
            if let Some(file) = index.and_then(|i| self.entries.get_mut(i)) {
                bookmark.refresh(file, self.now_unix);
            }
            return;
        }
        let index = self.new_file(&path, bookmark).map(|file| {
            let index = self.entries.len();
            self.entries.push(file);
            index
        });
        self.seen_indices.insert(path, index);
    }

    fn new_file(&self, path: &Path, bookmark: Bookmark<'_>) -> Option<RecentFile> {
        let is_dir = if self.check_exists {
            fs::metadata(path).ok()?.is_dir()
        } else {
            false
        };
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)?;
        let modified_unix = bookmark.timestamp();
        let parent_display = path
            .parent()
            .map_or_else(String::new, |p| contract_home(p, self.home));
        Some(RecentFile {
            path: path.to_path_buf(),
            name,
            parent_display,
            is_dir,
            modified_unix,
            relative_time: format_relative_time(modified_unix, self.now_unix),
        })
    }

    fn newest(mut self, limit: usize) -> Vec<RecentFile> {
        self.entries.sort_by(|a, b| {
            b.modified_unix
                .cmp(&a.modified_unix)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        self.entries.truncate(limit);
        self.entries
    }
}

struct Bookmark<'a>(&'a str);

impl Bookmark<'_> {
    fn path(&self) -> Option<PathBuf> {
        let href = self.attr("href")?;
        file_uri_to_path(&unescape_xml(href))
    }

    fn timestamp(&self) -> i64 {
        let parse = |key| self.attr(key).and_then(parse_iso8601_unix);
        ["modified", "visited"]
            .into_iter()
            .filter_map(parse)
            .max()
            .or_else(|| parse("added"))
            .unwrap_or(0)
    }

    fn refresh(&self, file: &mut RecentFile, now_unix: i64) {
        let modified_unix = self.timestamp();
        if modified_unix > file.modified_unix {
            file.modified_unix = modified_unix;
            file.relative_time = format_relative_time(modified_unix, now_unix);
        }
    }

    fn attr(&self, key: &str) -> Option<&str> {
        ['"', '\''].into_iter().find_map(|quote| {
            let needle = format!("{key}={quote}");
            let (_, tail) = self.0.split_once(&needle)?;
            let (value, _) = tail.split_once(quote)?;
            Some(value)
        })
    }
}

/// Single-pass XML entity decoder supporting standard named entities and decimal/hex numeric
/// character references without double-unescaping (e.g. `&amp;lt;` decodes to literal `&lt;`).
fn unescape_xml(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((decoded, len)) = entity_prefix(&input[i..])
        {
            out.push(decoded);
            i += len;
            continue;
        }
        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn entity_prefix(input: &str) -> Option<(char, usize)> {
    let bytes = input.as_bytes();
    let end = bytes[1..bytes.len().min(16)]
        .iter()
        .position(|&b| b == b';')?
        + 1;
    Some((decode_xml_entity(&input[1..end])?, end + 1))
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

/// Parses an RFC-3339 / ISO-8601 timestamp (`YYYY-MM-DD[Tt ]HH:MM:SS(.frac)?(Z|z|±HH:MM)`) into
/// Unix seconds.
#[must_use]
pub fn parse_iso8601_unix(input: &str) -> Option<i64> {
    let bytes = input.trim().as_bytes();
    // Minimum valid length is 20 bytes: "YYYY-MM-DDTHH:MM:SSZ"
    if bytes.len() < 20 {
        return None;
    }
    if !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    let date = CivilDate::parse(bytes.first_chunk()?)?;
    let time = parse_clock(bytes[11..].first_chunk()?)?;
    let offset = parse_offset(skip_fraction(&bytes[19..])?)?;
    Some(date.days_since_epoch() * 86_400 + time - offset)
}

fn parse_clock(bytes: &[u8; 8]) -> Option<i64> {
    if bytes[5] != b':' {
        return None;
    }
    let minutes = parse_hours_minutes(&bytes[..5])?;
    let seconds = parse_ascii_digits(&bytes[6..])?;
    (seconds < 60).then(|| minutes * 60 + i64::from(seconds))
}

fn parse_hours_minutes(bytes: &[u8]) -> Option<i64> {
    let [h1, h2, b':', m1, m2] = bytes else {
        return None;
    };
    let hour = i64::from(parse_ascii_digits(&[*h1, *h2])?);
    let min = i64::from(parse_ascii_digits(&[*m1, *m2])?);
    (hour < 24 && min < 60).then_some(hour * 60 + min)
}

fn skip_fraction(tail: &[u8]) -> Option<&[u8]> {
    let Some(after_dot) = tail.strip_prefix(b".") else {
        return Some(tail);
    };
    let len = after_dot.iter().take_while(|b| b.is_ascii_digit()).count();
    (len > 0).then(|| &after_dot[len..])
}

fn parse_offset(tail: &[u8]) -> Option<i64> {
    match tail {
        [b'Z' | b'z'] => Some(0),
        [b'+', clock @ ..] => Some(parse_hours_minutes(clock)? * 60),
        [b'-', clock @ ..] => Some(-parse_hours_minutes(clock)? * 60),
        _ => None,
    }
}

fn parse_ascii_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut value: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(value)
}

struct CivilDate {
    year: i64,
    month: u32,
    day: u32,
}

impl CivilDate {
    fn parse(bytes: &[u8; 10]) -> Option<Self> {
        if bytes[4] != b'-' || bytes[7] != b'-' {
            return None;
        }
        let date = Self {
            year: i64::from(parse_ascii_digits(&bytes[0..4])?),
            month: parse_ascii_digits(&bytes[5..7])?,
            day: parse_ascii_digits(&bytes[8..10])?,
        };
        let max_day = date.days_in_month()?;
        (1..=max_day).contains(&date.day).then_some(date)
    }

    fn is_leap_year(&self) -> bool {
        let year = self.year;
        (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
    }

    fn days_in_month(&self) -> Option<u32> {
        match self.month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
            4 | 6 | 9 | 11 => Some(30),
            2 => Some(if self.is_leap_year() { 29 } else { 28 }),
            _ => None,
        }
    }

    /// Howard Hinnant's civil-to-days algorithm (days since 1970-01-01).
    fn days_since_epoch(self) -> i64 {
        let Self { year, month, day } = self;
        let y = if month <= 2 { year - 1 } else { year };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let m = i64::from(month);
        let d = i64::from(day);
        let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    fn from_days(z: i64) -> Self {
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
        Self { year, month, day }
    }

    fn month_day(&self) -> String {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let month_name = MONTHS
            .get(usize::try_from(self.month.saturating_sub(1)).unwrap_or(0))
            .copied()
            .unwrap_or("Jan");
        format!("{month_name} {}", self.day)
    }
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
    CivilDate::from_days(timestamp.div_euclid(86_400)).month_day()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_file_time(file: &RecentFile, name: &str, relative: &str) {
        assert_eq!(file.name, name);
        assert_eq!(file.relative_time, relative);
    }

    fn assert_modified(file: &RecentFile, timestamp: &str, relative: &str) {
        assert_eq!(
            file.modified_unix,
            parse_iso8601_unix(timestamp).expect("bookmark timestamp")
        );
        assert_eq!(file.relative_time, relative);
    }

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
        assert_file_time(&files[0], "Q4-capacity-review.pdf", "12 min ago");
        assert_eq!(files[0].parent_display, "~/work/reviews");
        assert_eq!(files[0].subtitle(), "12 min ago · ~/work/reviews");
        assert_file_time(&files[1], "rack B7.jpg", "1h ago");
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
    fn load_recent_files_with_status_distinguishes_disabled_empty_unavailable_and_loaded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.xbel");
        assert_eq!(
            load_recent_files_with_status(&missing, 0),
            (Vec::new(), RecentFilesStatus::Disabled)
        );
        assert_eq!(
            load_recent_files_with_status(&missing, 5),
            (Vec::new(), RecentFilesStatus::Empty)
        );

        let empty = dir.path().join("empty.xbel");
        fs::write(&empty, "").expect("write empty");
        assert_eq!(
            load_recent_files_with_status(&empty, 5),
            (Vec::new(), RecentFilesStatus::Empty)
        );

        let as_dir = dir.path().join("directory.xbel");
        fs::create_dir(&as_dir).expect("create dir");
        assert_eq!(
            load_recent_files_with_status(&as_dir, 5),
            (Vec::new(), RecentFilesStatus::Unavailable)
        );

        let invalid_utf8 = dir.path().join("invalid.xbel");
        fs::write(&invalid_utf8, [0xff, 0xfe]).expect("write invalid utf8");
        assert_eq!(
            load_recent_files_with_status(&invalid_utf8, 5),
            (Vec::new(), RecentFilesStatus::Unavailable)
        );

        let existing = dir.path().join("doc.txt");
        fs::write(&existing, b"hi").expect("write doc");
        let loaded_path = dir.path().join("loaded.xbel");
        fs::write(
            &loaded_path,
            format!(
                r#"<xbel><bookmark href="file://{}" modified="2026-12-02T17:55:00Z"/></xbel>"#,
                existing.display()
            ),
        )
        .expect("write loaded");
        let (files, status) = load_recent_files_with_status(&loaded_path, 5);
        assert_eq!(status, RecentFilesStatus::Loaded);
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn unescape_xml_decodes_single_pass_and_numeric_entities() {
        for (input, expected) in [
            ("&amp;lt;", "&lt;"),
            ("Alice&#39;s &amp; Bob&#x27;s", "Alice's & Bob's"),
            ("&amp;#39;", "&#39;"),
            ("&unknown; &", "&unknown; &"),
        ] {
            assert_eq!(unescape_xml(input), expected, "{input}");
        }
    }

    #[test]
    fn deduplicates_xbel_bookmarks_retaining_newest_timestamp() {
        let now = parse_iso8601_unix("2026-12-02T18:00:00Z").expect("now");
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="file:///home/alice/older-first.txt" modified="2026-12-01T10:00:00Z"/>
  <bookmark href="file:///home/alice/middle.txt" modified="2026-12-02T17:30:00Z"/>
  <bookmark href="file:///home/alice/newer-first.txt" modified="2026-12-02T17:50:00Z"/>
  <bookmark href="file:///home/alice/equal.txt" modified="2026-12-02T17:00:00Z"/>
  <bookmark href="file:///home/alice/older-first.txt" modified="2026-12-02T17:55:00Z"/>
  <bookmark href="file:///home/alice/newer-first.txt" modified="2026-12-01T09:00:00Z"/>
  <bookmark href="file:///home/alice/equal.txt" modified="2026-12-02T17:00:00Z"/>
</xbel>"#;

        let files = parse_recent_xbel(xml, Some(Path::new("/home/alice")), now, false, 10);
        assert_eq!(files.len(), 4);

        assert_eq!(files[0].name, "older-first.txt");
        assert_modified(&files[0], "2026-12-02T17:55:00Z", "5 min ago");

        assert_eq!(files[1].name, "newer-first.txt");
        assert_modified(&files[1], "2026-12-02T17:50:00Z", "10 min ago");

        assert_file_time(&files[2], "middle.txt", "30 min ago");

        assert_eq!(files[3].name, "equal.txt");
        assert_modified(&files[3], "2026-12-02T17:00:00Z", "1h ago");

        // Verify limit truncation uses the updated newest timestamp.
        let top_two = parse_recent_xbel(xml, Some(Path::new("/home/alice")), now, false, 2);
        assert_eq!(top_two.len(), 2);
        assert_eq!(top_two[0].name, "older-first.txt");
        assert_eq!(top_two[1].name, "newer-first.txt");
    }

    #[test]
    fn deduplicates_xbel_bookmarks_across_uri_forms_and_timestamp_attrs() {
        let now = parse_iso8601_unix("2026-12-02T18:00:00Z").expect("now");
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="file:///home/alice/my%20doc.txt" modified="2026-12-02T25:99:99Z" added="2026-12-01T08:00:00Z"/>
  <bookmark href="file://localhost/home/alice/my%20doc.txt" visited="2026-12-02T17:45:00Z"/>
</xbel>"#;

        let files = parse_recent_xbel(xml, Some(Path::new("/home/alice")), now, false, 5);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, PathBuf::from("/home/alice/my doc.txt"));
        assert_modified(&files[0], "2026-12-02T17:45:00Z", "15 min ago");
    }

    #[test]
    fn parse_iso8601_unix_accepts_valid_rfc3339_timestamps() {
        assert_eq!(parse_iso8601_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_unix("1969-12-31T23:59:59Z"), Some(-1));
    }

    #[test]
    fn accepts_rfc3339_separator_variants() {
        assert_eq!(
            parse_iso8601_unix("  1970-01-01t00:00:00z  "),
            Some(0),
            "lowercase t/z and surrounding whitespace"
        );
        assert_eq!(
            parse_iso8601_unix("1970-01-01 00:00:00Z"),
            Some(0),
            "RFC 3339 space date-time separator"
        );
    }

    #[test]
    fn leap_day_precedes_march_by_one_day() {
        // Leap years: divisible by 4 (not 100) and divisible by 400.
        let feb29_2024 = parse_iso8601_unix("2024-02-29T12:34:56Z").expect("2024 leap day");
        let mar01_2024 = parse_iso8601_unix("2024-03-01T12:34:56Z").expect("2024 mar 1");
        assert_eq!(mar01_2024 - feb29_2024, 86_400);

        let feb29_2000 = parse_iso8601_unix("2000-02-29T00:00:00Z").expect("2000 leap day");
        let mar01_2000 = parse_iso8601_unix("2000-03-01T00:00:00Z").expect("2000 mar 1");
        assert_eq!(mar01_2000 - feb29_2000, 86_400);
    }

    #[test]
    fn fractions_and_utc_offsets_resolve_to_the_same_second() {
        let base = parse_iso8601_unix("2026-12-02T17:48:00Z").expect("base");
        for input in [
            "2026-12-02T17:48:00.1Z",
            "2026-12-02T17:48:00.123456Z",
            "2026-12-02T17:48:00.123456789Z",
            "2026-12-02T17:48:00+00:00",
            "2026-12-02T17:48:00-00:00",
            "2026-12-02T19:48:00+02:00",
            "2026-12-02T12:18:00.500-05:30",
        ] {
            assert_eq!(parse_iso8601_unix(input), Some(base), "{input}");
        }
    }

    #[test]
    fn utc_offsets_handle_epoch_and_day_boundaries() {
        assert_eq!(parse_iso8601_unix("1970-01-01T02:00:00+02:00"), Some(0));
        assert_eq!(parse_iso8601_unix("1969-12-31T19:00:00-05:00"), Some(0));
        assert_eq!(
            parse_iso8601_unix("2026-12-02T23:59:59+23:59"),
            Some(parse_iso8601_unix("2026-12-02T00:00:59Z").expect("offset boundary"))
        );
    }

    #[test]
    fn parse_iso8601_unix_rejects_invalid_dates_times_and_formatting() {
        let invalid_cases = [
            // Empty / too short / missing timezone
            "",
            "2025-01-01",
            "2025-01-01T00:00:00",
            "2025-01-01T00:00:00.123",
            // Invalid clock components
            "2025-01-01T24:00:00Z",
            "2025-01-01T25:99:99Z",
            "2025-01-01T12:60:00Z",
            "2025-01-01T12:00:60Z",
            // Invalid calendar components (month/day/leap year)
            "2025-00-01T00:00:00Z",
            "2025-13-01T00:00:00Z",
            "2025-01-00T00:00:00Z",
            "2025-01-32T00:00:00Z",
            "2025-04-31T00:00:00Z",
            "2025-06-31T00:00:00Z",
            "2025-09-31T00:00:00Z",
            "2025-11-31T00:00:00Z",
            "2025-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "2100-02-29T00:00:00Z",
            // Malformed separators
            "2025/01/01X00.00.00Z",
            "2025/01/01T00:00:00Z",
            "2025-01-01_00:00:00Z",
            "2025-01-01T00-00-00Z",
            // Signed or non-digit numeric fields
            "+025-01-01T00:00:00Z",
            "-025-01-01T00:00:00Z",
            "2025-+1-01T00:00:00Z",
            "2025-01-01T+0:00:00Z",
            // Bad fractional seconds
            "2025-01-01T00:00:00.Z",
            "2025-01-01T00:00:00.12aZ",
            "2025-01-01T00:00:00,123Z",
            // Bad timezone offsets and trailing garbage
            "2025-01-01T00:00:00+24:00",
            "2025-01-01T00:00:00-24:00",
            "2025-01-01T00:00:00+02:60",
            "2025-01-01T00:00:00+0200",
            "2025-01-01T00:00:00+02.00",
            "2025-01-01T00:00:00+02:00Z",
            "2025-01-01T00:00:00Zfoo",
            "2025-01-01T00:00:00Z extra",
            "2025-01-01T00:00:00🚀",
        ];

        for input in invalid_cases {
            assert_eq!(
                parse_iso8601_unix(input),
                None,
                "expected invalid timestamp to return None: {input:?}"
            );
        }
    }

    #[test]
    fn remove_recent_xbel_entry_drops_matching_self_closing_and_block_bookmarks() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<xbel version="1.0">
  <bookmark href="file:///home/alice/missing%20file.txt" modified="2026-12-02T17:48:00Z"/>
  <bookmark href="file:///home/alice/keep.txt" modified="2026-12-02T17:49:00Z">
    <info>
      <metadata owner="http://freedesktop.org"/>
    </info>
  </bookmark>
  <bookmark href="file:///home/alice/missing%20file.txt" modified="2026-12-02T17:50:00Z">
    <info/>
  </bookmark>
</xbel>
"#;
        let (updated, removed) =
            remove_recent_xbel_entry(xml, Path::new("/home/alice/missing file.txt"));
        assert!(removed);
        assert!(!updated.contains("missing%20file.txt"));
        assert!(updated.contains("keep.txt"));
        assert!(updated.contains("<metadata owner=\"http://freedesktop.org\"/>"));

        let (unchanged, removed_again) =
            remove_recent_xbel_entry(&updated, Path::new("/home/alice/missing file.txt"));
        assert!(!removed_again);
        assert_eq!(unchanged, updated);
    }

    #[test]
    fn remove_recent_file_handles_missing_and_unreadable_xbel() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing_xbel = dir.path().join("missing.xbel");
        assert!(
            !remove_recent_file(&missing_xbel, Path::new("/tmp/deleted.txt")).expect("missing ok")
        );

        let dir_xbel = dir.path().join("dir.xbel");
        fs::create_dir(&dir_xbel).expect("create dir");
        assert!(remove_recent_file(&dir_xbel, Path::new("/tmp/deleted.txt")).is_err());

        let xbel = dir.path().join("recently-used.xbel");
        let target = dir.path().join("gone.md");
        let keep = dir.path().join("stay.md");
        fs::write(&keep, b"ok").expect("write keep");
        fs::write(
            &xbel,
            format!(
                "<xbel>\n  <bookmark href=\"file://{}\" modified=\"2026-12-02T17:50:00Z\"/>\n  <bookmark href=\"file://{}\" modified=\"2026-12-02T17:49:00Z\"/>\n</xbel>\n",
                target.display(),
                keep.display()
            ),
        )
        .expect("write xbel");
        assert!(remove_recent_file(&xbel, &target).expect("remove ok"));
        let after = fs::read_to_string(&xbel).expect("read after");
        assert!(!after.contains("gone.md"));
        assert!(after.contains("stay.md"));
    }
}
