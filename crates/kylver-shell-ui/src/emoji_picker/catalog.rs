// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::picker_common::sanitize_local_path;

const BUNDLED_EMOJIS_JSON: &str = include_str!("../../../../data/emojis/emojis.json");
pub(super) const MAX_CATALOG_BYTES: u64 = 8 * 1024 * 1024;
static RECENTS_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const SYSTEM_DATA_PATHS: &[&str] = &[
    "/usr/share/kylver/emojis/emojis.json",
    "/usr/local/share/kylver/emojis/emojis.json",
];

pub(super) const CANONICAL_CATEGORIES: &[&str] = &[
    "Smileys & Emotion",
    "People & Body",
    "Animals & Nature",
    "Food & Drink",
    "Travel & Places",
    "Activities",
    "Objects",
    "Symbols & Flags",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmojiEntry {
    pub glyph: String,
    pub name: String,
    pub name_lower: String,
    pub keywords_display: String,
    pub search_blob: String,
    pub category: String,
}

#[derive(Clone, Debug)]
pub(super) struct LoadedCatalog {
    pub(super) entries: Vec<EmojiEntry>,
    pub(super) by_glyph: HashMap<String, usize>,
    pub(super) source: String,
}

pub(super) struct CatalogPaths<'a> {
    pub(super) explicit_path: &'a str,
    pub(super) config_path: &'a str,
}

pub(super) fn load_catalog(
    paths: CatalogPaths<'_>,
    inline_emojis: Option<&Value>,
) -> LoadedCatalog {
    if let Some(cat) = inline_emojis.and_then(|v| parse_catalog_value(v, "<inline>")) {
        return cat;
    }
    for path in candidate_dataset_paths(paths) {
        if let Some(cat) = try_read_catalog(&path) {
            return cat;
        }
    }
    serde_json::from_str::<Value>(BUNDLED_EMOJIS_JSON)
        .ok()
        .and_then(|val| parse_catalog_value(&val, "<bundled>"))
        .unwrap_or_else(|| LoadedCatalog {
            entries: Vec::new(),
            by_glyph: HashMap::new(),
            source: "<empty>".to_owned(),
        })
}

fn try_read_catalog(path: &Path) -> Option<LoadedCatalog> {
    let bytes = read_bounded_file(path, MAX_CATALOG_BYTES)?;
    let val = serde_json::from_slice::<Value>(&bytes).ok()?;
    parse_catalog_value(&val, &path.to_string_lossy())
}

fn read_bounded_file(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > max_bytes {
        return None;
    }
    let mut buf = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    (buf.len() as u64 <= max_bytes).then_some(buf)
}

fn candidate_dataset_paths(paths: CatalogPaths<'_>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |p: PathBuf| {
        if !p.as_os_str().is_empty() && seen.insert(p.clone()) {
            out.push(p);
        }
    };
    if let Some(safe) = sanitize_local_path(Some(paths.explicit_path.trim())) {
        push(PathBuf::from(safe));
    }
    if let Some(safe) = sanitize_local_path(Some(paths.config_path.trim())) {
        push(PathBuf::from(safe));
    }
    if let Some(data_dir) = xdg_data_dir() {
        push(data_dir.join("kylver/emojis/emojis.json"));
    }
    for sys in SYSTEM_DATA_PATHS {
        push(PathBuf::from(sys));
    }
    out
}

fn parse_catalog_value(val: &Value, source: &str) -> Option<LoadedCatalog> {
    let arr = val
        .as_array()
        .or_else(|| val.get("emojis").and_then(Value::as_array))?;
    let mut entries = Vec::with_capacity(arr.len());
    let mut by_glyph = HashMap::with_capacity(arr.len());
    for item in arr {
        let Some(entry) = parse_emoji_item(item) else {
            continue;
        };
        if by_glyph.contains_key(&entry.glyph) {
            continue;
        }
        let idx = entries.len();
        by_glyph.insert(entry.glyph.clone(), idx);
        entries.push(entry);
    }
    if entries.is_empty() {
        return None;
    }
    Some(LoadedCatalog {
        entries,
        by_glyph,
        source: source.to_owned(),
    })
}

fn parse_emoji_item(item: &Value) -> Option<EmojiEntry> {
    let glyph = first_non_empty_str(item, &["glyph", "e", "emoji", "char"])?;
    let (keywords, keywords_display) =
        normalize_keywords(item.get("keywords").or_else(|| item.get("k")));
    let name =
        first_non_empty_str(item, &["name", "label"]).unwrap_or_else(|| derive_name(&keywords));
    let category =
        first_non_empty_str(item, &["category", "group"]).unwrap_or_else(|| "Objects".to_owned());
    let name_lower = name.to_lowercase();
    let search_blob = format!(
        "{name_lower} {} {} {glyph}",
        keywords.to_lowercase(),
        category.to_lowercase()
    );
    Some(EmojiEntry {
        glyph,
        name,
        name_lower,
        keywords_display,
        search_blob,
        category,
    })
}

fn first_non_empty_str(obj: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn normalize_keywords(raw: Option<&Value>) -> (String, String) {
    match raw {
        Some(Value::String(s)) => {
            let parts: Vec<&str> = s.split_whitespace().collect();
            (parts.join(" "), parts.join(" \u{00b7} "))
        }
        Some(Value::Array(arr)) => {
            let parts: Vec<&str> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            (parts.join(" "), parts.join(" \u{00b7} "))
        }
        _ => (String::new(), String::new()),
    }
}

fn derive_name(keywords: &str) -> String {
    if keywords.is_empty() {
        return "Emoji".to_owned();
    }
    keywords
        .split_whitespace()
        .take(3)
        .map(|w| w.replace('_', " "))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn resolve_recents_path(explicit_path: &str) -> Option<PathBuf> {
    let trimmed = explicit_path.trim();
    if !trimmed.is_empty() {
        return sanitize_local_path(Some(trimmed)).map(PathBuf::from);
    }
    kylver_services::kylver_state_dir().map(|dir| dir.join("emojis/recents.json"))
}

pub(super) fn load_recents(path: Option<&Path>, max_recents: usize) -> Vec<String> {
    let Some(path) = path else {
        return Vec::new();
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    arr.iter()
        .filter_map(extract_recent_glyph)
        .filter(|g| seen.insert(g.to_owned()))
        .take(max_recents)
        .map(ToOwned::to_owned)
        .collect()
}

fn extract_recent_glyph(item: &Value) -> Option<&str> {
    let glyph = match item {
        Value::String(s) => Some(s.as_str()),
        Value::Object(_) => ["glyph", "e", "emoji"]
            .iter()
            .find_map(|k| item.get(*k).and_then(Value::as_str)),
        _ => None,
    };
    glyph.filter(|s| !s.is_empty())
}

pub(super) fn temp_recents_path(path: &Path, seq: u64) -> std::io::Result<PathBuf> {
    let mut name = path
        .file_name()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing filename"))?
        .to_os_string();
    name.push(format!(".tmp.{}.{seq}", std::process::id()));
    Ok(path.with_file_name(name))
}

pub(super) fn save_recents_atomic(path: &Path, recents: &[String]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string(recents).map_err(std::io::Error::other)?;
    let seq = RECENTS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = temp_recents_path(path, seq)?;
    std::fs::write(&tmp, json)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn xdg_data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".local/share"))
}
