// SPDX-License-Identifier: MIT

//! Host application detection (`$PATH` binaries, XDG paths, Flatpak app IDs) for external sync
//! targets with a mockable [`DetectEnv`] abstraction for pure unit testing.

use std::collections::BTreeSet;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use kylver_luau::SyncDetectSpec;
use kylver_tokens::XdgEnv;

use crate::sync::sandbox::expand_sync_path;

/// System-wide Flatpak application directory checked alongside the per-user Flatpak root.
pub const SYSTEM_FLATPAK_APP_DIR: &str = "/var/lib/flatpak/app";

/// Host environment probe used to evaluate `[detect]` rules in sync plugin manifests.
pub trait DetectEnv: Send + Sync {
    /// Returns `true` if an executable named `name` is present on `$PATH`.
    fn binary_exists(&self, name: &str) -> bool;
    /// Returns `true` if `path` exists on disk (file or directory).
    fn path_exists(&self, path: &Path) -> bool;
    /// Returns `true` if Flatpak application `app_id` is installed in user or system Flatpak dirs.
    fn flatpak_installed(&self, app_id: &str) -> bool;
}

/// Live host filesystem and `$PATH` implementation of [`DetectEnv`].
#[derive(Clone, Debug)]
pub struct HostDetectEnv {
    path_dirs: Vec<PathBuf>,
    flatpak_app_dirs: Vec<PathBuf>,
}

impl Default for HostDetectEnv {
    fn default() -> Self {
        Self::from_env(&XdgEnv::from_env())
    }
}

impl HostDetectEnv {
    /// Builds a [`HostDetectEnv`] reading `$PATH` from the current environment and Flatpak app
    /// roots from `xdg` (`$XDG_DATA_HOME/flatpak/app` and `/var/lib/flatpak/app`).
    #[must_use]
    pub fn from_env(xdg: &XdgEnv) -> Self {
        let path_dirs = std::env::var_os("PATH")
            .map(|raw| {
                std::env::split_paths(&raw)
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let mut flatpak_app_dirs = Vec::new();
        if let Some(data_home) = xdg.data_home() {
            flatpak_app_dirs.push(data_home.join("flatpak").join("app"));
        }
        flatpak_app_dirs.push(PathBuf::from(SYSTEM_FLATPAK_APP_DIR));

        Self {
            path_dirs,
            flatpak_app_dirs,
        }
    }

    /// Builds a [`HostDetectEnv`] with explicit `$PATH` directories and Flatpak application roots.
    #[must_use]
    pub const fn new(path_dirs: Vec<PathBuf>, flatpak_app_dirs: Vec<PathBuf>) -> Self {
        Self {
            path_dirs,
            flatpak_app_dirs,
        }
    }
}

fn missing_or_path_like(name: &str) -> bool {
    name.is_empty() || name.contains('/') || name.contains('\\')
}

impl DetectEnv for HostDetectEnv {
    fn binary_exists(&self, name: &str) -> bool {
        let trimmed = name.trim();
        if missing_or_path_like(trimmed) || trimmed.contains('\0') {
            return false;
        }
        self.path_dirs.iter().any(|dir| {
            let candidate = dir.join(trimmed);
            let Ok(meta) = std::fs::metadata(&candidate) else {
                return false;
            };
            if !meta.is_file() {
                return false;
            }
            #[cfg(unix)]
            {
                (meta.permissions().mode() & 0o111) != 0
            }
            #[cfg(not(unix))]
            {
                true
            }
        })
    }

    fn path_exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn flatpak_installed(&self, app_id: &str) -> bool {
        let trimmed = app_id.trim();
        if missing_or_path_like(trimmed) {
            return false;
        }
        if trimmed.contains("..") || trimmed.contains('\0') {
            return false;
        }
        self.flatpak_app_dirs
            .iter()
            .any(|root| root.join(trimmed).is_dir())
    }
}

/// Deterministic in-memory [`DetectEnv`] for hermetic unit and integration tests.
#[derive(Clone, Debug, Default)]
pub struct MockDetectEnv {
    /// Simulated executables present on `$PATH`.
    pub binaries: BTreeSet<String>,
    /// Simulated filesystem paths considered present.
    pub paths: BTreeSet<PathBuf>,
    /// Simulated installed Flatpak application IDs.
    pub flatpaks: BTreeSet<String>,
    /// When `true`, falls back to checking real filesystem existence in addition to [`Self::paths`].
    pub check_real_paths: bool,
}

impl MockDetectEnv {
    /// Registers an executable name as present on `$PATH`.
    #[must_use]
    pub fn with_binary(mut self, name: impl Into<String>) -> Self {
        self.binaries.insert(name.into());
        self
    }

    /// Registers an expanded filesystem path as present.
    #[must_use]
    pub fn with_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.paths.insert(path.into());
        self
    }

    /// Registers a Flatpak application ID as installed.
    #[must_use]
    pub fn with_flatpak(mut self, app_id: impl Into<String>) -> Self {
        self.flatpaks.insert(app_id.into());
        self
    }
}

impl DetectEnv for MockDetectEnv {
    fn binary_exists(&self, name: &str) -> bool {
        self.binaries.contains(name)
    }

    fn path_exists(&self, path: &Path) -> bool {
        self.paths.contains(path) || (self.check_real_paths && path.exists())
    }

    fn flatpak_installed(&self, app_id: &str) -> bool {
        self.flatpaks.contains(app_id)
    }
}

/// Evaluates `spec` against `env` and `xdg`, returning `true` if any declared binary, anchored
/// path, or Flatpak application ID is detected.
#[must_use]
pub fn detect_target(spec: &SyncDetectSpec, env: &dyn DetectEnv, xdg: &XdgEnv) -> bool {
    if spec.binaries.iter().any(|bin| env.binary_exists(bin)) {
        return true;
    }

    for logical_path in &spec.paths {
        if let Ok(expanded) = expand_sync_path(logical_path, xdg)
            && env.path_exists(&expanded)
        {
            return true;
        }
    }

    spec.flatpaks.iter().any(|id| env.flatpak_installed(id))
}
