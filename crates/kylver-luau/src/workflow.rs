// SPDX-License-Identifier: MIT

//! Capability-gated `.luau` keybind & workflow plugin runtime.
//!
//! Workflow plugins register keybind handlers via `kylver.bind(chord, handler)` (or
//! `kylver.bind_if_unbound(chord, handler)` for fallback aliases) during `setup(kylver)`.
//! When a bound chord fires, the sandboxed handler returns declarative
//! `kylver.action.*` descriptors which are capability-checked and translated into pure
//! [`kylver_core::Action`] values for the compositor reducer.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use kylver_core::{Action, KeyChord, WindowId};
use mlua::{Function, Lua, RegistryKey, Value};
use tracing::warn;

use crate::{
    error::LuauError,
    keybinds::{KeybindOverrides, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX},
    manifest::{Capability, DefaultValue, PluginKind, PluginManifest},
    sandbox::{DEFAULT_LAYOUT_BUDGET, create_sandboxed_vm, run_with_budget},
};

mod action_parser;
mod api_bindings;
mod fallback_binds;
mod json_codec;
mod registry;

use action_parser::parse_returned_actions;
use api_bindings::{build_kylver_api, build_workflow_ctx};
use fallback_binds::fallback_keybind;
use registry::filter_actions;
pub use registry::{
    action_allowed_when_locked, action_allowed_when_locked_with_policy, action_is_repeatable,
};

const LOG_TARGET: &str = module_path!();

/// Default bundled keybinds workflow plugin ID.
pub const DEFAULT_KEYBINDS_WORKFLOW_ID: &str = "kylver.keybinds";

/// Read-only compositor state snapshot passed to Luau keybind callbacks.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowContext {
    /// Configured terminal command (e.g. `"foot"`).
    pub terminal: String,
    /// Currently focused window ID, if any.
    pub focused_id: Option<WindowId>,
    /// Total number of managed windows.
    pub window_count: usize,
    /// Current master column split ratio.
    pub master_ratio: f32,
    /// Whether the currently focused window is floating.
    pub focused_floating: bool,
    /// Active workspace's layout plugin ID (e.g. `"kylver.master"`, `"kylver.scroll"`).
    pub active_layout: String,
    /// Whether the global `Mod+O` horizontal window overview is currently active.
    pub overview_active: bool,
}

/// A loaded, sandboxed `.luau` keybind/workflow plugin.
pub struct LuauWorkflowPlugin {
    manifest: PluginManifest,
    effective_defaults: BTreeMap<String, DefaultValue>,
    plugin_dir: PathBuf,
    lua: Lua,
    budget: Duration,
    bindings: BTreeMap<KeyChord, RegistryKey>,
}

impl LuauWorkflowPlugin {
    /// Loads and initializes a workflow plugin from a directory containing `manifest.toml` and
    /// its entry `.luau` script using default keybind settings (no `keybinds.toml` overrides).
    ///
    /// # Errors
    /// Returns [`LuauError`] on manifest, compilation, sandbox, or `setup(kylver)` errors.
    pub fn load_dir(plugin_dir: &Path) -> Result<Self, LuauError> {
        Self::load_dir_with_budget_and_overrides(
            plugin_dir,
            DEFAULT_LAYOUT_BUDGET,
            &KeybindOverrides::default(),
        )
    }

    /// Loads and initializes a workflow plugin applying declarative [`KeybindOverrides`] (exposed
    /// via `kylver.chord(action_id, default_chord)` and `kylver.defaults.resize_step_px`).
    ///
    /// # Errors
    /// Returns [`LuauError`] on manifest, compilation, sandbox, or `setup(kylver)` errors.
    pub fn load_dir_with_overrides(
        plugin_dir: &Path,
        overrides: &KeybindOverrides,
    ) -> Result<Self, LuauError> {
        Self::load_dir_with_budget_and_overrides(plugin_dir, DEFAULT_LAYOUT_BUDGET, overrides)
    }

    /// Loads a workflow plugin with a custom per-invocation execution budget.
    ///
    /// # Errors
    /// Returns [`LuauError`] on manifest, compilation, sandbox, or `setup(kylver)` errors.
    pub fn load_dir_with_budget(plugin_dir: &Path, budget: Duration) -> Result<Self, LuauError> {
        Self::load_dir_with_budget_and_overrides(plugin_dir, budget, &KeybindOverrides::default())
    }

    /// Loads a workflow plugin with a custom per-invocation execution budget and declarative
    /// [`KeybindOverrides`].
    ///
    /// # Errors
    /// Returns [`LuauError`] on manifest, compilation, sandbox, or `setup(kylver)` errors.
    pub fn load_dir_with_budget_and_overrides(
        plugin_dir: &Path,
        budget: Duration,
        overrides: &KeybindOverrides,
    ) -> Result<Self, LuauError> {
        let manifest_path = plugin_dir.join("manifest.toml");
        let manifest = PluginManifest::from_file(&manifest_path)?;
        if manifest.kind != PluginKind::Workflow {
            return Err(LuauError::InvalidManifest {
                id: manifest.id,
                message: format!("expected kind = \"workflow\", got {:?}", manifest.kind),
            });
        }

        let entry_path = manifest.entry_path(plugin_dir);
        let source = std::fs::read_to_string(&entry_path).map_err(|source| LuauError::Io {
            path: entry_path.clone(),
            source,
        })?;

        let effective_defaults = merge_workflow_defaults(&manifest.defaults, overrides);
        let lua = create_sandboxed_vm(&manifest.id)?;
        let pending_bindings: Arc<Mutex<BTreeMap<KeyChord, RegistryKey>>> =
            Arc::new(Mutex::new(BTreeMap::new()));

        let api = build_kylver_api(
            &lua,
            &effective_defaults,
            overrides,
            Arc::clone(&pending_bindings),
        )
        .map_err(|source| LuauError::Runtime {
            plugin_id: manifest.id.clone(),
            source,
        })?;

        run_with_budget(&lua, &manifest.id, budget, || {
            let chunk_name = format!("@{}/{}", manifest.id, manifest.entry);
            let value: Value = lua.load(&source).set_name(&chunk_name).eval()?;
            let Value::Table(module) = value else {
                return Err(mlua::Error::RuntimeError(format!(
                    "workflow plugin must return a module table, got {}",
                    value.type_name()
                )));
            };
            let setup: Function = module.get("setup")?;
            setup.call::<()>(api)?;
            Ok(())
        })?;

        let bindings = pending_bindings
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();

        Ok(Self {
            manifest,
            effective_defaults,
            plugin_dir: plugin_dir.to_path_buf(),
            lua,
            budget,
            bindings,
        })
    }

    /// Returns the plugin's parsed manifest.
    #[must_use]
    pub const fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    /// Returns the directory this plugin was loaded from.
    #[must_use]
    pub fn plugin_dir(&self) -> &Path {
        &self.plugin_dir
    }

    /// Returns all key chords registered by this plugin.
    #[must_use]
    pub fn bound_chords(&self) -> Vec<&KeyChord> {
        self.bindings.keys().collect()
    }

    /// Invokes the handler registered for `chord`, if any, enforcing declared capabilities on
    /// every returned [`Action`].
    ///
    /// Returns `Ok(None)` when `chord` is unbound or the handler returns `nil` (indicating the
    /// key should pass through to clients), and `Ok(Some(actions))` when the handler returns an
    /// action table or list (including `{}` to explicitly intercept with no actions).
    ///
    /// # Errors
    /// Returns [`LuauError::CapabilityDenied`], [`LuauError::BudgetExceeded`],
    /// [`LuauError::InvalidOutput`], or [`LuauError::Runtime`] if the callback fails or violates
    /// capability/contract rules.
    pub fn trigger(
        &self,
        chord: &KeyChord,
        ctx: &WorkflowContext,
    ) -> Result<Option<Vec<Action>>, LuauError> {
        let Some(reg_key) = self.bindings.get(chord) else {
            return Ok(None);
        };

        let Some(raw_actions) = run_with_budget(&self.lua, &self.manifest.id, self.budget, || {
            let handler: Function = self.lua.registry_value(reg_key)?;
            let lua_ctx = build_workflow_ctx(&self.lua, ctx, &self.effective_defaults)?;
            let ret: Value = handler.call(lua_ctx)?;
            parse_returned_actions(&self.manifest.id, ret)
        })?
        else {
            return Ok(None);
        };

        let mut validated = Vec::with_capacity(raw_actions.len());
        for action in raw_actions {
            let required = required_capability(&action);
            if !self.manifest.has_capability(required) {
                return Err(LuauError::CapabilityDenied {
                    plugin_id: self.manifest.id.clone(),
                    capability: required.as_str(),
                });
            }
            validated.push(action);
        }

        Ok(Some(validated))
    }
}

/// Discovers, loads, and dispatches capability-gated `.luau` workflow/keybind plugins with
/// immutable-defaults + user-override precedence and safe built-in fallback bindings.
pub struct WorkflowRegistry {
    roots: Vec<PathBuf>,
    keybinds_path: Option<PathBuf>,
    overrides: KeybindOverrides,
    plugins: Vec<LuauWorkflowPlugin>,
}

impl WorkflowRegistry {
    /// Resolves `chord` against loaded workflow plugins (or built-in fallback keybinds when no
    /// workflow plugins are loaded). Returns `Some(actions)` when the key was handled and should
    /// be intercepted rather than forwarded to Wayland clients.
    #[must_use]
    pub fn dispatch_key(&self, chord: &KeyChord, ctx: &WorkflowContext) -> Option<Vec<Action>> {
        if self.plugins.is_empty() {
            return fallback_keybind(chord, ctx);
        }

        // Check in reverse order so later-loaded / custom plugins can shadow default bindings.
        for plugin in self.plugins.iter().rev() {
            match plugin.trigger(chord, ctx) {
                Ok(Some(actions)) => return Some(actions),
                Ok(None) => {}
                Err(err) => {
                    warn!(
                        plugin_id = %plugin.manifest().id,
                        ?chord,
                        error = %err,
                        "Luau workflow keybind handler failed"
                    );
                    return Some(Vec::new());
                }
            }
        }
        None
    }

    /// Resolves `chord` against loaded workflow plugins (or built-in fallback keybinds when no
    /// workflow plugins are loaded), enforcing lock-screen allowlist filtering and key-repeat
    /// policy.
    ///
    /// - When `locked` is `true`, only hardware actions permitted by
    ///   [`action_allowed_when_locked`] and [`Self::overrides`]'s `lockscreen` policy survive; if
    ///   no allowlisted actions remain, returns `None` so non-allowlisted chords are strictly
    ///   suppressed while the session is locked.
    /// - When `is_repeat` is `true`, non-repeatable actions (mute toggles, media transport,
    ///   session lock, modals, spawns, etc.) are filtered out while continuous step actions
    ///   (volume/brightness steps and window resizes) continue repeating.
    #[must_use]
    pub fn dispatch_key_with_policy(
        &self,
        chord: &KeyChord,
        ctx: &WorkflowContext,
        locked: bool,
        is_repeat: bool,
    ) -> Option<Vec<Action>> {
        let actions = self.dispatch_key(chord, ctx)?;
        filter_actions(actions, &self.overrides.lockscreen, locked, is_repeat)
    }
}

fn required_capability(action: &Action) -> Capability {
    match action {
        Action::ResizeFocused { .. } | Action::ResizeMaster { .. } => Capability::WindowResize,
        Action::Spawn { .. } | Action::OpenSettings { .. } => Capability::ProcessSpawn,
        Action::Quit | Action::LockSession | Action::OpenPowerMenu => Capability::SessionControl,
        Action::Audio(_)
        | Action::Media(_)
        | Action::Brightness(_)
        | Action::ToggleFocusedOutputHdr => Capability::HardwareControl,
        Action::OpenShellModal { .. }
        | Action::ToggleBar
        | Action::Notifications(_)
        | Action::ToggleHdrPopover => Capability::ShellControl,
        _ => Capability::WindowManage,
    }
}

fn merge_workflow_defaults(
    manifest_defaults: &BTreeMap<String, DefaultValue>,
    overrides: &KeybindOverrides,
) -> BTreeMap<String, DefaultValue> {
    let mut merged = manifest_defaults.clone();
    if let Some(step) = overrides.resize_step_px {
        let clamped = step.clamp(MIN_RESIZE_STEP_PX, MAX_RESIZE_STEP_PX);
        merged.insert(
            "resize_step_px".to_owned(),
            DefaultValue::Int(i64::from(clamped)),
        );
    }
    merged
}

#[cfg(test)]
mod tests;
