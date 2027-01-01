// SPDX-License-Identifier: MIT

use std::fs::File;
use std::io::Read;
use std::path::{Component, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kylver_luau::{HostError, HostResult, XdgPaths};

use std::path::Path;

use super::{FAST_BRIDGE_OP_TIMEOUT, MAX_FS_READ_BYTES, MAX_FS_WRITE_BYTES, RealHostBridge};

impl RealHostBridge {
    pub(super) fn validate_fs_path(&self, raw: &str) -> HostResult<PathBuf> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(HostError::InvalidArgument(
                "path must not be empty".to_owned(),
            ));
        }
        let expanded = expand_tilde(trimmed, &self.xdg.home);
        if expanded
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(HostError::InvalidArgument(
                "parent directory traversal (`..`) is not permitted".to_owned(),
            ));
        }
        Ok(expanded)
    }
}

pub(super) fn resolve_host_xdg_paths() -> XdgPaths {
    let home = std::env::var("HOME").unwrap_or_default();
    let config_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if home.is_empty() {
                String::new()
            } else {
                format!("{home}/.config")
            }
        });
    let state_home = std::env::var("XDG_STATE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if home.is_empty() {
                String::new()
            } else {
                format!("{home}/.local/state")
            }
        });
    let cache_home = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if home.is_empty() {
                String::new()
            } else {
                format!("{home}/.cache")
            }
        });
    let data_home = std::env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if home.is_empty() {
                String::new()
            } else {
                format!("{home}/.local/share")
            }
        });
    let runtime_dir = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|s| !s.is_empty());

    XdgPaths {
        home,
        config_home,
        state_home,
        cache_home,
        data_home,
        runtime_dir,
    }
}

fn expand_tilde(raw: &str, home: &str) -> PathBuf {
    if raw == "~" && !home.is_empty() {
        return PathBuf::from(home);
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

impl RealHostBridge {
    pub(super) fn read_file(&self, path: &str) -> HostResult<Vec<u8>> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "fs.read disabled in offline sandbox".to_owned(),
            ));
        }
        let target = self.validate_fs_path(path)?;
        self.try_block_on_timeout(
            FAST_BRIDGE_OP_TIMEOUT,
            "fs.read",
            self.hub.spawn_blocking(move || read_file_blocking(&target)),
        )?
        .map_err(|err| HostError::OperationFailed(format!("fs.read task failed: {err}")))?
    }

    pub(super) fn write_file(&self, path: &str, data: &[u8]) -> HostResult<()> {
        if self.offline_io_sandbox {
            return Err(HostError::Unsupported(
                "fs.write_atomic disabled in offline sandbox".to_owned(),
            ));
        }
        if data.len() > MAX_FS_WRITE_BYTES {
            return Err(HostError::InvalidArgument(format!(
                "write payload exceeds {MAX_FS_WRITE_BYTES} byte limit"
            )));
        }
        let target = self.validate_fs_path(path)?;
        let bytes = data.to_vec();
        self.try_block_on_timeout(
            FAST_BRIDGE_OP_TIMEOUT,
            "fs.write_atomic",
            self.hub
                .spawn_blocking(move || write_file_blocking(&target, &bytes)),
        )?
        .map_err(|err| HostError::OperationFailed(format!("fs.write_atomic task failed: {err}")))?
    }
}

fn read_file_blocking(target: &Path) -> HostResult<Vec<u8>> {
    let meta = std::fs::metadata(target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            HostError::NotFound(target.display().to_string())
        } else {
            HostError::OperationFailed(format!("stat {}: {err}", target.display()))
        }
    })?;
    if !meta.is_file() {
        return Err(HostError::InvalidArgument(format!(
            "path {} is not a regular file",
            target.display()
        )));
    }
    if meta.len() > MAX_FS_READ_BYTES {
        return Err(HostError::InvalidArgument(format!(
            "file {} exceeds {MAX_FS_READ_BYTES} byte read limit",
            target.display()
        )));
    }
    let file = File::open(target).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            HostError::NotFound(target.display().to_string())
        } else {
            HostError::OperationFailed(format!("open {}: {err}", target.display()))
        }
    })?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(64 * 1024));
    file.take(MAX_FS_READ_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|err| HostError::OperationFailed(format!("read {}: {err}", target.display())))?;
    if (buf.len() as u64) > MAX_FS_READ_BYTES {
        return Err(HostError::InvalidArgument(format!(
            "file {} exceeds {MAX_FS_READ_BYTES} byte read limit",
            target.display()
        )));
    }
    Ok(buf)
}

fn write_file_blocking(target: &Path, data: &[u8]) -> HostResult<()> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            HostError::OperationFailed(format!("mkdir {}: {err}", parent.display()))
        })?;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = target.with_extension(format!("tmp.{}.{stamp}", std::process::id()));
    std::fs::write(&tmp, data)
        .map_err(|err| HostError::OperationFailed(format!("write {}: {err}", tmp.display())))?;
    std::fs::rename(&tmp, target).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        HostError::OperationFailed(format!("rename {}: {err}", target.display()))
    })
}
