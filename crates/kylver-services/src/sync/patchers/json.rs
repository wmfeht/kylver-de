// SPDX-License-Identifier: MIT

use super::has_non_null_patch_entry;
use crate::ServiceError;

/// Strips JSONC single-line (`//`) and block (`/* ... */`) comments plus trailing commas before
/// `}` and `]` outside JSON string literals, producing strict RFC 8259 JSON.
///
/// # Errors
/// Returns [`ServiceError::Config`] if `input` contains an unterminated `/*` block comment.
pub fn strip_jsonc_comments_and_trailing_commas(input: &str) -> Result<String, ServiceError> {
    let src = input.strip_prefix('\u{feff}').unwrap_or(input);
    let no_comments = strip_jsonc_comments(src)?;
    Ok(strip_json_trailing_commas(&no_comments))
}

fn copy_string(chars: &mut std::str::Chars<'_>, out: &mut String) {
    out.push('"');
    while let Some(ch) = chars.next() {
        out.push(ch);
        match ch {
            '"' => break,
            '\\' => out.extend(chars.next()),
            _ => {}
        }
    }
}

fn strip_jsonc_comments(input: &str) -> Result<String, ServiceError> {
    let mut chars = input.chars();
    let mut out = String::with_capacity(input.len());
    while let Some(ch) = chars.next() {
        match ch {
            '"' => copy_string(&mut chars, &mut out),
            '/' if chars.as_str().starts_with('/') => {
                let rest = chars.as_str();
                chars = rest[rest.find('\n').unwrap_or(rest.len())..].chars();
            }
            '/' if chars.as_str().starts_with('*') => {
                chars.next();
                let (comment, rest) = chars.as_str().split_once("*/").ok_or_else(|| {
                    ServiceError::Config(
                        "unterminated `/*` block comment in JSONC document".to_owned(),
                    )
                })?;
                out.extend(comment.chars().filter(|&c| c == '\n'));
                chars = rest.chars();
            }
            _ => out.push(ch),
        }
    }
    Ok(out)
}

fn strip_json_trailing_commas(input: &str) -> String {
    let mut chars = input.chars();
    let mut out = String::with_capacity(input.len());
    while let Some(ch) = chars.next() {
        match ch {
            '"' => copy_string(&mut chars, &mut out),
            ',' if chars.as_str().trim_start().starts_with(['}', ']']) => {}
            _ => out.push(ch),
        }
    }
    out
}

/// Deep-merges `patch` into an optional existing JSON/JSONC document, preserving unrelated keys.
///
/// - `null` values in `patch` delete the corresponding key if present.
/// - Nested JSON objects merge recursively.
/// - Arrays and primitive values replace the target key.
/// - Outputs pretty-formatted JSON with a trailing newline.
///
/// # Errors
/// Returns [`ServiceError::Json`] or [`ServiceError::Config`] if `existing` is malformed JSON/JSONC
/// (including unterminated block comments) or does not have a JSON object root.
pub fn apply_json_merge(
    existing: Option<&str>,
    patch: &serde_json::Map<String, serde_json::Value>,
) -> Result<String, ServiceError> {
    let mut root = match existing {
        Some(raw) if !raw.trim().is_empty() => {
            let cleaned = strip_jsonc_comments_and_trailing_commas(raw)?;
            let parsed: serde_json::Value = serde_json::from_str(&cleaned)?;
            match parsed {
                serde_json::Value::Object(map) => map,
                _ => {
                    return Err(ServiceError::Config(
                        "merge_json target document root must be a JSON object".to_owned(),
                    ));
                }
            }
        }
        _ => serde_json::Map::new(),
    };

    deep_merge_json_map(&mut root, patch);
    let mut rendered = serde_json::to_string_pretty(&serde_json::Value::Object(root))?;
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
}

fn deep_merge_json_map(
    base: &mut serde_json::Map<String, serde_json::Value>,
    patch: &serde_json::Map<String, serde_json::Value>,
) {
    for (key, value) in patch {
        match value {
            serde_json::Value::Null => {
                base.remove(key);
            }
            serde_json::Value::Object(patch_sub) => match base.get_mut(key) {
                Some(serde_json::Value::Object(base_sub)) => {
                    deep_merge_json_map(base_sub, patch_sub);
                }
                _ => {
                    if has_non_null_patch_entry(patch_sub) {
                        let mut fresh = serde_json::Map::new();
                        deep_merge_json_map(&mut fresh, patch_sub);
                        base.insert(key.clone(), serde_json::Value::Object(fresh));
                    }
                }
            },
            other => {
                base.insert(key.clone(), other.clone());
            }
        }
    }
}
