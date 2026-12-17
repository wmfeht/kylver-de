// SPDX-License-Identifier: MIT

//! Capture destinations, including the XDG defaults.

use chrono::Local;
use std::{fs, path::PathBuf};

pub(super) fn screenshot_path(raw: Option<String>) -> Result<PathBuf, String> {
    prepare_path(raw, default_screenshot_path, "screenshot")
}

pub(super) fn recording_path(raw: Option<String>) -> Result<PathBuf, String> {
    prepare_path(raw, default_recording_path, "recordings")
}

fn prepare_path(
    raw: Option<String>,
    default: fn() -> PathBuf,
    kind: &str,
) -> Result<PathBuf, String> {
    let path = match raw {
        Some(raw) if !raw.trim().is_empty() => PathBuf::from(raw),
        _ => default(),
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            format!(
                "failed to create {kind} directory {}: {err}",
                parent.display()
            )
        })?;
    }
    Ok(path)
}

fn default_screenshot_path() -> PathBuf {
    let base = resolve_xdg_user_dir("XDG_PICTURES_DIR", "Pictures").join("Screenshots");
    let stamp = Local::now().format("%Y-%m-%d-%H%M%S");
    base.join(format!("kylver-{stamp}.png"))
}

fn default_recording_path() -> PathBuf {
    let base = resolve_xdg_user_dir("XDG_VIDEOS_DIR", "Videos").join("Recordings");
    let stamp = Local::now().format("%Y-%m-%d-%H%M%S");
    base.join(format!("kylver-{stamp}.mp4"))
}

fn resolve_xdg_user_dir(env_key: &str, home_subdir: &str) -> PathBuf {
    if let Some(val) = std::env::var_os(env_key).filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(home_subdir);
    }
    PathBuf::from("/tmp/kylver-captures")
}
