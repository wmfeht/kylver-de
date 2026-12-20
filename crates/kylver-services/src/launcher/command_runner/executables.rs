// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

/// Checks whether `path` resolves (following symlinks via `std::fs::metadata`) to a regular file
/// with at least one Unix execute permission bit (`mode & 0o111 != 0`).
#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Scans an explicit list of directories in pure Rust, returning deduplicated executable basenames
/// sorted alphabetically.
///
/// Symlinks are followed via [`std::fs::metadata`] so symlinked system binaries (e.g.
/// `/usr/bin/sh`) are indexed properly, while broken symlinks, directories, and non-executable
/// files are ignored cleanly.
#[must_use]
pub fn scan_path_executables_from(dirs: &[PathBuf]) -> Vec<String> {
    let mut names = BTreeSet::new();
    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            index_executable(&mut names, entry);
        }
    }
    names.into_iter().collect()
}

fn index_executable(names: &mut BTreeSet<String>, entry: fs::DirEntry) {
    let file_name = entry.file_name();
    let Some(name) = file_name.to_str() else {
        return;
    };
    if name.is_empty() || names.contains(name) {
        return;
    }
    if is_executable_file(&entry.path()) {
        names.insert(name.to_owned());
    }
}

fn scan_path_executables_from_os(path_var: Option<&OsStr>) -> Vec<String> {
    let Some(path_var) = path_var else {
        return Vec::new();
    };
    let dirs: Vec<PathBuf> = std::env::split_paths(path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    scan_path_executables_from(&dirs)
}

/// Scans directories listed in the current process `PATH` environment variable and returns
/// deduplicated executable basenames sorted alphabetically.
#[must_use]
pub fn scan_path_executables() -> Vec<String> {
    let path_var = std::env::var_os("PATH");
    scan_path_executables_from_os(path_var.as_deref())
}

/// Cached, refreshable sorted index of executable basenames discovered on `$PATH`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathExecutableIndex {
    executables: Vec<String>,
}

impl PathExecutableIndex {
    /// Creates an index from an explicit list of executable names, deduplicating and sorting
    /// alphabetically.
    #[must_use]
    pub fn new(executables: Vec<String>) -> Self {
        let deduped: BTreeSet<String> = executables
            .into_iter()
            .filter_map(|name| {
                let trimmed = name.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            })
            .collect();
        Self {
            executables: deduped.into_iter().collect(),
        }
    }

    /// Scans `dirs` to build a deterministic [`PathExecutableIndex`].
    #[must_use]
    pub fn scan_from(dirs: &[PathBuf]) -> Self {
        Self {
            executables: scan_path_executables_from(dirs),
        }
    }

    /// Scans the current process `PATH` environment variable.
    #[must_use]
    pub fn scan_env() -> Self {
        Self {
            executables: scan_path_executables(),
        }
    }

    /// Re-scans `dirs` in place.
    pub fn refresh_from(&mut self, dirs: &[PathBuf]) {
        self.executables = scan_path_executables_from(dirs);
    }

    /// Re-scans the current process `PATH` environment variable in place.
    pub fn refresh_env(&mut self) {
        self.executables = scan_path_executables();
    }

    /// Returns the sorted, deduplicated slice of indexed executable basenames.
    #[must_use]
    pub fn executables(&self) -> &[String] {
        &self.executables
    }

    /// Returns the number of indexed executables.
    #[must_use]
    pub fn len(&self) -> usize {
        self.executables.len()
    }

    /// Returns `true` when no executables are indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.executables.is_empty()
    }

    /// Consumes this index and returns the sorted vector of executable basenames.
    #[must_use]
    pub fn into_vec(self) -> Vec<String> {
        self.executables
    }
}
