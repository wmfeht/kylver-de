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
    keybinds::{
        KeybindCategory, KeybindOverrides, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX,
        builtin_keybind_by_id, format_key_chord,
    },
    manifest::{Capability, DefaultValue, PluginKind, PluginManifest},
    sandbox::{DEFAULT_LAYOUT_BUDGET, create_sandboxed_vm, run_with_budget},
};

mod action_parser;
mod api_bindings;
mod fallback_binds;
mod json_codec;
mod registry;

use action_parser::parse_returned_actions;
use api_bindings::{BindingMeta, PendingBinding, build_kylver_api, build_workflow_ctx};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveKeybind {
    pub id: String,
    pub chord: String,
    pub default_chord: String,
    pub label: String,
    pub description: String,
    pub category: String,
    pub overridden: bool,
    pub layout: Option<String>,
}

/// A loaded, sandboxed `.luau` keybind/workflow plugin.
pub struct LuauWorkflowPlugin {
    manifest: PluginManifest,
    effective_defaults: BTreeMap<String, DefaultValue>,
    plugin_dir: PathBuf,
    lua: Lua,
    budget: Duration,
    bindings: BTreeMap<KeyChord, RegistryKey>,
    binding_meta: BTreeMap<KeyChord, BindingMeta>,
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
        let pending_bindings: Arc<Mutex<BTreeMap<KeyChord, PendingBinding>>> =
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

        let raw_bindings = pending_bindings
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default();
        let mut bindings = BTreeMap::new();
        let mut binding_meta = BTreeMap::new();
        for (chord, entry) in raw_bindings {
            bindings.insert(chord.clone(), entry.key);
            binding_meta.insert(chord, entry.meta);
        }

        Ok(Self {
            manifest,
            effective_defaults,
            plugin_dir: plugin_dir.to_path_buf(),
            lua,
            budget,
            bindings,
            binding_meta,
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

    fn binding_entries(&self) -> impl Iterator<Item = (&KeyChord, &BindingMeta)> {
        self.binding_meta.iter()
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
    revision: u64,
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

    /// Returns all unique key chords bound by loaded workflow plugins, ordered from highest to
    /// lowest dispatch precedence.
    #[must_use]
    pub fn bound_chords(&self) -> Vec<KeyChord> {
        let mut seen = std::collections::BTreeSet::new();
        let mut chords = Vec::new();
        for plugin in self.plugins.iter().rev() {
            for chord in plugin.bound_chords() {
                if seen.insert(chord.clone()) {
                    chords.push(chord.clone());
                }
            }
        }
        chords
    }

    #[must_use]
    pub fn active_bindings(&self, active_layout: &str) -> Vec<ActiveKeybind> {
        let mut resolved: BTreeMap<KeyChord, ActiveKeybind> = BTreeMap::new();
        for plugin in &self.plugins {
            let plugin_id = plugin.manifest().id.as_str();
            for (chord, meta) in plugin.binding_entries() {
                if let Some(layout) = meta.layout.as_deref()
                    && layout != active_layout
                {
                    continue;
                }
                let entry = resolve_active_keybind(plugin_id, chord, meta);
                resolved.insert(chord.clone(), entry);
            }
        }
        let mut out: Vec<ActiveKeybind> = resolved.into_values().collect();
        out.sort_by(|a, b| {
            category_sort_rank(&a.category)
                .cmp(&category_sort_rank(&b.category))
                .then_with(|| a.category.cmp(&b.category))
                .then_with(|| a.id.cmp(&b.id))
                .then_with(|| a.chord.cmp(&b.chord))
        });
        out
    }
}

fn category_sort_rank(category: &str) -> usize {
    KeybindCategory::ALL
        .iter()
        .position(|c| c.label() == category)
        .unwrap_or_else(|| if category == "Custom Workflows" { 5 } else { 6 })
}

fn resolve_active_keybind(plugin_id: &str, chord: &KeyChord, meta: &BindingMeta) -> ActiveKeybind {
    let formatted_chord = format_key_chord(chord);
    let builtin = meta.id.as_deref().and_then(builtin_keybind_by_id);
    let id = meta.id.clone().unwrap_or_default();
    let default_chord = builtin.map_or_else(
        || formatted_chord.clone(),
        |spec| spec.default_chord.to_owned(),
    );
    let overridden = meta.overridden.unwrap_or_else(|| {
        builtin.is_some_and(|spec| KeyChord::parse(spec.default_chord).ok().as_ref() != Some(chord))
    });
    let label = meta
        .label
        .clone()
        .or_else(|| builtin.map(|spec| spec.label.to_owned()))
        .unwrap_or_else(|| format!("Custom binding ({plugin_id})"));
    let description = meta
        .description
        .clone()
        .or_else(|| builtin.map(|spec| spec.description.to_owned()))
        .unwrap_or_default();
    let category = meta
        .category
        .clone()
        .or_else(|| builtin.map(|spec| spec.category.label().to_owned()))
        .unwrap_or_else(|| "Custom Workflows".to_owned());
    let layout = meta.layout.clone();
    ActiveKeybind {
        id,
        chord: formatted_chord,
        default_chord,
        label,
        description,
        category,
        overridden,
        layout,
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
