// SPDX-License-Identifier: MIT

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SearchExclusions {
    folder_names: Vec<String>,
    directories: Vec<PathBuf>,
}

impl SearchExclusions {
    #[must_use]
    pub fn is_directory_path(raw: &str) -> bool {
        raw.starts_with('~') || raw.contains('/')
    }

    pub fn normalize_entry(raw: &str) -> Result<String, &'static str> {
        Self::normalize_entry_with_home(raw, &home_dir())
    }

    pub fn normalize_entry_with_home(raw: &str, home: &Path) -> Result<String, &'static str> {
        let trimmed = validate_raw_entry(raw)?;
        if !Self::is_directory_path(trimmed) {
            if matches!(trimmed, "." | "..") {
                return Err("Enter a folder name, not . or ..");
            }
            return Ok(trimmed.to_owned());
        }
        let path = resolve_directory_path(trimmed, home)?;
        normalize_resolved_path(&path, home)
    }

    #[must_use]
    pub fn from_strings(raw: &[String]) -> Self {
        Self::from_strings_with_home(raw, &home_dir())
    }

    #[must_use]
    pub fn from_strings_with_home(raw: &[String], home: &Path) -> Self {
        let mut exclusions = Self::default();
        for item in raw {
            let Ok(normalized) = Self::normalize_entry_with_home(item, home) else {
                continue;
            };
            if Path::new(&normalized).is_absolute() {
                exclusions.directories.push(PathBuf::from(normalized));
            } else {
                exclusions
                    .folder_names
                    .push(normalized.to_ascii_lowercase());
            }
        }
        exclusions.folder_names.sort();
        exclusions.folder_names.dedup();
        exclusions.directories.sort();
        exclusions.directories.dedup();
        exclusions
    }

    #[must_use]
    pub fn is_excluded(&self, path: &Path, name: &OsStr, is_directory: bool) -> bool {
        self.directories.iter().any(|dir| path.starts_with(dir))
            || (is_directory && self.matches_folder(name))
            || self.has_excluded_ancestor(path)
    }

    fn has_excluded_ancestor(&self, path: &Path) -> bool {
        !self.folder_names.is_empty()
            && path
                .ancestors()
                .skip(1)
                .filter_map(Path::file_name)
                .any(|name| self.matches_folder(name))
    }

    fn matches_folder(&self, name: &OsStr) -> bool {
        let name = name.to_string_lossy();
        self.folder_names
            .iter()
            .any(|folder| name.eq_ignore_ascii_case(folder))
    }
}

fn validate_raw_entry(raw: &str) -> Result<&str, &'static str> {
    let input = raw.trim();
    if input.is_empty() {
        return Err("Enter a folder name or directory path.");
    }
    if input.contains('\0') {
        return Err("Exclusions cannot contain NUL characters.");
    }
    let trimmed = input.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "~" {
        return Err("Cannot exclude root or entire home directory.");
    }
    Ok(trimmed)
}

fn normalize_resolved_path(path: &Path, home: &Path) -> Result<String, &'static str> {
    // Collapsing .. lexically would change the meaning of paths through symlinks.
    if path.components().any(|part| part == Component::ParentDir) {
        return Err("Directory paths cannot contain ..");
    }
    let normalized: PathBuf = path.components().collect();
    if normalized == Path::new("/") || normalized == home {
        return Err("Cannot exclude root or entire home directory.");
    }
    Ok(normalized.to_string_lossy().into_owned())
}

fn resolve_directory_path(trimmed: &str, home: &Path) -> Result<PathBuf, &'static str> {
    if let Some(rest) = trimmed.strip_prefix("~/") {
        Ok(home.join(rest.trim_start_matches('/')))
    } else if trimmed.starts_with('/') {
        Ok(PathBuf::from(trimmed))
    } else {
        Err("Directory paths must start with / or ~/")
    }
}

#[cfg(test)]
mod tests;
