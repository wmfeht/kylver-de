// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;

use kylver_compositor::session_management::{
    MAX_SESSIONS, MAX_TOPLEVELS_PER_SESSION, SESSION_DIR_MODE, SESSION_FILE_MODE,
    is_valid_generated_session_id,
};
use kylver_core::rules::PlacementSource;
use tear_host::Failure;

use super::SessionManagementApp;

fn mode_bits(path: &std::path::Path) -> Result<u32, Failure> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| Failure::assert("inv-stat", format!("stat {path:?}: {e}")))?;
    Ok(meta.permissions().mode() & 0o777)
}

pub fn check_invariants(app: &mut SessionManagementApp) -> Result<(), Failure> {
    if let Some(ref fail) = app.recorded_failure {
        return Err(fail.clone());
    }
    if let Some(ref err) = app.active_protocol_error {
        return Err(Failure::assert(
            "unexpected-protocol-error",
            format!("unexpected Wayland protocol error during model run: {err}"),
        ));
    }

    let expected_active = app.live_session_count();
    let actual_active = app.state.session_management.active_session_count();
    if actual_active != expected_active {
        return Err(Failure::assert(
            "inv-active-session-count",
            format!("active_session_count mismatch: actual={actual_active} expected={expected_active}"),
        ));
    }

    let expected_tracked = app.live_tracked_window_count();
    let actual_tracked = app.state.session_management.tracked_window_count();
    if actual_tracked != expected_tracked {
        return Err(Failure::assert(
            "inv-tracked-window-count",
            format!("tracked_window_count mismatch: actual={actual_tracked} expected={expected_tracked}"),
        ));
    }

    for win_id in app.state.session_management.tracked_window_ids() {
        let Some(win) = app.state.core.window(win_id) else {
            return Err(Failure::assert(
                "inv-dangling-tracked-window",
                format!("session_management tracks missing window {win_id:?}"),
            ));
        };
        if win.floating
            && let Some(rect) = win.floating_rect
        {
            let usable = app.state.core.usable_rect_for_output(win.output);
            if rect.width <= 0.0
                || rect.height <= 0.0
                || rect.width > usable.width + 1.0
                || rect.height > usable.height + 1.0
            {
                return Err(Failure::assert(
                    "inv-floating-rect-bounds",
                    format!(
                        "floating rect {rect:?} exceeds usable {usable:?} for {win_id:?}"
                    ),
                ));
            }
        }
    }

    let mut live_owners = HashSet::new();
    for entry in app.sessions.values().filter(|s| s.alive) {
        if !is_valid_generated_session_id(&entry.session_id) {
            return Err(Failure::assert(
                "inv-session-id-format",
                format!("invalid generated session_id: {}", entry.session_id),
            ));
        }
        if !live_owners.insert((entry.namespace_key, entry.session_id.clone())) {
            return Err(Failure::assert(
                "inv-duplicate-active-owner",
                format!(
                    "two live sessions claim ({}, {})",
                    entry.namespace_key, entry.session_id
                ),
            ));
        }
    }

    for (&ws, win) in &app.windows {
        if win.expected_source_session_restore
            && let Some(win_id) = win.win_id
            && app.state.window_placement_source(win_id) != PlacementSource::SessionRestore
        {
            return Err(Failure::assert(
                "inv-session-restore-source",
                format!(
                    "{ws:?} lost PlacementSource::SessionRestore, got {:?}",
                    app.state.window_placement_source(win_id)
                ),
            ));
        }
    }

    if app.store_dir.exists() {
        let dir_mode = mode_bits(&app.store_dir)?;
        if dir_mode != SESSION_DIR_MODE {
            return Err(Failure::assert(
                "inv-store-dir-mode",
                format!("expected store dir mode {SESSION_DIR_MODE:#o}, got {dir_mode:#o}"),
            ));
        }
        let mut json_count = 0usize;
        let entries = fs::read_dir(&app.store_dir)
            .map_err(|e| Failure::assert("inv-read-dir", format!("{e}")))?;
        for item in entries {
            let entry = item.map_err(|e| Failure::assert("inv-dir-entry", format!("{e}")))?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.contains(".tmp.") {
                return Err(Failure::assert(
                    "inv-leftover-tmp",
                    format!("leftover temp file in session store: {name}"),
                ));
            }
            if let Some(stem) = name.strip_suffix(".json") {
                if !is_valid_generated_session_id(stem) {
                    continue;
                }
                json_count += 1;
                let file_mode = mode_bits(&path)?;
                if file_mode != SESSION_FILE_MODE {
                    return Err(Failure::assert(
                        "inv-session-file-mode",
                        format!("expected {SESSION_FILE_MODE:#o} for {name}, got {file_mode:#o}"),
                    ));
                }
                let raw = fs::read(&path)
                    .map_err(|e| Failure::assert("inv-read-file", format!("{name}: {e}")))?;
                let val: serde_json::Value = serde_json::from_slice(&raw)
                    .map_err(|e| Failure::assert("inv-parse-file", format!("{name}: {e}")))?;
                let tl_len = val
                    .get("toplevels")
                    .and_then(serde_json::Value::as_object)
                    .map_or(0, serde_json::Map::len);
                if tl_len > MAX_TOPLEVELS_PER_SESSION {
                    return Err(Failure::assert(
                        "inv-max-toplevels",
                        format!("{name} has {tl_len} > {MAX_TOPLEVELS_PER_SESSION} toplevels"),
                    ));
                }
            }
        }
        if json_count > MAX_SESSIONS {
            return Err(Failure::assert(
                "inv-max-sessions",
                format!("store dir has {json_count} > {MAX_SESSIONS} session files"),
            ));
        }
    }

    Ok(())
}
