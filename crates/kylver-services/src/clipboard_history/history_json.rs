// SPDX-License-Identifier: MIT

use super::{ClipboardEntry, ClipboardEntryType};

/// Parses `clipboard-history.json` (tolerating legacy bare strings and missing `id` fields).
#[must_use]
pub fn parse_history_json(raw: &str) -> Vec<ClipboardEntry> {
    let Ok(values) = serde_json::from_str::<Vec<serde_json::Value>>(raw) else {
        return Vec::new();
    };
    let mut entries = Vec::with_capacity(values.len());
    for value in values {
        if let Some(entry) = normalize_json_entry(value) {
            entries.push(entry);
        }
    }
    entries
}

fn parse_nonzero_u32(value: Option<&serde_json::Value>) -> Option<u32> {
    let raw = value.and_then(serde_json::Value::as_u64)?;
    let parsed = u32::try_from(raw).ok()?;
    (parsed > 0).then_some(parsed)
}

fn parse_nonzero_u64(value: Option<&serde_json::Value>) -> Option<u64> {
    let raw = value.and_then(serde_json::Value::as_u64)?;
    (raw > 0).then_some(raw)
}

fn normalize_json_entry(value: serde_json::Value) -> Option<ClipboardEntry> {
    if let Some(text) = value.as_str() {
        return normalize_text(text, None, false);
    }
    let obj = value.as_object()?;
    let kind = obj
        .get("type")
        .or_else(|| obj.get("kind"))
        .and_then(serde_json::Value::as_str)?;
    let pinned = obj
        .get("pinned")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    match kind {
        "text" => {
            let text = obj.get("text").and_then(serde_json::Value::as_str)?;
            normalize_text(text, obj.get("capturedAt"), pinned)
        }
        "image" => normalize_image(obj, pinned),
        _ => None,
    }
}

fn normalize_text(
    text: &str,
    captured_at: Option<&serde_json::Value>,
    pinned: bool,
) -> Option<ClipboardEntry> {
    if text.trim().is_empty() {
        return None;
    }
    let captured_at = captured_at
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let mut entry = ClipboardEntry {
        id: String::new(),
        entry_type: ClipboardEntryType::Text,
        text: Some(text.to_owned()),
        path: None,
        mime: None,
        captured_at,
        inode: None,
        generation: None,
        pinned,
        width: None,
        height: None,
        size_bytes: None,
    };
    entry.id = entry.compute_id();
    Some(entry)
}

fn normalize_image(
    obj: &serde_json::Map<String, serde_json::Value>,
    pinned: bool,
) -> Option<ClipboardEntry> {
    let path = obj.get("path").and_then(serde_json::Value::as_str)?;
    if path.trim().is_empty() {
        return None;
    }
    let mime = obj
        .get("mime")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("image/png")
        .to_owned();
    let captured_at = obj
        .get("capturedAt")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let inode = obj
        .get("inode")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let generation = obj.get("gen").and_then(serde_json::Value::as_u64);
    let width = parse_nonzero_u32(obj.get("width"));
    let height = parse_nonzero_u32(obj.get("height"));
    let size_bytes = parse_nonzero_u64(obj.get("size_bytes"));
    let mut entry = ClipboardEntry {
        id: String::new(),
        entry_type: ClipboardEntryType::Image,
        text: None,
        path: Some(path.to_owned()),
        mime: Some(mime),
        captured_at,
        inode,
        generation,
        pinned,
        width,
        height,
        size_bytes,
    };
    entry.id = entry.compute_id();
    Some(entry)
}
