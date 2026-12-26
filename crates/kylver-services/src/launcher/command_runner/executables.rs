// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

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

#[must_use]
pub fn scan_path_executables() -> Vec<String> {
    let path_var = std::env::var_os("PATH");
    scan_path_executables_from_os(path_var.as_deref())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathExecutableIndex {
    executables: Vec<String>,
}

impl PathExecutableIndex {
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

    #[must_use]
    pub fn scan_from(dirs: &[PathBuf]) -> Self {
        Self {
            executables: scan_path_executables_from(dirs),
        }
    }

    #[must_use]
    pub fn scan_env() -> Self {
        Self {
            executables: scan_path_executables(),
        }
    }

    pub fn refresh_from(&mut self, dirs: &[PathBuf]) {
        self.executables = scan_path_executables_from(dirs);
    }

    pub fn refresh_env(&mut self) {
        self.executables = scan_path_executables();
    }

    #[must_use]
    pub fn executables(&self) -> &[String] {
        &self.executables
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.executables.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.executables.is_empty()
    }

    #[must_use]
    pub fn into_vec(self) -> Vec<String> {
        self.executables
    }
}
