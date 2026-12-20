// SPDX-License-Identifier: MIT

//! Persistent per-workspace layout selection (`~/.config/kylver/layouts.toml`) with atomic saves
//! and safe normalization.

use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::error::LuauError;

const LAYOUTS_CONFIG_REL: &str = "kylver/layouts.toml";
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct RawWorkspaceLayoutsFile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    workspaces: BTreeMap<String, String>,
}

/// Persisted per-workspace layout selections stored in `~/.config/kylver/layouts.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceLayoutConfig {
    /// Map of 1-based workspace ID (`>= 1`) to layout plugin ID (e.g. `1 => "kylver.scroll"`).
    pub workspaces: BTreeMap<u32, String>,
}

impl WorkspaceLayoutConfig {
    /// Resolves the canonical user config path (`$XDG_CONFIG_HOME/kylver/layouts.toml` or
    /// `~/.config/kylver/layouts.toml`).
    #[must_use]
    pub fn default_path() -> Option<PathBuf> {
        default_layouts_config_path()
    }

    /// Parses [`WorkspaceLayoutConfig`] from a TOML string and normalizes entries.
    ///
    /// Workspace keys that are not positive 1-based integers (`>= 1`) and blank layout IDs are
    /// dropped cleanly.
    ///
    /// # Errors
    /// Returns [`LuauError::LayoutConfigParse`] if the TOML syntax or field types are invalid.
    pub fn from_toml_str(raw: &str) -> Result<Self, LuauError> {
        let parsed: RawWorkspaceLayoutsFile =
            toml::from_str(raw).map_err(|source| LuauError::LayoutConfigParse {
                path: PathBuf::from("<inline>"),
                source,
            })?;
        Ok(Self::from_raw(parsed))
    }

    /// Serializes this configuration to clean, numeric-ordered TOML with a trailing newline.
    #[must_use]
    pub fn to_toml_string_pretty(&self) -> String {
        let normalized = self.clone().normalized();
        if normalized.workspaces.is_empty() {
            return String::new();
        }
        let mut out = String::from("[workspaces]\n");
        for (ws, layout_id) in &normalized.workspaces {
            let quoted = toml::Value::String(layout_id.clone()).to_string();
            out.push_str(&format!("{ws} = {quoted}\n"));
        }
        out
    }

    /// Loads `layouts.toml` from `path`, returning `Ok(Self::default())` when the file does not
    /// exist yet.
    ///
    /// # Errors
    /// Returns [`LuauError::Io`] or [`LuauError::LayoutConfigParse`] if reading or parsing an
    /// existing file fails.
    pub fn load_from_path(path: &Path) -> Result<Self, LuauError> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path).map_err(|source| LuauError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let parsed: RawWorkspaceLayoutsFile =
            toml::from_str(&raw).map_err(|source| LuauError::LayoutConfigParse {
                path: path.to_path_buf(),
                source,
            })?;
        Ok(Self::from_raw(parsed))
    }

    /// Loads `layouts.toml` from [`default_layouts_config_path`], falling back to defaults if
    /// absent or malformed.
    #[must_use]
    pub fn load_default() -> Self {
        let Some(path) = default_layouts_config_path() else {
            return Self::default();
        };
        match Self::load_from_path(&path) {
            Ok(cfg) => cfg,
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to load kylver layouts.toml; falling back to defaults"
                );
                Self::default()
            }
        }
    }

    /// Persists a normalized copy of `self` atomically to `path` via a unique sibling temporary
    /// file + `sync_all` + POSIX rename so live watchers never observe partial writes.
    ///
    /// # Errors
    /// Returns [`LuauError::Io`] if disk persistence fails.
    pub fn save_atomic(&self, path: &Path) -> Result<(), LuauError> {
        let text = self.to_toml_string_pretty();
        write_file_atomic(path, text.as_bytes())
    }

    /// Returns a normalized copy with workspace `0` and blank layout IDs removed and all layout
    /// IDs trimmed.
    #[must_use]
    pub fn normalized(self) -> Self {
        let mut cleaned = BTreeMap::new();
        for (ws, raw_id) in self.workspaces {
            let trimmed = raw_id.trim();
            if ws >= 1 && !trimmed.is_empty() {
                cleaned.insert(ws, trimmed.to_owned());
            }
        }
        Self {
            workspaces: cleaned,
        }
    }

    /// Resolves persisted layout IDs (accepting either full IDs such as `"kylver.floating"` or
    /// short slugs such as `"floating"`, case-insensitively) against `available_layouts`, dropping
    /// any unknown layout IDs cleanly.
    #[must_use]
    pub fn resolve_against(&self, available_layouts: &[String]) -> BTreeMap<u32, String> {
        let mut resolved = BTreeMap::new();
        for (&ws, raw_id) in &self.workspaces {
            if ws < 1 {
                continue;
            }
            let needle = raw_id.trim();
            if needle.is_empty() {
                continue;
            }
            if let Some(found) = available_layouts
                .iter()
                .find(|id| id.eq_ignore_ascii_case(needle))
                .or_else(|| {
                    let prefixed = format!("kylver.{needle}");
                    available_layouts
                        .iter()
                        .find(|id| id.eq_ignore_ascii_case(&prefixed))
                })
            {
                resolved.insert(ws, found.clone());
            }
        }
        resolved
    }

    /// Returns `true` when no per-workspace layout selections are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.workspaces.is_empty()
    }

    fn from_raw(raw: RawWorkspaceLayoutsFile) -> Self {
        let mut workspaces = BTreeMap::new();
        for (raw_ws, raw_id) in raw.workspaces {
            let Ok(ws) = raw_ws.trim().parse::<u32>() else {
                continue;
            };
            let id = raw_id.trim();
            if ws >= 1 && !id.is_empty() {
                workspaces.insert(ws, id.to_owned());
            }
        }
        Self { workspaces }
    }
}

/// Resolves the canonical user `layouts.toml` path (`$XDG_CONFIG_HOME/kylver/layouts.toml` or
/// `~/.config/kylver/layouts.toml`).
#[must_use]
pub fn default_layouts_config_path() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join(LAYOUTS_CONFIG_REL));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config").join(LAYOUTS_CONFIG_REL))
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), LuauError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|source| LuauError::Io {
        path: parent.to_path_buf(),
        source,
    })?;

    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("layouts.toml");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{pid}.{seq}"));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(LuauError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn workspace_layout_config_round_trips_normalizes_and_resolves() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join("layouts.toml");

        let mut cfg = WorkspaceLayoutConfig::default();
        cfg.workspaces.insert(0, "kylver.master".to_owned());
        cfg.workspaces.insert(1, "  kylver.scroll  ".to_owned());
        cfg.workspaces.insert(2, "floating".to_owned());
        cfg.workspaces.insert(10, "kylver.dwindle".to_owned());
        cfg.workspaces.insert(3, "   ".to_owned());

        cfg.save_atomic(&path).expect("save atomic");
        let raw = fs::read_to_string(&path).expect("read saved toml");
        assert!(raw.contains(
            "[workspaces]\n1 = \"kylver.scroll\"\n2 = \"floating\"\n10 = \"kylver.dwindle\"\n"
        ));

        let loaded = WorkspaceLayoutConfig::load_from_path(&path).expect("load back");
        assert_eq!(loaded.workspaces.len(), 3);
        assert_eq!(
            loaded.workspaces.get(&1).map(String::as_str),
            Some("kylver.scroll")
        );
        assert_eq!(
            loaded.workspaces.get(&2).map(String::as_str),
            Some("floating")
        );
        assert_eq!(
            loaded.workspaces.get(&10).map(String::as_str),
            Some("kylver.dwindle")
        );

        let available = vec![
            "kylver.master".to_owned(),
            "kylver.dwindle".to_owned(),
            "kylver.scroll".to_owned(),
            "kylver.floating".to_owned(),
        ];
        let mut with_unknown = loaded.clone();
        with_unknown.workspaces.insert(4, "nonexistent".to_owned());
        let resolved = with_unknown.resolve_against(&available);
        assert_eq!(resolved.get(&1).map(String::as_str), Some("kylver.scroll"));
        assert_eq!(
            resolved.get(&2).map(String::as_str),
            Some("kylver.floating")
        );
        assert_eq!(
            resolved.get(&10).map(String::as_str),
            Some("kylver.dwindle")
        );
        assert!(!resolved.contains_key(&4));
    }

    #[test]
    fn workspace_layout_config_ignores_invalid_keys_and_missing_file() {
        let tmp = TempDir::new().expect("tempdir");
        let missing = tmp.path().join("does_not_exist.toml");
        assert!(
            WorkspaceLayoutConfig::load_from_path(&missing)
                .expect("missing file defaults")
                .is_empty()
        );

        let parsed = WorkspaceLayoutConfig::from_toml_str(
            r#"
[workspaces]
0 = "kylver.master"
abc = "kylver.scroll"
2 = "kylver.floating"
3 = ""
"#,
        )
        .expect("parse tolerant");
        assert_eq!(parsed.workspaces.len(), 1);
        assert_eq!(
            parsed.workspaces.get(&2).map(String::as_str),
            Some("kylver.floating")
        );
    }
}
