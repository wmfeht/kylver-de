// SPDX-License-Identifier: MIT

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use kylver_compositor::toplevel_icon::PREFERRED_ICON_SIZES;
use tear_host::Failure;

use super::{ICON_APP_ID, ToplevelIconApp};

pub fn decode_png_rgba(path: &Path) -> Result<(u32, u32, [u8; 4]), Failure> {
    let file = File::open(path)
        .map_err(|e| Failure::assert("open-icon-png", format!("failed opening {path:?}: {e}")))?;
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder
        .read_info()
        .map_err(|e| Failure::assert("read-png-info", format!("invalid PNG {path:?}: {e}")))?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| Failure::assert("png-size", format!("no PNG buffer size for {path:?}")))?;
    let mut buf = vec![0u8; size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| Failure::assert("decode-png", format!("decode PNG failed {path:?}: {e}")))?;
    if buf.len() < 4 {
        return Err(Failure::assert(
            "png-short",
            format!("decoded PNG too short: {}", buf.len()),
        ));
    }
    Ok((info.width, info.height, [buf[0], buf[1], buf[2], buf[3]]))
}

fn check_cache_permissions(path: &Path) -> Result<(), Failure> {
    let file_mode = fs::metadata(path)
        .map_err(|e| Failure::assert("png-meta", format!("stat {path:?}: {e}")))?
        .permissions()
        .mode()
        & 0o777;
    if file_mode != 0o600 {
        return Err(Failure::assert(
            "png-mode",
            format!("expected cached PNG mode 0600, got {file_mode:o} on {path:?}"),
        ));
    }
    if let Some(parent) = path.parent() {
        let dir_mode = fs::metadata(parent)
            .map_err(|e| Failure::assert("dir-meta", format!("stat {parent:?}: {e}")))?
            .permissions()
            .mode()
            & 0o777;
        if dir_mode != 0o700 {
            return Err(Failure::assert(
                "dir-mode",
                format!("expected icon cache dir mode 0700, got {dir_mode:o} on {parent:?}"),
            ));
        }
    }
    Ok(())
}

pub fn check_invariants(app: &mut ToplevelIconApp) -> Result<(), Failure> {
    if let Some(ref fail) = app.recorded_failure {
        return Err(fail.clone());
    }
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "protocol-error",
            format!("unexpected Wayland protocol error: {err}"),
        ));
    }
    if app.client.data.icon_mgr_global.map(|(_, v)| v) != Some(1) {
        return Err(Failure::assert(
            "icon-global-version",
            format!(
                "expected xdg_toplevel_icon_manager_v1 v1, got {:?}",
                app.client.data.icon_mgr_global
            ),
        ));
    }
    if app.client.data.icon_sizes != PREFERRED_ICON_SIZES || app.client.data.icon_done_count != 1 {
        return Err(Failure::assert(
            "icon-preferred-sizes",
            format!(
                "expected sizes={PREFERRED_ICON_SIZES:?} done=1, got sizes={:?} done={}",
                app.client.data.icon_sizes, app.client.data.icon_done_count
            ),
        ));
    }

    let Some(win_id) = app.state.find_window_by_app_id(ICON_APP_ID) else {
        if app.state.toplevel_icon.cached_file_count() != 0 {
            return Err(Failure::assert(
                "leaked-icon-files",
                "cached icon PNG leaked after toplevel destroy",
            ));
        }
        for path in &app.prev_cached_paths {
            if path.exists() {
                return Err(Failure::assert(
                    "stale-icon-file",
                    format!("icon PNG still exists after destroy: {path:?}"),
                ));
            }
        }
        return Ok(());
    };

    let (actual_name, actual_path) = app.state.toplevel_icon.window_icon_metadata(win_id);
    if actual_name != app.committed_icon.icon_name {
        return Err(Failure::assert(
            "icon-name-mismatch",
            format!(
                "expected icon_name={:?}, got {actual_name:?}",
                app.committed_icon.icon_name
            ),
        ));
    }

    match (app.committed_icon.buffer_size, app.committed_icon.rgba) {
        (Some(expected_dim), Some(expected_rgba)) => {
            let Some(path_str) = actual_path else {
                return Err(Failure::assert(
                    "missing-icon-path",
                    "expected cached PNG icon_path when buffer icon committed",
                ));
            };
            let path = Path::new(&path_str);
            check_cache_permissions(path)?;
            let (w, h, rgba) = decode_png_rgba(path)?;
            if (w, h) != (expected_dim, expected_dim) || rgba != expected_rgba {
                return Err(Failure::assert(
                    "icon-pixels-mismatch",
                    format!(
                        "expected {expected_dim}x{expected_dim} {expected_rgba:?}, got {w}x{h} {rgba:?}"
                    ),
                ));
            }
            for old in &app.prev_cached_paths {
                if old != path && old.exists() {
                    return Err(Failure::assert(
                        "old-icon-file-leaked",
                        format!("superseded icon PNG still exists: {old:?}"),
                    ));
                }
            }
        }
        _ => {
            if actual_path.is_some() || app.state.toplevel_icon.cached_file_count() != 0 {
                return Err(Failure::assert(
                    "unexpected-icon-path",
                    format!("expected no cached PNG when cleared, got {actual_path:?}"),
                ));
            }
            for old in &app.prev_cached_paths {
                if old.exists() {
                    return Err(Failure::assert(
                        "cleared-icon-file-leaked",
                        format!("cleared icon PNG still exists: {old:?}"),
                    ));
                }
            }
        }
    }
    Ok(())
}
