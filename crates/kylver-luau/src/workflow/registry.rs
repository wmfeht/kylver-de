// SPDX-License-Identifier: MIT

//! Workflow discovery, reload precedence and action filtering.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_WORKFLOW_REVISION: AtomicU64 = AtomicU64::new(1);

fn next_workflow_revision() -> u64 {
    NEXT_WORKFLOW_REVISION.fetch_add(1, Ordering::Relaxed)
}

use kylver_core::{Action, AudioAction, BrightnessAction};
use tracing::{info, warn};

use super::{LuauWorkflowPlugin, WorkflowRegistry};
use crate::{
    keybinds::{KeybindOverrides, LockscreenKeybindPolicy},
    manifest::{PluginKind, PluginManifest},
};

impl WorkflowRegistry {
    /// Discovers and loads all workflow plugins across `roots` in lowest-to-highest precedence
    /// order (later roots override earlier roots by `manifest.id`) with default keybind settings.
    #[must_use]
    pub fn discover(roots: Vec<PathBuf>) -> Self {
        Self::discover_with_overrides(roots, KeybindOverrides::default())
    }

    /// Discovers and loads all workflow plugins across `roots`, applying declarative
    /// [`KeybindOverrides`] to `kylver.chord()` and `kylver.defaults.resize_step_px`.
    #[must_use]
    pub fn discover_with_overrides(roots: Vec<PathBuf>, overrides: KeybindOverrides) -> Self {
        Self::load(roots, None, overrides.normalized())
    }

    /// Discovers and loads all workflow plugins across `roots`, automatically loading declarative
    /// [`KeybindOverrides`] from `keybinds_path` (when provided) on initial discovery and every
    /// subsequent [`Self::rescan_and_reload`].
    #[must_use]
    pub fn discover_with_keybinds_path(
        roots: Vec<PathBuf>,
        keybinds_path: Option<PathBuf>,
    ) -> Self {
        Self::load(roots, keybinds_path, KeybindOverrides::default())
    }

    fn load(
        roots: Vec<PathBuf>,
        keybinds_path: Option<PathBuf>,
        overrides: KeybindOverrides,
    ) -> Self {
        let mut registry = Self {
            roots,
            keybinds_path,
            overrides,
            plugins: Vec::new(),
            revision: 0,
        };
        registry.rescan_and_reload();
        registry
    }

    /// Returns the standard workflow discovery roots in ascending precedence order:
    /// 1. `$XDG_DATA_DIRS` entries (reversed, e.g. `/usr/share/kylver/workflows`,
    ///    `/usr/local/share/kylver/workflows`)
    /// 2. `<exe_dir>/../share/kylver/workflows` (relocatable prefix installs)
    /// 3. `$XDG_DATA_HOME/kylver/workflows` (fallback `~/.local/share/kylver/workflows`)
    /// 4. In-repo development tree (`<exe_dir>/../../workflows`, `./workflows`)
    /// 5. `$KYLVER_WORKFLOWS_DIR` (if set and non-empty)
    /// 6. Explicit CLI/caller override (`explicit_dir`, if provided)
    /// 7. `$XDG_CONFIG_HOME/kylver/workflows` (fallback `~/.config/kylver/workflows`)
    #[must_use]
    pub fn default_roots(explicit_dir: Option<&Path>) -> Vec<PathBuf> {
        let env = kylver_tokens::XdgEnv::from_env();
        let env_dir = std::env::var_os("KYLVER_WORKFLOWS_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::default_roots_with(&env, env_dir.as_deref(), explicit_dir)
    }

    /// Deterministic helper backing [`Self::default_roots`] for isolated unit tests.
    #[must_use]
    pub fn default_roots_with(
        env: &kylver_tokens::XdgEnv,
        env_dir: Option<&Path>,
        explicit_dir: Option<&Path>,
    ) -> Vec<PathBuf> {
        kylver_tokens::kylver_layered_asset_dirs(env, "workflows", env_dir, explicit_dir, true)
    }

    /// Returns all search roots (for attaching a [`crate::PluginWatcher`]).
    #[must_use]
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Returns the loaded workflow plugin IDs.
    #[must_use]
    pub fn loaded_ids(&self) -> Vec<&str> {
        self.plugins
            .iter()
            .map(|p| p.manifest().id.as_str())
            .collect()
    }

    /// Returns `true` if at least one Luau workflow plugin is loaded.
    #[must_use]
    pub fn has_plugins(&self) -> bool {
        !self.plugins.is_empty()
    }

    /// Returns the active declarative [`KeybindOverrides`] applied when loading plugins.
    #[must_use]
    pub const fn overrides(&self) -> &KeybindOverrides {
        &self.overrides
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Replaces the active [`KeybindOverrides`] (clearing any attached `keybinds_path`) and
    /// immediately reloads all workflow plugins so new chords take effect.
    pub fn set_overrides(&mut self, overrides: KeybindOverrides) {
        self.keybinds_path = None;
        self.overrides = overrides.normalized();
        self.rescan_and_reload();
    }

    /// Rescans all search roots (and reloads `keybinds.toml` when path-backed) and reloads
    /// workflow plugins from disk.
    pub fn rescan_and_reload(&mut self) {
        self.reload_overrides();
        let discovered = discover_workflows(&self.roots);
        self.plugins.clear();
        for (id, dir) in discovered {
            match LuauWorkflowPlugin::load_dir_with_overrides(&dir, &self.overrides) {
                Ok(plugin) => {
                    info!(
                        target: super::LOG_TARGET,
                        plugin_id = %id,
                        bindings = plugin.bound_chords().len(),
                        dir = %dir.display(),
                        "loaded Luau workflow plugin"
                    );
                    self.plugins.push(plugin);
                }
                Err(err) => {
                    warn!(
                        target: super::LOG_TARGET,
                        plugin_id = %id,
                        dir = %dir.display(),
                        error = %err,
                        "failed to load Luau workflow plugin"
                    );
                }
            }
        }
        self.revision = next_workflow_revision();
    }

    fn reload_overrides(&mut self) {
        let Some(path) = self.keybinds_path.as_deref() else {
            return;
        };
        match KeybindOverrides::load_from_path(path) {
            Ok(loaded) => self.overrides = loaded,
            Err(err) => {
                warn!(
                    target: super::LOG_TARGET,
                    path = %path.display(),
                    error = %err,
                    "failed to reload keybinds.toml; keeping previous overrides"
                );
            }
        }
    }
}

fn discover_workflows(roots: &[PathBuf]) -> BTreeMap<String, PathBuf> {
    let mut discovered = BTreeMap::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(id) = workflow_id(&path) {
                discovered.insert(id, path);
            }
        }
    }
    discovered
}

fn workflow_id(path: &Path) -> Option<String> {
    if !path.is_dir() {
        return None;
    }
    let manifest_path = path.join("manifest.toml");
    if !manifest_path.is_file() {
        return None;
    }
    match PluginManifest::from_file(&manifest_path) {
        Ok(manifest) if manifest.kind == PluginKind::Workflow => Some(manifest.id),
        Ok(_) => None,
        Err(err) => {
            warn!(
                target: super::LOG_TARGET,
                path = %manifest_path.display(),
                error = %err,
                "skipping invalid workflow manifest"
            );
            None
        }
    }
}

pub(super) fn filter_actions(
    mut actions: Vec<Action>,
    policy: &LockscreenKeybindPolicy,
    locked: bool,
    is_repeat: bool,
) -> Option<Vec<Action>> {
    if locked {
        actions.retain(|action| {
            action_allowed_when_locked(action)
                && action_allowed_when_locked_with_policy(action, policy)
        });
        if actions.is_empty() {
            return None;
        }
    }
    if is_repeat {
        actions.retain(action_is_repeatable);
    }
    Some(actions)
}

/// Returns `true` when `action` belongs to the safe hardware keybind allowlist that may execute
/// while `ext-session-lock-v1` is active (subject to [`LockscreenKeybindPolicy`]).
#[must_use]
pub const fn action_allowed_when_locked(action: &Action) -> bool {
    matches!(
        action,
        Action::Audio(_) | Action::Media(_) | Action::Brightness(_)
    )
}

/// Returns `true` when `action` is permitted while the session is locked under `policy`.
#[must_use]
pub const fn action_allowed_when_locked_with_policy(
    action: &Action,
    policy: &LockscreenKeybindPolicy,
) -> bool {
    match action {
        Action::Audio(_) => policy.allow_audio_keys,
        Action::Media(_) => policy.allow_media_keys,
        Action::Brightness(_) => policy.allow_brightness_keys,
        _ => false,
    }
}

/// Returns `true` when holding a key should continuously repeat `action`.
#[must_use]
pub const fn action_is_repeatable(action: &Action) -> bool {
    matches!(
        action,
        Action::Audio(AudioAction::VolumeStep { .. })
            | Action::Brightness(BrightnessAction::Step { .. })
            | Action::ResizeFocused { .. }
            | Action::ResizeMaster { .. }
    )
}
