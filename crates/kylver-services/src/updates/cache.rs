// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use kylver_tokens::XdgEnv;
use kylver_tokens::updates::{
    CachedReleaseNotes, RELEASE_NOTES_CACHE_FILENAME, UPDATE_CHECK_CACHE_FILENAME,
    UPDATE_STATE_FILENAME, UpdateCheckCache, UpdateState,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::write_file_atomic_private;

#[derive(Clone, Debug, Default)]
pub struct UpdatePaths {
    pub check_cache: Option<PathBuf>,
    pub notes_cache: Option<PathBuf>,
    pub state_file: Option<PathBuf>,
}

impl UpdatePaths {
    #[must_use]
    pub fn from_xdg(xdg: &XdgEnv) -> Self {
        let cache_dir = xdg.cache_home().map(|dir| dir.join("kylver"));
        let state_dir = xdg.state_home().map(|dir| dir.join("kylver"));
        Self {
            check_cache: cache_dir
                .as_ref()
                .map(|dir| dir.join(UPDATE_CHECK_CACHE_FILENAME)),
            notes_cache: cache_dir
                .as_ref()
                .map(|dir| dir.join(RELEASE_NOTES_CACHE_FILENAME)),
            state_file: state_dir
                .as_ref()
                .map(|dir| dir.join(UPDATE_STATE_FILENAME)),
        }
    }

    #[must_use]
    pub fn from_root(root: &Path) -> Self {
        Self {
            check_cache: Some(root.join(UPDATE_CHECK_CACHE_FILENAME)),
            notes_cache: Some(root.join(RELEASE_NOTES_CACHE_FILENAME)),
            state_file: Some(root.join(UPDATE_STATE_FILENAME)),
        }
    }

    #[must_use]
    pub const fn none() -> Self {
        Self {
            check_cache: None,
            notes_cache: None,
            state_file: None,
        }
    }
}

#[must_use]
pub fn unix_seconds_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[must_use]
pub fn read_check_cache(path: &Path) -> Option<UpdateCheckCache> {
    read_toml_file(path)
}

pub fn write_check_cache(path: &Path, cache: &UpdateCheckCache) {
    write_toml_file(path, cache);
}

#[must_use]
pub fn read_notes_cache(path: &Path) -> Option<CachedReleaseNotes> {
    read_toml_file(path)
}

pub fn write_notes_cache(path: &Path, notes: &CachedReleaseNotes) {
    write_toml_file(path, notes);
}

#[must_use]
pub fn read_update_state(path: &Path) -> UpdateState {
    read_toml_file(path).unwrap_or_default()
}

pub fn write_update_state(path: &Path, state: &UpdateState) {
    write_toml_file(path, state);
}

fn read_toml_file<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let raw = fs::read_to_string(path).ok()?;
    toml::from_str(&raw).ok()
}

fn write_toml_file<T: Serialize>(path: &Path, value: &T) {
    let Ok(serialized) = toml::to_string_pretty(value) else {
        return;
    };
    if let Err(err) = write_file_atomic_private(path, serialized.as_bytes()) {
        tracing::warn!(%err, path = %path.display(), "failed to persist update metadata");
    }
}
