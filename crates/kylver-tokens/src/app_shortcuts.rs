// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{error::TokenError, input::atomic_write_string, paths::XdgEnv};

pub const APP_SHORTCUTS_FILENAME: &str = "app-shortcuts.toml";

const fn default_true() -> bool {
    true
}

#[must_use]
pub fn user_app_shortcuts_path_with_env(env: &XdgEnv) -> Option<PathBuf> {
    env.kylver_config_dir()
        .map(|dir| dir.join(APP_SHORTCUTS_FILENAME))
}

#[must_use]
pub fn user_app_shortcuts_path() -> Option<PathBuf> {
    user_app_shortcuts_path_with_env(&XdgEnv::from_env())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAppShortcut {
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub trigger: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl SavedAppShortcut {
    #[must_use]
    pub fn effective_trigger(&self) -> &str {
        if self.enabled {
            self.trigger.trim()
        } else {
            ""
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppShortcutsEntry {
    #[serde(default)]
    pub shortcuts: BTreeMap<String, SavedAppShortcut>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppShortcutsConfig {
    #[serde(default)]
    pub apps: BTreeMap<String, AppShortcutsEntry>,
}

impl AppShortcutsConfig {
    pub fn load_from_path(path: &Path) -> Result<Self, TokenError> {
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(TokenError::Io {
                    path: path.display().to_string(),
                    message: err.to_string(),
                });
            }
        };
        toml::from_str(&raw)
            .map_err(|err| TokenError::InvalidToml(format!("{}: {err}", path.display())))
    }

    pub fn load_default() -> Result<Self, TokenError> {
        let Some(path) = user_app_shortcuts_path() else {
            return Ok(Self::default());
        };
        Self::load_from_path(&path)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), TokenError> {
        let serialized =
            toml::to_string_pretty(self).map_err(|err| TokenError::InvalidToml(err.to_string()))?;
        atomic_write_string(path, &serialized)
    }

    pub fn save_default(&self) -> Result<(), TokenError> {
        let Some(path) = user_app_shortcuts_path() else {
            return Err(TokenError::Io {
                path: APP_SHORTCUTS_FILENAME.to_owned(),
                message: "cannot resolve XDG_CONFIG_HOME or HOME".to_owned(),
            });
        };
        self.save_to_path(&path)
    }

    #[must_use]
    pub fn get(&self, app_id: &str, shortcut_id: &str) -> Option<&SavedAppShortcut> {
        self.apps.get(app_id)?.shortcuts.get(shortcut_id)
    }

    #[must_use]
    pub fn app_shortcuts(&self, app_id: &str) -> Option<&BTreeMap<String, SavedAppShortcut>> {
        self.apps.get(app_id).map(|entry| &entry.shortcuts)
    }

    #[must_use]
    pub fn has_all_shortcut_ids(&self, app_id: &str, ids: &[&str]) -> bool {
        let Some(entry) = self.apps.get(app_id) else {
            return ids.is_empty();
        };
        ids.iter().all(|id| entry.shortcuts.contains_key(*id))
    }

    pub fn upsert_shortcut(
        &mut self,
        app_id: &str,
        shortcut_id: &str,
        description: String,
        trigger: String,
        enabled: bool,
    ) {
        self.apps
            .entry(app_id.to_owned())
            .or_default()
            .shortcuts
            .insert(
                shortcut_id.to_owned(),
                SavedAppShortcut {
                    description,
                    trigger,
                    enabled,
                },
            );
    }

    pub fn set_enabled(&mut self, app_id: &str, shortcut_id: &str, enabled: bool) -> bool {
        let Some(shortcut) = self
            .apps
            .get_mut(app_id)
            .and_then(|entry| entry.shortcuts.get_mut(shortcut_id))
        else {
            return false;
        };
        shortcut.enabled = enabled;
        true
    }

    pub fn rebind(&mut self, app_id: &str, shortcut_id: &str, trigger: String) -> bool {
        let Some(shortcut) = self
            .apps
            .get_mut(app_id)
            .and_then(|entry| entry.shortcuts.get_mut(shortcut_id))
        else {
            return false;
        };
        shortcut.trigger = trigger;
        true
    }

    pub fn remove_shortcut(&mut self, app_id: &str, shortcut_id: &str) -> bool {
        let Some(entry) = self.apps.get_mut(app_id) else {
            return false;
        };
        let removed = entry.shortcuts.remove(shortcut_id).is_some();
        if entry.shortcuts.is_empty() {
            self.apps.remove(app_id);
        }
        removed
    }

    pub fn remove_app(&mut self, app_id: &str) -> bool {
        self.apps.remove(app_id).is_some()
    }

    #[must_use]
    pub fn find_trigger_conflict(
        &self,
        app_id: &str,
        shortcut_id: &str,
        trigger: &str,
    ) -> Option<(String, String)> {
        let needle = trigger.trim();
        if needle.is_empty() {
            return None;
        }
        for (other_app, entry) in &self.apps {
            for (other_id, shortcut) in &entry.shortcuts {
                if !shortcut.enabled {
                    continue;
                }
                if other_app == app_id && other_id == shortcut_id {
                    continue;
                }
                let candidate = shortcut.trigger.trim();
                if !candidate.is_empty() && candidate.eq_ignore_ascii_case(needle) {
                    return Some((other_app.clone(), other_id.clone()));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn round_trips_app_shortcuts_toml_atomically() {
        let tmp = TempDir::new().expect("tempdir");
        let path = tmp.path().join(APP_SHORTCUTS_FILENAME);

        let missing = AppShortcutsConfig::load_from_path(&path).expect("missing returns default");
        assert!(missing.apps.is_empty());

        let mut cfg = AppShortcutsConfig::default();
        cfg.upsert_shortcut(
            "com.discordapp.Discord",
            "push-to-talk",
            "Push to Talk".to_owned(),
            "BTN_SIDE".to_owned(),
            true,
        );
        cfg.upsert_shortcut(
            "com.obsproject.Studio",
            "record",
            "Toggle Recording".to_owned(),
            "CTRL+ALT+r".to_owned(),
            false,
        );
        cfg.save_to_path(&path).expect("save");

        let loaded = AppShortcutsConfig::load_from_path(&path).expect("load");
        assert_eq!(loaded, cfg);
        assert!(loaded.has_all_shortcut_ids("com.discordapp.Discord", &["push-to-talk"]));
        assert!(
            !loaded.has_all_shortcut_ids("com.discordapp.Discord", &["push-to-talk", "overlay"])
        );
        assert_eq!(
            loaded
                .get("com.obsproject.Studio", "record")
                .map(SavedAppShortcut::effective_trigger),
            Some("")
        );
    }

    #[test]
    fn mutates_and_detects_trigger_conflicts() {
        let mut cfg = AppShortcutsConfig::default();
        cfg.upsert_shortcut(
            "app.a",
            "ptt",
            "PTT".to_owned(),
            "CTRL+ALT+m".to_owned(),
            true,
        );
        cfg.upsert_shortcut(
            "app.b",
            "mute",
            "Mute".to_owned(),
            "CTRL+ALT+k".to_owned(),
            true,
        );

        assert_eq!(
            cfg.find_trigger_conflict("app.b", "mute", "ctrl+alt+m"),
            Some(("app.a".to_owned(), "ptt".to_owned()))
        );
        assert_eq!(
            cfg.find_trigger_conflict("app.a", "ptt", "CTRL+ALT+m"),
            None
        );

        assert!(cfg.set_enabled("app.a", "ptt", false));
        assert_eq!(
            cfg.find_trigger_conflict("app.b", "mute", "CTRL+ALT+m"),
            None
        );
        assert!(cfg.rebind("app.b", "mute", "BTN_EXTRA".to_owned()));
        assert_eq!(
            cfg.get("app.b", "mute").map(|s| s.trigger.as_str()),
            Some("BTN_EXTRA")
        );
        assert!(cfg.remove_shortcut("app.a", "ptt"));
        assert!(!cfg.apps.contains_key("app.a"));
    }

    #[test]
    fn resolves_xdg_path_for_app_shortcuts() {
        let env = XdgEnv {
            xdg_config_home: Some(PathBuf::from("/tmp/kylver-cfg")),
            ..XdgEnv::default()
        };
        assert_eq!(
            user_app_shortcuts_path_with_env(&env),
            Some(PathBuf::from("/tmp/kylver-cfg/kylver/app-shortcuts.toml"))
        );
    }
}
