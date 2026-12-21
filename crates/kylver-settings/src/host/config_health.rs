// SPDX-License-Identifier: MIT

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::host::theme_ops::write_file_atomic;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConfigFileKind {
    Shell,
    Keybinds,
    Input,
    Sync,
}

impl ConfigFileKind {
    pub const ALL: [Self; 4] = [Self::Shell, Self::Keybinds, Self::Input, Self::Sync];

    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Shell => "shell.toml",
            Self::Keybinds => "keybinds.toml",
            Self::Input => "input.toml",
            Self::Sync => "sync.toml",
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Keybinds => "keybinds",
            Self::Input => "input",
            Self::Sync => "sync",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ConfigFileStatus {
    #[default]
    Missing,
    Ok,
    ParseError {
        path: PathBuf,
        message: String,
    },
}

impl ConfigFileStatus {
    #[must_use]
    pub const fn is_error(&self) -> bool {
        matches!(self, Self::ParseError { .. })
    }

    #[must_use]
    pub fn error(&self) -> Option<(&Path, &str)> {
        match self {
            Self::ParseError { path, message } => Some((path.as_path(), message.as_str())),
            Self::Missing | Self::Ok => None,
        }
    }

    #[must_use]
    pub fn write_guard_error(&self, kind: ConfigFileKind) -> Option<String> {
        let (path, message) = self.error()?;
        Some(format!(
            "Refusing to overwrite malformed {} ({}): {message}",
            kind.file_name(),
            path.display()
        ))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigHealth {
    pub shell: ConfigFileStatus,
    pub keybinds: ConfigFileStatus,
    pub input: ConfigFileStatus,
    pub sync: ConfigFileStatus,
}

impl ConfigHealth {
    #[must_use]
    pub const fn status(&self, kind: ConfigFileKind) -> &ConfigFileStatus {
        match kind {
            ConfigFileKind::Shell => &self.shell,
            ConfigFileKind::Keybinds => &self.keybinds,
            ConfigFileKind::Input => &self.input,
            ConfigFileKind::Sync => &self.sync,
        }
    }

    pub fn set(&mut self, kind: ConfigFileKind, status: ConfigFileStatus) {
        match kind {
            ConfigFileKind::Shell => self.shell = status,
            ConfigFileKind::Keybinds => self.keybinds = status,
            ConfigFileKind::Input => self.input = status,
            ConfigFileKind::Sync => self.sync = status,
        }
    }

    #[must_use]
    pub fn error_for(&self, kind: ConfigFileKind) -> Option<(&Path, &str)> {
        self.status(kind).error()
    }

    #[must_use]
    pub fn write_guard_error(&self, kind: ConfigFileKind) -> Option<String> {
        self.status(kind).write_guard_error(kind)
    }
}

pub(super) fn backup_and_reset_file(
    path: &Path,
    default_bytes: &[u8],
) -> Result<Option<PathBuf>, String> {
    let existing = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            return Err(format!("Could not read {}: {err}", path.display()));
        }
    };

    let backup_path = if let Some(bytes) = existing {
        Some(write_timestamped_backup(path, &bytes)?)
    } else {
        None
    };

    write_file_atomic(path, default_bytes)?;
    Ok(backup_path)
}

fn write_timestamped_backup(path: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let stamp = utc_timestamp_compact(SystemTime::now());
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    for attempt in 0u32..1000 {
        let candidate_name = if attempt == 0 {
            format!("{file_name}.bak-{stamp}")
        } else {
            format!("{file_name}.bak-{stamp}-{attempt}")
        };
        let candidate = parent.join(candidate_name);
        match write_new_file(&candidate, bytes) {
            Ok(true) => return Ok(candidate),
            Ok(false) => continue,
            Err(err) => return Err(err),
        }
    }
    Err(format!(
        "Could not allocate unique backup filename for {}",
        path.display()
    ))
}

pub(super) fn create_reset_backup(
    backup_root: &Path,
    targets: &[(&str, PathBuf)],
) -> Result<Option<PathBuf>, String> {
    let snapshots = read_backup_snapshots(targets)?;
    if snapshots.is_empty() {
        return Ok(None);
    }

    fs::create_dir_all(backup_root).map_err(|err| {
        format!(
            "Could not create backup directory {}: {err}",
            backup_root.display()
        )
    })?;
    let dir = allocate_backup_dir(backup_root)?;
    if let Err(err) = write_backup_snapshots(&dir, &snapshots) {
        let _ = fs::remove_dir_all(&dir);
        return Err(err);
    }
    Ok(Some(dir))
}

fn read_backup_snapshots<'a>(
    targets: &[(&'a str, PathBuf)],
) -> Result<Vec<(&'a str, Vec<u8>)>, String> {
    let mut snapshots = Vec::new();
    for (name, path) in targets {
        match fs::read(path) {
            Ok(bytes) => snapshots.push((*name, bytes)),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "Could not read {} for backup: {err}",
                    path.display()
                ));
            }
        }
    }
    Ok(snapshots)
}

fn write_backup_snapshots(dir: &Path, snapshots: &[(&str, Vec<u8>)]) -> Result<(), String> {
    for (name, bytes) in snapshots {
        let dest = dir.join(name);
        if !write_new_file(&dest, bytes)? {
            return Err(format!("Backup file already exists at {}", dest.display()));
        }
    }
    Ok(())
}

fn allocate_backup_dir(backup_root: &Path) -> Result<PathBuf, String> {
    let stamp = utc_timestamp_compact(SystemTime::now());
    for attempt in 0u32..1000 {
        let name = backup_dir_name(&stamp, attempt);
        let candidate = backup_root.join(name);
        if try_create_backup_dir(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(format!(
        "Could not allocate unique backup directory in {}",
        backup_root.display()
    ))
}

fn backup_dir_name(stamp: &str, attempt: u32) -> String {
    if attempt == 0 {
        format!("reset-{stamp}")
    } else {
        format!("reset-{stamp}-{attempt}")
    }
}

fn try_create_backup_dir(candidate: &Path) -> Result<bool, String> {
    match fs::create_dir(candidate) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(format!(
            "Could not create backup directory {}: {err}",
            candidate.display()
        )),
    }
}

fn write_new_file(candidate: &Path, bytes: &[u8]) -> Result<bool, String> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(candidate)
    {
        Ok(mut file) => {
            file.write_all(bytes)
                .and_then(|()| file.sync_all())
                .map_err(|err| {
                    let _ = fs::remove_file(candidate);
                    format!("Could not write backup {}: {err}", candidate.display())
                })?;
            Ok(true)
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(err) => Err(format!(
            "Could not create backup {}: {err}",
            candidate.display()
        )),
    }
}

fn utc_timestamp_compact(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}-{hour:02}{min:02}{sec:02}")
}

// Howard Hinnant's civil_from_days algorithm (UTC proleptic Gregorian calendar).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}
