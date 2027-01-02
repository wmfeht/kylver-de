// SPDX-License-Identifier: MIT

use anyhow::{Result, bail};
use serde_json::{Map, Value};

use super::types::DesktopTrace;

const STRIPPED_KEYS: &[&str] = &[
    "path",
    "dir",
    "manifest_path",
    "entry_path",
    "package_root",
    "output",
    "output_id",
    "outputs",
    "monitor",
    "permissions",
    "grants",
    "secret",
    "token",
    "user",
    "username",
    "hostname",
    "home",
    "env",
    "pid",
    "argv",
    "program",
    "stdout",
    "stderr",
    "live_data",
];

const OUTPUT_ID_PREFIXES: &[&str] = &[
    "dp-",
    "hdmi-",
    "edp-",
    "lvds-",
    "dvi-",
    "vga-",
    "wl-",
    "headless-",
];

pub fn export_sanitized_trace(trace: &DesktopTrace) -> Result<Value> {
    let raw = serde_json::to_value(trace)?;
    let sanitized = sanitize_trace_json(&raw);
    validate_sanitized_trace_json(&sanitized)?;
    Ok(sanitized)
}

#[must_use]
pub fn sanitize_trace_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut clean = Map::new();
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if STRIPPED_KEYS.iter().any(|&banned| banned == lower) {
                    continue;
                }
                clean.insert(k.clone(), sanitize_trace_json(v));
            }
            Value::Object(clean)
        }
        Value::Array(items) => Value::Array(items.iter().map(sanitize_trace_json).collect()),
        Value::String(s) if contains_sensitive_string(s) => Value::String("[redacted]".to_owned()),
        other => other.clone(),
    }
}

pub fn validate_sanitized_trace_json(value: &Value) -> Result<()> {
    validate_value_at(value, "$")
}

fn validate_value_at(value: &Value, path: &str) -> Result<()> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if STRIPPED_KEYS.iter().any(|&banned| banned == lower) {
                    bail!("sanitized trace contains disallowed key `{k}` at {path}");
                }
                validate_value_at(v, &format!("{path}.{k}"))?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                validate_value_at(item, &format!("{path}[{idx}]"))?;
            }
            Ok(())
        }
        Value::String(s) => {
            if s != "[redacted]" && contains_sensitive_string(s) {
                bail!("sanitized trace contains local path or output ID at {path}: `{s}`");
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[must_use]
pub fn contains_sensitive_string(raw: &str) -> bool {
    looks_like_abs_fs_path(raw) || looks_like_output_id(raw)
}

fn looks_like_abs_fs_path(raw: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "/home/", "/users/", "/root/", "/tmp/", "/var/", "/usr/", "/etc/", "/run/", "/opt/",
        "/mnt/", "/media/", "/proc/", "/sys/", "/nix/", "~/", "file://", "\\\\",
    ];
    let lower = raw.to_ascii_lowercase();
    PREFIXES.iter().any(|p| lower.contains(p)) || has_windows_drive_path(raw)
}

fn has_windows_drive_path(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.windows(3).enumerate().any(|(i, w)| {
        let boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        boundary && w[0].is_ascii_alphabetic() && w[1] == b':' && (w[2] == b'\\' || w[2] == b'/')
    })
}

fn looks_like_output_id(raw: &str) -> bool {
    raw.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|tok| !tok.is_empty())
        .any(is_output_id_token)
}

fn is_output_id_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    OUTPUT_ID_PREFIXES.iter().any(|prefix| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.chars().any(|c| c.is_ascii_digit()))
    })
}
