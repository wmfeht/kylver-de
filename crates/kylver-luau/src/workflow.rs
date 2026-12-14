//! Capability-gated `.luau` keybind & workflow plugin runtime.
//!
//! Workflow plugins register keybind handlers via `kylver.bind(chord, handler)` (or
//! `kylver.bind_if_unbound(chord, handler)` for fallback aliases) during `setup(kylver)`.
//! When a bound chord fires, the sandboxed handler returns declarative
//! `kylver.action.*` descriptors which are capability-checked and translated into pure
//! [`kylver_core::Action`] values for the compositor reducer.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use kylver_core::{
    Action, AudioAction, BrightnessAction, BrightnessTarget, Direction, KeyChord, LayoutValue,
    MediaAction, NotificationAction, WindowId,
};
use mlua::{Function, Lua, RegistryKey, Table, Value};
use tracing::{info, warn};

use crate::{
    error::LuauError,
    keybinds::{KeybindOverrides, LockscreenKeybindPolicy, MAX_RESIZE_STEP_PX, MIN_RESIZE_STEP_PX},
    layout::lua_to_layout_value,
    manifest::{Capability, DefaultValue, PluginKind, PluginManifest},
    sandbox::{DEFAULT_LAYOUT_BUDGET, create_sandboxed_vm, run_with_budget},
};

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
        let mut registry = Self {
            roots,
            keybinds_path: None,
            overrides: overrides.normalized(),
            plugins: Vec::new(),
        };
        registry.rescan_and_reload();
        registry
    }

    /// Discovers and loads all workflow plugins across `roots`, automatically loading declarative
    /// [`KeybindOverrides`] from `keybinds_path` (when provided) on initial discovery and every
    /// subsequent [`Self::rescan_and_reload`].
    #[must_use]
    pub fn discover_with_keybinds_path(
        roots: Vec<PathBuf>,
        keybinds_path: Option<PathBuf>,
    ) -> Self {
        let mut registry = Self {
            roots,
            keybinds_path,
            overrides: KeybindOverrides::default(),
            plugins: Vec::new(),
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
        if let Some(path) = self.keybinds_path.as_deref() {
            match KeybindOverrides::load_from_path(path) {
                Ok(loaded) => self.overrides = loaded,
                Err(err) => {
                    warn!(
                        path = %path.display(),
                        error = %err,
                        "failed to reload keybinds.toml; keeping previous overrides"
                    );
                }
            }
        }

        let mut discovered: BTreeMap<String, PathBuf> = BTreeMap::new();
        for root in &self.roots {
            let Ok(entries) = std::fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let manifest_path = path.join("manifest.toml");
                if !manifest_path.is_file() {
                    continue;
                }
                match PluginManifest::from_file(&manifest_path) {
                    Ok(manifest) if manifest.kind == PluginKind::Workflow => {
                        discovered.insert(manifest.id, path);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        warn!(
                            path = %manifest_path.display(),
                            error = %err,
                            "skipping invalid workflow manifest"
                        );
                    }
                }
            }
        }

        self.plugins.clear();
        for (id, dir) in discovered {
            match LuauWorkflowPlugin::load_dir_with_overrides(&dir, &self.overrides) {
                Ok(plugin) => {
                    info!(
                        plugin_id = %id,
                        bindings = plugin.bound_chords().len(),
                        dir = %dir.display(),
                        "loaded Luau workflow plugin"
                    );
                    self.plugins.push(plugin);
                }
                Err(err) => {
                    warn!(
                        plugin_id = %id,
                        dir = %dir.display(),
                        error = %err,
                        "failed to load Luau workflow plugin"
                    );
                }
            }
        }
    }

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
        let mut actions = self.dispatch_key(chord, ctx)?;
        if locked {
            actions.retain(|action| {
                action_allowed_when_locked(action)
                    && action_allowed_when_locked_with_policy(action, &self.overrides.lockscreen)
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

fn fallback_keybind(chord: &KeyChord, ctx: &WorkflowContext) -> Option<Vec<Action>> {
    if !chord.modifiers.mod_key && !chord.modifiers.ctrl && !chord.modifiers.shift {
        match chord.key.as_str() {
            "print" => {
                return Some(vec![Action::OpenCaptureOverlay {
                    mode: Some("screenshot".to_owned()),
                }]);
            }
            "xf86screensaver" => return Some(vec![Action::LockSession]),
            "xf86audioraisevolume" => {
                return Some(vec![Action::Audio(AudioAction::VolumeStep {
                    delta_pct: 5,
                })]);
            }
            "xf86audiolowervolume" => {
                return Some(vec![Action::Audio(AudioAction::VolumeStep {
                    delta_pct: -5,
                })]);
            }
            "xf86audiomute" => return Some(vec![Action::Audio(AudioAction::ToggleMute)]),
            "xf86audiomicmute" => return Some(vec![Action::Audio(AudioAction::ToggleMicMute)]),
            "xf86audioplay" => return Some(vec![Action::Media(MediaAction::PlayPause)]),
            "xf86audiopause" => return Some(vec![Action::Media(MediaAction::Pause)]),
            "xf86audionext" => return Some(vec![Action::Media(MediaAction::Next)]),
            "xf86audioprev" => return Some(vec![Action::Media(MediaAction::Previous)]),
            "xf86audiostop" => return Some(vec![Action::Media(MediaAction::Stop)]),
            "xf86monbrightnessup" => {
                return Some(vec![Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Display,
                    delta_pct: 5,
                })]);
            }
            "xf86monbrightnessdown" => {
                return Some(vec![Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Display,
                    delta_pct: -5,
                })]);
            }
            "xf86kbdbrightnessup" => {
                return Some(vec![Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Keyboard,
                    delta_pct: 5,
                })]);
            }
            "xf86kbdbrightnessdown" => {
                return Some(vec![Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Keyboard,
                    delta_pct: -5,
                })]);
            }
            _ => {}
        }
    }
    if !chord.modifiers.mod_key || chord.modifiers.ctrl {
        return None;
    }
    match (chord.modifiers.shift, chord.key.as_str()) {
        (true, "s") => Some(vec![Action::OpenCaptureOverlay {
            mode: Some("screenshot".to_owned()),
        }]),
        (true, "r") => Some(vec![Action::ToggleScreenRecording]),
        (false, "w") => Some(vec![Action::CloseFocused]),
        (false, "return") => Some(vec![Action::Spawn {
            program: ctx.terminal.clone(),
            args: Vec::new(),
        }]),
        (false, "left") | (true, "h") => Some(vec![Action::ResizeFocused { dx: -64.0, dy: 0.0 }]),
        (false, "right") | (true, "l") => Some(vec![Action::ResizeFocused { dx: 64.0, dy: 0.0 }]),
        (false, "up") | (true, "k") => Some(vec![Action::ResizeFocused { dx: 0.0, dy: -64.0 }]),
        (false, "down") | (true, "j") => Some(vec![Action::ResizeFocused { dx: 0.0, dy: 64.0 }]),
        (false, "tab") => Some(vec![Action::FocusNext]),
        (true, "tab") => Some(vec![Action::FocusPrev]),
        (false, "f") => Some(vec![Action::ToggleFocusedFloating]),
        (true, "return") => Some(vec![Action::SwapMaster]),
        (false, "1") => Some(vec![Action::SwitchWorkspace(1)]),
        (false, "2") => Some(vec![Action::SwitchWorkspace(2)]),
        (false, "3") => Some(vec![Action::SwitchWorkspace(3)]),
        (false, "4") => Some(vec![Action::SwitchWorkspace(4)]),
        (false, "5") => Some(vec![Action::SwitchWorkspace(5)]),
        (false, "6") => Some(vec![Action::SwitchWorkspace(6)]),
        (false, "7") => Some(vec![Action::SwitchWorkspace(7)]),
        (false, "8") => Some(vec![Action::SwitchWorkspace(8)]),
        (false, "9") => Some(vec![Action::SwitchWorkspace(9)]),
        (false, "0") => Some(vec![Action::SwitchWorkspace(10)]),
        (true, "1") => Some(vec![Action::MoveFocusedToWorkspace(1)]),
        (true, "2") => Some(vec![Action::MoveFocusedToWorkspace(2)]),
        (true, "3") => Some(vec![Action::MoveFocusedToWorkspace(3)]),
        (true, "4") => Some(vec![Action::MoveFocusedToWorkspace(4)]),
        (true, "5") => Some(vec![Action::MoveFocusedToWorkspace(5)]),
        (true, "6") => Some(vec![Action::MoveFocusedToWorkspace(6)]),
        (true, "7") => Some(vec![Action::MoveFocusedToWorkspace(7)]),
        (true, "8") => Some(vec![Action::MoveFocusedToWorkspace(8)]),
        (true, "9") => Some(vec![Action::MoveFocusedToWorkspace(9)]),
        (true, "0") => Some(vec![Action::MoveFocusedToWorkspace(10)]),
        (false, "space") => Some(vec![Action::ToggleLauncher]),
        (false, "comma") => Some(vec![Action::OpenSettings { page: None }]),
        (false, "o") => Some(vec![Action::ToggleOverview]),
        (false, "s") => Some(vec![Action::StashFocused]),
        (false, "escape") => Some(vec![Action::LockSession]),
        (true, "e") => Some(vec![Action::Quit]),
        _ => None,
    }
}

fn required_capability(action: &Action) -> Capability {
    match action {
        Action::ResizeFocused { .. } | Action::ResizeMaster { .. } => Capability::WindowResize,
        Action::Spawn { .. } | Action::OpenSettings { .. } => Capability::ProcessSpawn,
        Action::Quit | Action::LockSession | Action::OpenPowerMenu => Capability::SessionControl,
        Action::Audio(_) | Action::Media(_) | Action::Brightness(_) => Capability::HardwareControl,
        Action::OpenShellModal { .. } | Action::ToggleBar | Action::Notifications(_) => {
            Capability::ShellControl
        }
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

fn build_kylver_api(
    lua: &Lua,
    defaults: &BTreeMap<String, DefaultValue>,
    overrides: &KeybindOverrides,
    pending_bindings: Arc<Mutex<BTreeMap<KeyChord, RegistryKey>>>,
) -> mlua::Result<Table> {
    let api = lua.create_table()?;

    // `kylver.chord(action_id, default_chord) -> string`
    let chord_overrides = overrides.clone();
    let chord_fn =
        lua.create_function(move |_, (action_id, default_chord): (String, String)| {
            let trimmed_id = action_id.trim();
            if let Some(raw_override) = chord_overrides.bindings.get(trimmed_id) {
                let candidate = raw_override.trim();
                if !candidate.is_empty() {
                    if KeyChord::parse(candidate).is_ok() {
                        return Ok(candidate.to_owned());
                    }
                    warn!(
                        action_id = trimmed_id,
                        override_chord = candidate,
                        fallback = %default_chord,
                        "ignoring invalid keybind override chord; falling back to default"
                    );
                }
            }
            Ok(default_chord)
        })?;
    api.set("chord", chord_fn)?;

    // `kylver.bind(chord_str, callback)`
    let bind_pending = Arc::clone(&pending_bindings);
    let bind_fn = lua.create_function(move |lua_ctx, (spec, handler): (String, Function)| {
        let chord = KeyChord::parse(&spec).map_err(mlua::Error::RuntimeError)?;
        let key = lua_ctx.create_registry_value(handler)?;
        let unused_key = match bind_pending.lock() {
            Ok(mut guard) => guard.insert(chord, key),
            Err(_) => Some(key),
        };
        if let Some(old_key) = unused_key {
            let _ = lua_ctx.remove_registry_value(old_key);
        }
        Ok(())
    })?;
    api.set("bind", bind_fn)?;

    // `kylver.bind_if_unbound(chord_str, callback)` binds fallback/alias chords only when no
    // earlier binding has already claimed the normalized chord.
    let bind_if_unbound_fn =
        lua.create_function(move |lua_ctx, (spec, handler): (String, Function)| {
            let chord = KeyChord::parse(&spec).map_err(mlua::Error::RuntimeError)?;
            let skip = match pending_bindings.lock() {
                Ok(guard) => guard.contains_key(&chord),
                Err(_) => true,
            };
            if skip {
                return Ok(());
            }
            let key = lua_ctx.create_registry_value(handler)?;
            let unused_key = match pending_bindings.lock() {
                Ok(mut guard) => match guard.entry(chord) {
                    Entry::Vacant(slot) => {
                        slot.insert(key);
                        None
                    }
                    Entry::Occupied(_) => Some(key),
                },
                Err(_) => Some(key),
            };
            if let Some(dropped_key) = unused_key {
                let _ = lua_ctx.remove_registry_value(dropped_key);
            }
            Ok(())
        })?;
    api.set("bind_if_unbound", bind_if_unbound_fn)?;

    // `kylver.action.*` pure constructors returning declarative action tables
    let action_tbl = lua.create_table()?;
    action_tbl.set(
        "close_focused",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "close_focused"))?,
    )?;
    action_tbl.set(
        "focus_next",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "focus_next"))?,
    )?;
    action_tbl.set(
        "focus_prev",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "focus_prev"))?,
    )?;
    action_tbl.set(
        "swap_master",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "swap_master"))?,
    )?;
    action_tbl.set(
        "toggle_floating",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "toggle_floating"))?,
    )?;
    action_tbl.set(
        "toggle_launcher",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "toggle_launcher"))?,
    )?;
    action_tbl.set(
        "open_settings",
        lua.create_function(|lua_ctx, page: Option<String>| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "open_settings")?;
            if let Some(p) = page {
                tbl.set("page", p)?;
            }
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "open_wallpaper_picker",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "open_wallpaper_picker"))?,
    )?;
    action_tbl.set(
        "next_wallpaper",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "next_wallpaper"))?,
    )?;
    action_tbl.set(
        "open_capture_overlay",
        lua.create_function(|lua_ctx, mode: Option<String>| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "open_capture_overlay")?;
            if let Some(m) = mode {
                tbl.set("mode", m)?;
            }
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "toggle_recording",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "toggle_recording"))?,
    )?;
    action_tbl.set(
        "lock_session",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "lock_session"))?,
    )?;
    action_tbl.set(
        "quit",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "quit"))?,
    )?;
    action_tbl.set(
        "resize_focused",
        lua.create_function(|lua_ctx, (dx, dy): (f64, f64)| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "resize_focused")?;
            tbl.set("dx", dx)?;
            tbl.set("dy", dy)?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "resize_master",
        lua.create_function(|lua_ctx, delta: f64| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "resize_master")?;
            tbl.set("delta", delta)?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "switch_workspace",
        lua.create_function(|lua_ctx, ws: u32| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "switch_workspace")?;
            tbl.set("workspace", ws)?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "move_to_workspace",
        lua.create_function(|lua_ctx, ws: u32| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "move_to_workspace")?;
            tbl.set("workspace", ws)?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "spawn",
        lua.create_function(|lua_ctx, (program, args): (String, Option<Table>)| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "spawn")?;
            tbl.set("program", program)?;
            if let Some(args_tbl) = args {
                tbl.set("args", args_tbl)?;
            }
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "toggle_overview",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "toggle_overview"))?,
    )?;
    action_tbl.set(
        "stash_focused",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "stash_focused"))?,
    )?;
    action_tbl.set(
        "focus_direction",
        lua.create_function(|lua_ctx, dir: String| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "focus_direction")?;
            tbl.set("dir", dir)?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "move_direction",
        lua.create_function(|lua_ctx, dir: String| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "move_direction")?;
            tbl.set("dir", dir)?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "toggle_fullscreen",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "toggle_fullscreen"))?,
    )?;
    action_tbl.set(
        "switch_focus_floating_tiling",
        lua.create_function(|lua_ctx, ()| {
            make_simple_action(lua_ctx, "switch_focus_floating_tiling")
        })?,
    )?;
    action_tbl.set(
        "focus_workspace_delta",
        lua.create_function(|lua_ctx, delta: i32| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "focus_workspace_delta")?;
            tbl.set("delta", delta)?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "focus_workspace_previous",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "focus_workspace_previous"))?,
    )?;
    action_tbl.set(
        "layout_command",
        lua.create_function(|lua_ctx, (command, args): (String, Option<Table>)| {
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "layout_command")?;
            tbl.set("command", command)?;
            if let Some(args_tbl) = args {
                tbl.set("args", args_tbl)?;
            }
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "cycle_keyboard_layout",
        lua.create_function(|lua_ctx, delta: Option<f64>| {
            let resolved = match delta {
                None => 1_i32,
                Some(raw) => parse_i32_arg("cycle_keyboard_layout", "delta", raw)?,
            };
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "cycle_keyboard_layout")?;
            tbl.set("delta", resolved)?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "set_keyboard_layout",
        lua.create_function(|lua_ctx, index: f64| {
            let resolved = parse_u32_arg("set_keyboard_layout", "index", index)?;
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "set_keyboard_layout")?;
            tbl.set("index", resolved)?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "audio_volume_step",
        lua.create_function(|lua_ctx, delta_pct: f64| {
            let resolved = parse_i8_step_arg("audio_volume_step", "delta_pct", delta_pct)?;
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "audio_volume_step")?;
            tbl.set("delta_pct", i32::from(resolved))?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "audio_toggle_mute",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "audio_toggle_mute"))?,
    )?;
    action_tbl.set(
        "audio_toggle_mic_mute",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "audio_toggle_mic_mute"))?,
    )?;
    action_tbl.set(
        "media_play_pause",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "media_play_pause"))?,
    )?;
    action_tbl.set(
        "media_play",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "media_play"))?,
    )?;
    action_tbl.set(
        "media_pause",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "media_pause"))?,
    )?;
    action_tbl.set(
        "media_next",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "media_next"))?,
    )?;
    action_tbl.set(
        "media_prev",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "media_prev"))?,
    )?;
    action_tbl.set(
        "media_stop",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "media_stop"))?,
    )?;
    action_tbl.set(
        "brightness_step",
        lua.create_function(|lua_ctx, delta_pct: f64| {
            let resolved = parse_i8_step_arg("brightness_step", "delta_pct", delta_pct)?;
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "brightness_step")?;
            tbl.set("delta_pct", i32::from(resolved))?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "kbd_brightness_step",
        lua.create_function(|lua_ctx, delta_pct: f64| {
            let resolved = parse_i8_step_arg("kbd_brightness_step", "delta_pct", delta_pct)?;
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "kbd_brightness_step")?;
            tbl.set("delta_pct", i32::from(resolved))?;
            Ok(tbl)
        })?,
    )?;
    action_tbl.set(
        "notifications_toggle_dnd",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "notifications_toggle_dnd"))?,
    )?;
    action_tbl.set(
        "notifications_dismiss",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "notifications_dismiss"))?,
    )?;
    action_tbl.set(
        "notifications_dismiss_all",
        lua.create_function(|lua_ctx, ()| {
            make_simple_action(lua_ctx, "notifications_dismiss_all")
        })?,
    )?;
    action_tbl.set(
        "toggle_bar",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "toggle_bar"))?,
    )?;
    action_tbl.set(
        "open_power_menu",
        lua.create_function(|lua_ctx, ()| make_simple_action(lua_ctx, "open_power_menu"))?,
    )?;
    action_tbl.set(
        "open_shell_modal",
        lua.create_function(|lua_ctx, (modal_id, args): (String, Option<Table>)| {
            let trimmed = modal_id.trim();
            if trimmed.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "open_shell_modal: `modal_id` must not be empty".to_owned(),
                ));
            }
            let tbl = lua_ctx.create_table()?;
            tbl.set("type", "open_shell_modal")?;
            tbl.set("modal_id", trimmed)?;
            if let Some(args_tbl) = args {
                tbl.set("args", args_tbl)?;
            }
            Ok(tbl)
        })?,
    )?;
    api.set("action", action_tbl)?;

    let defaults_tbl = build_defaults_table(lua, defaults)?;
    api.set("defaults", defaults_tbl)?;

    Ok(api)
}

fn make_simple_action(lua: &Lua, kind: &str) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    tbl.set("type", kind)?;
    Ok(tbl)
}

fn build_workflow_ctx(
    lua: &Lua,
    ctx: &WorkflowContext,
    defaults: &BTreeMap<String, DefaultValue>,
) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    tbl.set("terminal", ctx.terminal.as_str())?;
    match ctx.focused_id {
        Some(id) => tbl.set("focused_id", id.0)?,
        None => tbl.set("focused_id", Value::Nil)?,
    }
    tbl.set("window_count", ctx.window_count)?;
    tbl.set("master_ratio", f64::from(ctx.master_ratio))?;
    tbl.set("focused_floating", ctx.focused_floating)?;
    tbl.set("active_layout", ctx.active_layout.as_str())?;
    tbl.set("overview_active", ctx.overview_active)?;
    tbl.set("defaults", build_defaults_table(lua, defaults)?)?;
    Ok(tbl)
}

fn build_defaults_table(
    lua: &Lua,
    defaults: &BTreeMap<String, DefaultValue>,
) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    for (k, v) in defaults {
        match v {
            DefaultValue::Bool(b) => tbl.set(k.as_str(), *b)?,
            DefaultValue::Int(i) => tbl.set(k.as_str(), *i)?,
            DefaultValue::Float(f) => tbl.set(k.as_str(), *f)?,
            DefaultValue::String(s) => tbl.set(k.as_str(), s.as_str())?,
        }
    }
    Ok(tbl)
}

fn parse_returned_actions(plugin_id: &str, value: Value) -> mlua::Result<Option<Vec<Action>>> {
    match value {
        Value::Nil => Ok(None),
        Value::Table(tbl) => {
            // Allow returning either a single action table `{ type = "..." }` or a list of them.
            if tbl.get::<Option<String>>("type")?.is_some() {
                return Ok(Some(vec![parse_single_action(plugin_id, &tbl)?]));
            }
            let mut out = Vec::new();
            for item in tbl.sequence_values::<Table>() {
                let action_tbl = item?;
                out.push(parse_single_action(plugin_id, &action_tbl)?);
            }
            Ok(Some(out))
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` handler must return nil or action table(s), got {}",
            other.type_name()
        ))),
    }
}

fn parse_single_action(plugin_id: &str, tbl: &Table) -> mlua::Result<Action> {
    let kind: String = tbl.get("type")?;
    match kind.as_str() {
        "close_focused" => Ok(Action::CloseFocused),
        "focus_next" => Ok(Action::FocusNext),
        "focus_prev" => Ok(Action::FocusPrev),
        "swap_master" => Ok(Action::SwapMaster),
        "toggle_floating" => Ok(Action::ToggleFocusedFloating),
        "toggle_launcher" => Ok(Action::ToggleLauncher),
        "open_settings" => {
            let page: Option<String> = tbl.get("page")?;
            Ok(Action::OpenSettings { page })
        }
        "open_wallpaper_picker" => Ok(Action::OpenWallpaperPicker),
        "next_wallpaper" => Ok(Action::NextWallpaper),
        "open_capture_overlay" => {
            let mode: Option<String> = tbl.get("mode")?;
            Ok(Action::OpenCaptureOverlay { mode })
        }
        "toggle_recording" => Ok(Action::ToggleScreenRecording),
        "lock_session" => Ok(Action::LockSession),
        "quit" => Ok(Action::Quit),
        "resize_focused" => {
            let dx = read_finite_f32(tbl, "dx", 0.0)?;
            let dy = read_finite_f32(tbl, "dy", 0.0)?;
            Ok(Action::ResizeFocused { dx, dy })
        }
        "resize_master" => {
            let delta = read_finite_f32(tbl, "delta", 0.0)?;
            Ok(Action::ResizeMaster { delta })
        }
        "switch_workspace" => {
            let ws: u32 = tbl.get("workspace")?;
            Ok(Action::SwitchWorkspace(ws.max(1)))
        }
        "move_to_workspace" => {
            let ws: u32 = tbl.get("workspace")?;
            Ok(Action::MoveFocusedToWorkspace(ws.max(1)))
        }
        "spawn" => {
            let program: String = tbl.get("program")?;
            let mut args = Vec::new();
            if let Some(args_tbl) = tbl.get::<Option<Table>>("args")? {
                for item in args_tbl.sequence_values::<String>() {
                    args.push(item?);
                }
            }
            Ok(Action::Spawn { program, args })
        }
        "toggle_overview" => Ok(Action::ToggleOverview),
        "stash_focused" => Ok(Action::StashFocused),
        "focus_direction" => {
            let raw: String = tbl.get("dir")?;
            Ok(Action::FocusDirection(parse_direction(plugin_id, &raw)?))
        }
        "move_direction" => {
            let raw: String = tbl.get("dir")?;
            Ok(Action::MoveDirection(parse_direction(plugin_id, &raw)?))
        }
        "toggle_fullscreen" => Ok(Action::ToggleFullscreen),
        "switch_focus_floating_tiling" => Ok(Action::SwitchFocusBetweenFloatingAndTiling),
        "focus_workspace_delta" => {
            let delta: i32 = tbl.get("delta")?;
            Ok(Action::FocusWorkspaceDelta(delta))
        }
        "focus_workspace_previous" => Ok(Action::FocusWorkspacePrevious),
        "layout_command" => {
            let command: String = tbl.get("command")?;
            let mut args: BTreeMap<String, LayoutValue> = BTreeMap::new();
            if let Some(args_tbl) = tbl.get::<Option<Table>>("args")? {
                for pair in args_tbl.pairs::<String, Value>() {
                    let (k, v) = pair?;
                    args.insert(k, lua_to_layout_value(v, 0)?);
                }
            }
            Ok(Action::LayoutCommand { command, args })
        }
        "cycle_keyboard_layout" => {
            let delta = match tbl.get::<Option<f64>>("delta")? {
                None => 1_i32,
                Some(raw) => parse_i32_arg("cycle_keyboard_layout", "delta", raw)?,
            };
            Ok(Action::CycleKeyboardLayout { delta })
        }
        "set_keyboard_layout" => {
            let raw: f64 = tbl.get("index")?;
            let index = parse_u32_arg("set_keyboard_layout", "index", raw)?;
            Ok(Action::SetKeyboardLayoutIndex(index))
        }
        "audio_volume_step" => {
            let raw: f64 = tbl.get("delta_pct")?;
            let delta_pct = parse_i8_step_arg("audio_volume_step", "delta_pct", raw)?;
            Ok(Action::Audio(AudioAction::VolumeStep { delta_pct }))
        }
        "audio_toggle_mute" => Ok(Action::Audio(AudioAction::ToggleMute)),
        "audio_toggle_mic_mute" => Ok(Action::Audio(AudioAction::ToggleMicMute)),
        "media_play_pause" => Ok(Action::Media(MediaAction::PlayPause)),
        "media_play" => Ok(Action::Media(MediaAction::Play)),
        "media_pause" => Ok(Action::Media(MediaAction::Pause)),
        "media_next" => Ok(Action::Media(MediaAction::Next)),
        "media_prev" => Ok(Action::Media(MediaAction::Previous)),
        "media_stop" => Ok(Action::Media(MediaAction::Stop)),
        "brightness_step" => {
            let raw: f64 = tbl.get("delta_pct")?;
            let delta_pct = parse_i8_step_arg("brightness_step", "delta_pct", raw)?;
            Ok(Action::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Display,
                delta_pct,
            }))
        }
        "kbd_brightness_step" => {
            let raw: f64 = tbl.get("delta_pct")?;
            let delta_pct = parse_i8_step_arg("kbd_brightness_step", "delta_pct", raw)?;
            Ok(Action::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Keyboard,
                delta_pct,
            }))
        }
        "notifications_toggle_dnd" => Ok(Action::Notifications(NotificationAction::ToggleDnd)),
        "notifications_dismiss" => Ok(Action::Notifications(NotificationAction::DismissLatest)),
        "notifications_dismiss_all" => Ok(Action::Notifications(NotificationAction::DismissAll)),
        "toggle_bar" => Ok(Action::ToggleBar),
        "open_power_menu" => Ok(Action::OpenPowerMenu),
        "open_shell_modal" => {
            let raw_id: String = tbl.get("modal_id")?;
            let modal_id = raw_id.trim().to_owned();
            if modal_id.is_empty() {
                return Err(mlua::Error::RuntimeError(format!(
                    "workflow `{plugin_id}` open_shell_modal requires a non-empty `modal_id`"
                )));
            }
            let args_json = match tbl.get::<Option<Value>>("args")? {
                None | Some(Value::Nil) => None,
                Some(Value::String(s)) => {
                    let text = s.to_str()?.trim().to_owned();
                    if text.is_empty() {
                        None
                    } else if text.len() > MAX_MODAL_ARGS_JSON_BYTES {
                        return Err(mlua::Error::RuntimeError(format!(
                            "workflow `{plugin_id}` open_shell_modal `args` exceeds {MAX_MODAL_ARGS_JSON_BYTES} bytes"
                        )));
                    } else {
                        let _: serde_json::Value = serde_json::from_str(&text).map_err(|err| {
                            mlua::Error::RuntimeError(format!(
                                "workflow `{plugin_id}` open_shell_modal `args` is not valid JSON: {err}"
                            ))
                        })?;
                        Some(text)
                    }
                }
                Some(Value::Table(args_tbl)) => {
                    let mut remaining_nodes = MAX_MODAL_ARGS_NODES;
                    let mut remaining_bytes = MAX_MODAL_ARGS_JSON_BYTES;
                    let json_val = lua_table_to_json_strict(
                        plugin_id,
                        &args_tbl,
                        0,
                        &mut remaining_nodes,
                        &mut remaining_bytes,
                    )?;
                    let encoded = serde_json::to_string(&json_val).map_err(|err| {
                        mlua::Error::RuntimeError(format!(
                            "workflow `{plugin_id}` open_shell_modal failed to serialize `args`: {err}"
                        ))
                    })?;
                    if encoded.len() > MAX_MODAL_ARGS_JSON_BYTES {
                        return Err(mlua::Error::RuntimeError(format!(
                            "workflow `{plugin_id}` open_shell_modal `args` exceeds {MAX_MODAL_ARGS_JSON_BYTES} bytes"
                        )));
                    }
                    Some(encoded)
                }
                Some(other) => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "workflow `{plugin_id}` open_shell_modal `args` must be a table or JSON string, got {}",
                        other.type_name()
                    )));
                }
            };
            Ok(Action::OpenShellModal {
                modal_id,
                args_json,
            })
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` returned unknown action type `{other}`"
        ))),
    }
}

const MAX_MODAL_ARGS_DEPTH: usize = 8;
const MAX_MODAL_ARGS_NODES: usize = 1024;
const MAX_MODAL_ARGS_JSON_BYTES: usize = 16 * 1024;

fn consume_modal_budget(
    plugin_id: &str,
    remaining: &mut usize,
    cost: usize,
    label: &str,
) -> mlua::Result<()> {
    if cost > *remaining {
        return Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` open_shell_modal `args` exceeds {label} budget"
        )));
    }
    *remaining -= cost;
    Ok(())
}

fn parse_i8_step_arg(fn_name: &str, arg_name: &str, value: f64) -> mlua::Result<i8> {
    if !value.is_finite() || value.fract() != 0.0 || !(-100.0..=100.0).contains(&value) {
        return Err(mlua::Error::RuntimeError(format!(
            "{fn_name}: `{arg_name}` must be a finite integer in -100..=100, got {value}"
        )));
    }
    Ok(value as i8)
}

fn lua_value_to_json_strict(
    plugin_id: &str,
    value: Value,
    depth: usize,
    remaining_nodes: &mut usize,
    remaining_bytes: &mut usize,
) -> mlua::Result<serde_json::Value> {
    match value {
        Value::Nil => {
            consume_modal_budget(plugin_id, remaining_bytes, 4, "byte")?;
            Ok(serde_json::Value::Null)
        }
        Value::Boolean(b) => {
            consume_modal_budget(plugin_id, remaining_bytes, if b { 4 } else { 5 }, "byte")?;
            Ok(serde_json::Value::Bool(b))
        }
        Value::Integer(i) => {
            consume_modal_budget(plugin_id, remaining_bytes, 2, "byte")?;
            Ok(serde_json::Value::Number(serde_json::Number::from(i)))
        }
        Value::Number(n) => {
            if !n.is_finite() {
                return Err(mlua::Error::RuntimeError(format!(
                    "workflow `{plugin_id}` open_shell_modal `args` contains non-finite number {n}"
                )));
            }
            consume_modal_budget(plugin_id, remaining_bytes, 2, "byte")?;
            // `i64::MAX as f64` rounds up to `2^63`; strict `<` avoids saturating `2^63` to `i64::MAX`.
            if n.fract() == 0.0 && n >= (i64::MIN as f64) && n < (i64::MAX as f64) {
                Ok(serde_json::Value::Number(serde_json::Number::from(
                    n as i64,
                )))
            } else {
                serde_json::Number::from_f64(n)
                    .map(serde_json::Value::Number)
                    .ok_or_else(|| {
                        mlua::Error::RuntimeError(format!(
                            "workflow `{plugin_id}` open_shell_modal `args` contains unrepresentable number {n}"
                        ))
                    })
            }
        }
        Value::String(s) => {
            let borrowed = s.to_str()?;
            consume_modal_budget(plugin_id, remaining_bytes, borrowed.len() + 2, "byte")?;
            Ok(serde_json::Value::String(borrowed.to_owned()))
        }
        Value::Table(tbl) => {
            lua_table_to_json_strict(plugin_id, &tbl, depth + 1, remaining_nodes, remaining_bytes)
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` open_shell_modal `args` contains unsupported value type {}",
            other.type_name()
        ))),
    }
}

fn lua_table_to_json_strict(
    plugin_id: &str,
    tbl: &Table,
    depth: usize,
    remaining_nodes: &mut usize,
    remaining_bytes: &mut usize,
) -> mlua::Result<serde_json::Value> {
    if depth > MAX_MODAL_ARGS_DEPTH {
        return Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` open_shell_modal `args` exceeds max nesting depth {MAX_MODAL_ARGS_DEPTH}"
        )));
    }
    consume_modal_budget(plugin_id, remaining_nodes, 1, "node")?;
    consume_modal_budget(plugin_id, remaining_bytes, 2, "byte")?;

    let mut pairs: Vec<(Value, Value)> = Vec::new();
    for entry in tbl.pairs::<Value, Value>() {
        consume_modal_budget(plugin_id, remaining_nodes, 1, "node")?;
        pairs.push(entry?);
    }
    if pairs.is_empty() {
        return Ok(serde_json::Value::Object(serde_json::Map::new()));
    }

    let seq_len = pairs.len();
    let mut seq_indices: Vec<usize> = Vec::with_capacity(seq_len);
    let mut all_int_keys = true;
    for (k, _) in &pairs {
        match k {
            Value::Integer(i) if *i >= 1 && (*i as usize) <= seq_len => {
                seq_indices.push(*i as usize);
            }
            Value::Number(n)
                if n.is_finite() && n.fract() == 0.0 && *n >= 1.0 && (*n as usize) <= seq_len =>
            {
                seq_indices.push(*n as usize);
            }
            _ => {
                all_int_keys = false;
                break;
            }
        }
    }
    if all_int_keys {
        seq_indices.sort_unstable();
        let contiguous = seq_indices
            .iter()
            .enumerate()
            .all(|(pos, idx)| *idx == pos + 1);
        if contiguous {
            let mut ordered: Vec<(usize, Value)> = Vec::with_capacity(seq_len);
            for (k, v) in pairs {
                let idx = match k {
                    Value::Integer(i) => i as usize,
                    Value::Number(n) => n as usize,
                    _ => 0,
                };
                ordered.push((idx, v));
            }
            ordered.sort_by_key(|(idx, _)| *idx);
            let mut arr = Vec::with_capacity(seq_len);
            for (_, v) in ordered {
                arr.push(lua_value_to_json_strict(
                    plugin_id,
                    v,
                    depth,
                    remaining_nodes,
                    remaining_bytes,
                )?);
            }
            return Ok(serde_json::Value::Array(arr));
        }
    }

    let mut map = serde_json::Map::new();
    for (k, v) in pairs {
        let key_str = match k {
            Value::String(s) => {
                let borrowed = s.to_str()?;
                consume_modal_budget(plugin_id, remaining_bytes, borrowed.len() + 3, "byte")?;
                borrowed.to_owned()
            }
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "workflow `{plugin_id}` open_shell_modal `args` object keys must be strings, got {}",
                    other.type_name()
                )));
            }
        };
        map.insert(
            key_str,
            lua_value_to_json_strict(plugin_id, v, depth, remaining_nodes, remaining_bytes)?,
        );
    }
    Ok(serde_json::Value::Object(map))
}

fn parse_i32_arg(fn_name: &str, arg_name: &str, value: f64) -> mlua::Result<i32> {
    if !value.is_finite()
        || value.fract() != 0.0
        || value < f64::from(i32::MIN)
        || value > f64::from(i32::MAX)
    {
        return Err(mlua::Error::RuntimeError(format!(
            "{fn_name}: `{arg_name}` must be a finite 32-bit integer, got {value}"
        )));
    }
    Ok(value as i32)
}

fn parse_u32_arg(fn_name: &str, arg_name: &str, value: f64) -> mlua::Result<u32> {
    if !value.is_finite() || value.fract() != 0.0 || value < 0.0 || value > f64::from(u32::MAX) {
        return Err(mlua::Error::RuntimeError(format!(
            "{fn_name}: `{arg_name}` must be a non-negative 32-bit integer, got {value}"
        )));
    }
    Ok(value as u32)
}

fn parse_direction(plugin_id: &str, raw: &str) -> mlua::Result<Direction> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" => Ok(Direction::Left),
        "right" => Ok(Direction::Right),
        "up" => Ok(Direction::Up),
        "down" => Ok(Direction::Down),
        other => Err(mlua::Error::RuntimeError(format!(
            "workflow `{plugin_id}` returned unknown direction `{other}`"
        ))),
    }
}

fn read_finite_f32(table: &Table, key: &str, fallback: f32) -> mlua::Result<f32> {
    let val: f64 = table.get(key)?;
    let cast = val as f32;
    if !cast.is_finite() {
        return Ok(fallback);
    }
    Ok(cast)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn test_ctx() -> WorkflowContext {
        WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: Some(WindowId(1)),
            window_count: 2,
            master_ratio: 0.55,
            focused_floating: false,
            active_layout: "kylver.master".to_owned(),
            overview_active: false,
        }
    }

    fn write_workflow_plugin(dir: &Path, id: &str, script: &str) {
        std::fs::create_dir_all(dir).expect("mkdir");
        std::fs::write(
            dir.join("manifest.toml"),
            format!(
                r#"
id = "{id}"
name = "{id}"
kind = "workflow"
entry = "keybinds.luau"
capabilities = ["window.manage", "window.resize", "process.spawn", "session.control"]
"#
            ),
        )
        .expect("write manifest");
        std::fs::write(dir.join("keybinds.luau"), script).expect("write script");
    }

    #[test]
    fn read_finite_f32_rejects_non_finite_and_f32_overflow_values() {
        let lua = Lua::new();
        let tbl = lua.create_table().expect("create table");
        tbl.set("overflow_pos", 1e300_f64).expect("set");
        tbl.set("overflow_neg", -1e300_f64).expect("set");
        tbl.set("nan", f64::NAN).expect("set");
        tbl.set("inf", f64::INFINITY).expect("set");
        tbl.set("neg_inf", f64::NEG_INFINITY).expect("set");
        tbl.set("f32_max", f64::from(f32::MAX)).expect("set");
        tbl.set("f32_min", f64::from(-f32::MAX)).expect("set");
        tbl.set("normal", 64.5_f64).expect("set");

        assert_eq!(
            read_finite_f32(&tbl, "overflow_pos", 0.0).expect("read"),
            0.0
        );
        assert_eq!(
            read_finite_f32(&tbl, "overflow_neg", 0.0).expect("read"),
            0.0
        );
        assert_eq!(read_finite_f32(&tbl, "nan", 1.5).expect("read"), 1.5);
        assert_eq!(read_finite_f32(&tbl, "inf", -2.0).expect("read"), -2.0);
        assert_eq!(read_finite_f32(&tbl, "neg_inf", 3.0).expect("read"), 3.0);
        assert_eq!(
            read_finite_f32(&tbl, "f32_max", 0.0).expect("read"),
            f32::MAX
        );
        assert_eq!(
            read_finite_f32(&tbl, "f32_min", 0.0).expect("read"),
            -f32::MAX
        );
        assert_eq!(read_finite_f32(&tbl, "normal", 0.0).expect("read"), 64.5);
    }

    #[test]
    fn workflow_resize_actions_reject_f32_overflow_and_non_finite_numbers() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("resize_bounds");
        write_workflow_plugin(
            &dir,
            "test.resize_bounds",
            &format!(
                r#"
local M = {{}}
function M.setup(kylver)
    kylver.bind("Mod+1", function(_ctx)
        return {{
            kylver.action.resize_focused(1e300, -1e300),
            kylver.action.resize_master(1e300),
        }}
    end)
    kylver.bind("Mod+2", function(_ctx)
        return {{
            kylver.action.resize_focused(0/0, 1/0),
            kylver.action.resize_master(-1/0),
        }}
    end)
    kylver.bind("Mod+3", function(_ctx)
        return {{
            kylver.action.resize_focused({f32_max}, {f32_neg_max}),
            kylver.action.resize_master(0.125),
        }}
    end)
end
return M
"#,
                f32_max = f64::from(f32::MAX),
                f32_neg_max = f64::from(-f32::MAX),
            ),
        );

        let plugin = LuauWorkflowPlugin::load_dir(&dir).expect("load plugin");
        let ctx = test_ctx();

        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+1").expect("parse"), &ctx)
                .expect("trigger Mod+1")
                .expect("bound"),
            vec![
                Action::ResizeFocused { dx: 0.0, dy: 0.0 },
                Action::ResizeMaster { delta: 0.0 },
            ]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+2").expect("parse"), &ctx)
                .expect("trigger Mod+2")
                .expect("bound"),
            vec![
                Action::ResizeFocused { dx: 0.0, dy: 0.0 },
                Action::ResizeMaster { delta: 0.0 },
            ]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+3").expect("parse"), &ctx)
                .expect("trigger Mod+3")
                .expect("bound"),
            vec![
                Action::ResizeFocused {
                    dx: f32::MAX,
                    dy: -f32::MAX,
                },
                Action::ResizeMaster { delta: 0.125 },
            ]
        );
    }

    #[test]
    fn bind_if_unbound_respects_normalized_chords_and_yields_to_explicit_bind() {
        let tmp = TempDir::new().expect("tempdir");
        let dir = tmp.path().join("bind_if_unbound");
        write_workflow_plugin(
            &dir,
            "test.bind_if_unbound",
            r#"
local M = {}
function M.setup(kylver)
    -- Primary bind followed by alias using different modifier alias/casing.
    kylver.bind("Mod+Page_Up", function(_ctx)
        return { kylver.action.toggle_launcher() }
    end)
    kylver.bind_if_unbound("super+page_up", function(_ctx)
        return { kylver.action.focus_workspace_delta(-1) }
    end)

    -- Fallback bind followed by primary bind: primary wins.
    kylver.bind_if_unbound("Mod+H", function(_ctx)
        return { kylver.action.focus_direction("left") }
    end)
    kylver.bind("mod+h", function(_ctx)
        return { kylver.action.close_focused() }
    end)

    -- Unclaimed fallback binds normally.
    kylver.bind_if_unbound("Mod+U", function(_ctx)
        return { kylver.action.focus_workspace_delta(-1) }
    end)
end
return M
"#,
        );

        let plugin = LuauWorkflowPlugin::load_dir(&dir).expect("load plugin");
        let ctx = test_ctx();

        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+Page_Up").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::ToggleLauncher]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+H").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::CloseFocused]
        );
        assert_eq!(
            plugin
                .trigger(&KeyChord::parse("Mod+U").expect("parse"), &ctx)
                .expect("trigger")
                .expect("bound"),
            vec![Action::FocusWorkspaceDelta(-1)]
        );
    }

    fn sample_ctx() -> WorkflowContext {
        WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: None,
            window_count: 0,
            master_ratio: 0.55,
            focused_floating: false,
            active_layout: "kylver.master".to_owned(),
            overview_active: false,
        }
    }

    #[test]
    fn default_roots_with_follows_xdg_data_dirs_and_override_precedence() {
        let env = kylver_tokens::XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_data_dirs: Some("/opt/distro/share:/usr/share".to_owned()),
            exe_dir: Some(PathBuf::from("/opt/kylver/bin")),
            cwd: Some(PathBuf::from("/work/kylver-de")),
            ..kylver_tokens::XdgEnv::default()
        };

        let roots = WorkflowRegistry::default_roots_with(
            &env,
            Some(Path::new("/env/workflows")),
            Some(Path::new("/cli/workflows")),
        );
        assert_eq!(
            roots,
            vec![
                PathBuf::from("/usr/share/kylver/workflows"),
                PathBuf::from("/opt/distro/share/kylver/workflows"),
                PathBuf::from("/opt/kylver/share/kylver/workflows"),
                PathBuf::from("/home/alice/.local/share/kylver/workflows"),
                PathBuf::from("/opt/workflows"),
                PathBuf::from("/work/kylver-de/workflows"),
                PathBuf::from("/env/workflows"),
                PathBuf::from("/cli/workflows"),
                PathBuf::from("/home/alice/.config/kylver/workflows"),
            ]
        );
    }

    #[test]
    fn lock_session_action_binds_mod_escape_and_xf86screensaver_and_enforces_capability() {
        let ctx = sample_ctx();

        // 1. Default bundled `workflows/keybinds` plugin binds Mod+Escape and XF86ScreenSaver.
        let workspace_workflows =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows/keybinds");
        let plugin = LuauWorkflowPlugin::load_dir(&workspace_workflows)
            .expect("load bundled workflows/keybinds");

        let mod_escape = KeyChord::parse("Mod+Escape").expect("parse Mod+Escape");
        let screensaver = KeyChord::parse("XF86ScreenSaver").expect("parse XF86ScreenSaver");
        assert_eq!(
            plugin
                .trigger(&mod_escape, &ctx)
                .expect("trigger Mod+Escape"),
            Some(vec![Action::LockSession])
        );
        assert_eq!(
            plugin
                .trigger(&screensaver, &ctx)
                .expect("trigger XF86ScreenSaver"),
            Some(vec![Action::LockSession])
        );

        // 2. `session_lock` is overridable via `KeybindOverrides` (`keybinds.toml`).
        let overrides = KeybindOverrides {
            resize_step_px: None,
            bindings: BTreeMap::from([("session_lock".to_owned(), "Mod+Ctrl+X".to_owned())]),
            ..KeybindOverrides::default()
        };
        let rebound = LuauWorkflowPlugin::load_dir_with_overrides(&workspace_workflows, &overrides)
            .expect("load bundled workflows/keybinds with override");
        let custom_chord = KeyChord::parse("Mod+Ctrl+X").expect("parse Mod+Ctrl+X");
        assert_eq!(
            rebound
                .trigger(&mod_escape, &ctx)
                .expect("old chord unbound"),
            None
        );
        assert_eq!(
            rebound
                .trigger(&custom_chord, &ctx)
                .expect("trigger overridden lock chord"),
            Some(vec![Action::LockSession])
        );

        // 3. Fallback keybinds without plugins also map Mod+Escape and XF86ScreenSaver.
        let empty_registry = WorkflowRegistry::discover(Vec::new());
        assert_eq!(
            empty_registry.dispatch_key(&mod_escape, &ctx),
            Some(vec![Action::LockSession])
        );
        assert_eq!(
            empty_registry.dispatch_key(&screensaver, &ctx),
            Some(vec![Action::LockSession])
        );

        // 4. A workflow without `session.control` capability is denied `kylver.action.lock_session()`.
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("manifest.toml"),
            r#"
id = "test.unprivileged_lock"
name = "Unprivileged Lock"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["window.manage"]
"#,
        )
        .expect("write manifest");
        std::fs::write(
            tmp.path().join("init.luau"),
            r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+Escape", function(_ctx)
        return { kylver.action.lock_session() }
    end)
end
return M
"#,
        )
        .expect("write init.luau");
        let unpriv = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load unprivileged plugin");
        let err = unpriv
            .trigger(&mod_escape, &ctx)
            .expect_err("lock_session must require session.control capability");
        assert!(
            matches!(
                err,
                LuauError::CapabilityDenied {
                    capability: "session.control",
                    ..
                }
            ),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn keyboard_layout_workflow_actions_parse_and_validate_arguments() {
        let ctx = sample_ctx();
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("manifest.toml"),
            r#"
id = "test.keyboard_layouts"
name = "Keyboard Layouts"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["window.manage"]
"#,
        )
        .expect("write manifest");
        std::fs::write(
            tmp.path().join("init.luau"),
            r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+Space", function(_ctx)
        return { kylver.action.cycle_keyboard_layout() }
    end)
    kylver.bind("Mod+Shift+Space", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(-1) }
    end)
    kylver.bind("Mod+Ctrl+1", function(_ctx)
        return { kylver.action.set_keyboard_layout(2) }
    end)
    kylver.bind("Mod+Ctrl+2", function(_ctx)
        return { kylver.action.set_keyboard_layout(-1) }
    end)
    kylver.bind("Mod+Ctrl+3", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(1.5) }
    end)
    kylver.bind("Mod+Ctrl+4", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(0 / 0) }
    end)
    kylver.bind("Mod+Ctrl+5", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(math.huge) }
    end)
    kylver.bind("Mod+Ctrl+6", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(-math.huge) }
    end)
    kylver.bind("Mod+Ctrl+7", function(_ctx)
        return { kylver.action.cycle_keyboard_layout(2 ^ 31) }
    end)
    kylver.bind("Mod+Ctrl+8", function(_ctx)
        return { kylver.action.set_keyboard_layout(2 ^ 32) }
    end)
    kylver.bind("Mod+Ctrl+9", function(_ctx)
        return { kylver.action.set_keyboard_layout(0 / 0) }
    end)
    kylver.bind("Mod+Ctrl+0", function(_ctx)
        return { kylver.action.set_keyboard_layout(math.huge) }
    end)
end
return M
"#,
        )
        .expect("write init.luau");

        let plugin = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load keyboard layout plugin");
        let next_chord = KeyChord::parse("Mod+Space").expect("parse Mod+Space");
        let prev_chord = KeyChord::parse("Mod+Shift+Space").expect("parse Mod+Shift+Space");
        let set_chord = KeyChord::parse("Mod+Ctrl+1").expect("parse Mod+Ctrl+1");

        assert_eq!(
            plugin.trigger(&next_chord, &ctx).expect("trigger next"),
            Some(vec![Action::CycleKeyboardLayout { delta: 1 }])
        );
        assert_eq!(
            plugin.trigger(&prev_chord, &ctx).expect("trigger prev"),
            Some(vec![Action::CycleKeyboardLayout { delta: -1 }])
        );
        assert_eq!(
            plugin.trigger(&set_chord, &ctx).expect("trigger set"),
            Some(vec![Action::SetKeyboardLayoutIndex(2)])
        );

        for (chord_str, reason) in [
            ("Mod+Ctrl+2", "negative layout index"),
            ("Mod+Ctrl+3", "fractional delta"),
            ("Mod+Ctrl+4", "NaN (0/0) delta"),
            ("Mod+Ctrl+5", "+inf (math.huge) delta"),
            ("Mod+Ctrl+6", "-inf (-math.huge) delta"),
            ("Mod+Ctrl+7", "out-of-range i32 (2^31) delta"),
            ("Mod+Ctrl+8", "out-of-range u32 (2^32) index"),
            ("Mod+Ctrl+9", "NaN (0/0) index"),
            ("Mod+Ctrl+0", "+inf (math.huge) index"),
        ] {
            let chord = KeyChord::parse(chord_str).expect("parse invalid test chord");
            assert!(
                plugin.trigger(&chord, &ctx).is_err(),
                "{reason} must be rejected"
            );
        }
    }

    #[test]
    fn bundled_workflow_and_fallback_cover_workspaces_1_to_9_and_hardware_keys() {
        let ctx = sample_ctx();
        let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let bundled = WorkflowRegistry::discover(vec![workflows_root]);
        let fallback = WorkflowRegistry::discover(Vec::new());

        // 1. Both bundled Luau workflow and fallback cover Mod+1..9, Mod+0 (ws 10) and Shift variants.
        for ws in 1..=10_u32 {
            let key_digit = if ws == 10 { 0 } else { ws };
            let switch_chord =
                KeyChord::parse(&format!("Mod+{key_digit}")).expect("parse workspace switch chord");
            let move_chord = KeyChord::parse(&format!("Mod+Shift+{key_digit}"))
                .expect("parse workspace move chord");
            assert_eq!(
                bundled.dispatch_key(&switch_chord, &ctx),
                Some(vec![Action::SwitchWorkspace(ws)]),
                "bundled Mod+{key_digit}"
            );
            assert_eq!(
                fallback.dispatch_key(&switch_chord, &ctx),
                Some(vec![Action::SwitchWorkspace(ws)]),
                "fallback Mod+{key_digit}"
            );
            assert_eq!(
                bundled.dispatch_key(&move_chord, &ctx),
                Some(vec![Action::MoveFocusedToWorkspace(ws)]),
                "bundled Mod+Shift+{key_digit}"
            );
            assert_eq!(
                fallback.dispatch_key(&move_chord, &ctx),
                Some(vec![Action::MoveFocusedToWorkspace(ws)]),
                "fallback Mod+Shift+{key_digit}"
            );
        }

        // 2. Hardware XF86 audio, media, brightness, and lock keys match in both bundled & fallback.
        let expected_hw = [
            (
                "XF86AudioRaiseVolume",
                Action::Audio(AudioAction::VolumeStep { delta_pct: 5 }),
            ),
            (
                "XF86AudioLowerVolume",
                Action::Audio(AudioAction::VolumeStep { delta_pct: -5 }),
            ),
            ("XF86AudioMute", Action::Audio(AudioAction::ToggleMute)),
            (
                "XF86AudioMicMute",
                Action::Audio(AudioAction::ToggleMicMute),
            ),
            ("XF86AudioPlay", Action::Media(MediaAction::PlayPause)),
            ("XF86AudioPause", Action::Media(MediaAction::Pause)),
            ("XF86AudioNext", Action::Media(MediaAction::Next)),
            ("XF86AudioPrev", Action::Media(MediaAction::Previous)),
            ("XF86AudioStop", Action::Media(MediaAction::Stop)),
            (
                "XF86MonBrightnessUp",
                Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Display,
                    delta_pct: 5,
                }),
            ),
            (
                "XF86MonBrightnessDown",
                Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Display,
                    delta_pct: -5,
                }),
            ),
            (
                "XF86KbdBrightnessUp",
                Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Keyboard,
                    delta_pct: 5,
                }),
            ),
            (
                "XF86KbdBrightnessDown",
                Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Keyboard,
                    delta_pct: -5,
                }),
            ),
            ("XF86ScreenSaver", Action::LockSession),
        ];
        for (chord_str, expected_action) in expected_hw {
            let chord = KeyChord::parse(chord_str).expect("parse hardware chord");
            assert_eq!(
                bundled.dispatch_key(&chord, &ctx),
                Some(vec![expected_action.clone()]),
                "bundled {chord_str}"
            );
            assert_eq!(
                fallback.dispatch_key(&chord, &ctx),
                Some(vec![expected_action]),
                "fallback {chord_str}"
            );
        }

        // 3. System overlay & utility modal bindings + Mod+Ctrl+V conflict resolution.
        let expected_overlays = [
            ("Mod+Ctrl+V", Action::SwitchFocusBetweenFloatingAndTiling),
            (
                "Mod+Shift+V",
                Action::OpenShellModal {
                    modal_id: "kylver.clipboard".to_owned(),
                    args_json: None,
                },
            ),
            (
                "Mod+Period",
                Action::OpenShellModal {
                    modal_id: "kylver.emoji".to_owned(),
                    args_json: None,
                },
            ),
            (
                "Mod+Shift+T",
                Action::OpenShellModal {
                    modal_id: "kylver.theme-picker".to_owned(),
                    args_json: None,
                },
            ),
            (
                "Mod+Shift+N",
                Action::Notifications(NotificationAction::ToggleDnd),
            ),
            (
                "Mod+Ctrl+N",
                Action::Notifications(NotificationAction::DismissLatest),
            ),
            ("Mod+Shift+P", Action::OpenPowerMenu),
            ("Mod+Shift+B", Action::ToggleBar),
            (
                "Mod+Slash",
                Action::OpenShellModal {
                    modal_id: "menu.keybindings".to_owned(),
                    args_json: None,
                },
            ),
            (
                "Mod+Shift+E",
                Action::OpenShellModal {
                    modal_id: "menu.confirm".to_owned(),
                    args_json: Some(r#"{"action":"logout"}"#.to_owned()),
                },
            ),
        ];
        for (chord_str, expected_action) in expected_overlays {
            let chord = KeyChord::parse(chord_str).expect("parse overlay chord");
            assert_eq!(
                bundled.dispatch_key(&chord, &ctx),
                Some(vec![expected_action]),
                "bundled {chord_str}"
            );
        }

        // 4. Setting `confirm_session_quit = false` in a custom manifest routes Mod+Shift+E to Quit.
        let tmp = tempfile::tempdir().expect("tempdir");
        let src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows/keybinds");
        let raw_manifest =
            std::fs::read_to_string(src_dir.join("manifest.toml")).expect("read manifest");
        let raw_luau =
            std::fs::read_to_string(src_dir.join("keybinds.luau")).expect("read keybinds.luau");
        std::fs::write(
            tmp.path().join("manifest.toml"),
            raw_manifest.replace(
                "confirm_session_quit = true",
                "confirm_session_quit = false",
            ),
        )
        .expect("write modified manifest");
        std::fs::write(tmp.path().join("keybinds.luau"), raw_luau).expect("write keybinds.luau");
        let direct_quit_plugin = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load plugin");
        let quit_chord = KeyChord::parse("Mod+Shift+E").expect("parse Mod+Shift+E");
        assert_eq!(
            direct_quit_plugin
                .trigger(&quit_chord, &ctx)
                .expect("trigger Mod+Shift+E"),
            Some(vec![Action::Quit])
        );
    }

    #[test]
    fn dispatch_key_with_policy_enforces_lockscreen_allowlist_and_repeat_filtering() {
        let ctx = sample_ctx();
        let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let mut registry = WorkflowRegistry::discover(vec![workflows_root]);

        let vol_up = KeyChord::parse("XF86AudioRaiseVolume").expect("parse vol up");
        let mute = KeyChord::parse("XF86AudioMute").expect("parse mute");
        let play = KeyChord::parse("XF86AudioPlay").expect("parse play");
        let bright_up = KeyChord::parse("XF86MonBrightnessUp").expect("parse bright up");
        let kbd_up = KeyChord::parse("XF86KbdBrightnessUp").expect("parse kbd up");
        let terminal = KeyChord::parse("Mod+Return").expect("parse terminal");
        let clipboard = KeyChord::parse("Mod+Shift+V").expect("parse clipboard");
        let power = KeyChord::parse("Mod+Shift+P").expect("parse power");
        let resize = KeyChord::parse("Mod+Shift+H").expect("parse resize");
        let lock = KeyChord::parse("Mod+Escape").expect("parse lock");

        // Locked with default policy: audio/media/brightness pass; terminal/clipboard/power/lock are blocked (None).
        assert_eq!(
            registry.dispatch_key_with_policy(&vol_up, &ctx, true, false),
            Some(vec![Action::Audio(AudioAction::VolumeStep {
                delta_pct: 5
            })])
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&mute, &ctx, true, false),
            Some(vec![Action::Audio(AudioAction::ToggleMute)])
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&play, &ctx, true, false),
            Some(vec![Action::Media(MediaAction::PlayPause)])
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&bright_up, &ctx, true, false),
            Some(vec![Action::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Display,
                delta_pct: 5,
            })])
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&kbd_up, &ctx, true, false),
            Some(vec![Action::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Keyboard,
                delta_pct: 5,
            })])
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&terminal, &ctx, true, false),
            None
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&clipboard, &ctx, true, false),
            None
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&power, &ctx, true, false),
            None
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&lock, &ctx, true, false),
            None
        );

        // Repeat filtering (unlocked & locked): continuous steps repeat, discrete toggles do not.
        assert_eq!(
            registry.dispatch_key_with_policy(&vol_up, &ctx, false, true),
            Some(vec![Action::Audio(AudioAction::VolumeStep {
                delta_pct: 5
            })])
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&bright_up, &ctx, true, true),
            Some(vec![Action::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Display,
                delta_pct: 5,
            })])
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&resize, &ctx, false, true),
            Some(vec![Action::ResizeFocused { dx: -64.0, dy: 0.0 }])
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&mute, &ctx, false, true),
            Some(Vec::new())
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&mute, &ctx, true, true),
            Some(Vec::new())
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&play, &ctx, false, true),
            Some(Vec::new())
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&clipboard, &ctx, false, true),
            Some(Vec::new())
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&lock, &ctx, false, true),
            Some(Vec::new())
        );

        // Disabling `allow_audio_keys` blocks audio while keeping media & brightness allowed.
        registry.set_overrides(KeybindOverrides {
            lockscreen: LockscreenKeybindPolicy {
                allow_audio_keys: false,
                allow_media_keys: true,
                allow_brightness_keys: true,
            },
            ..KeybindOverrides::default()
        });
        assert_eq!(
            registry.dispatch_key_with_policy(&vol_up, &ctx, true, false),
            None
        );
        assert_eq!(
            registry.dispatch_key_with_policy(&mute, &ctx, true, false),
            None
        );
        assert!(
            registry
                .dispatch_key_with_policy(&play, &ctx, true, false)
                .is_some()
        );
        assert!(
            registry
                .dispatch_key_with_policy(&bright_up, &ctx, true, false)
                .is_some()
        );
    }

    #[test]
    fn hardware_and_shell_actions_enforce_capabilities_and_validate_arguments() {
        let ctx = sample_ctx();
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("manifest.toml"),
            r#"
id = "test.restricted"
name = "Restricted"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["window.manage"]
"#,
        )
        .expect("write manifest");
        std::fs::write(
            tmp.path().join("init.luau"),
            r#"
local M = {}
function M.setup(kylver)
    kylver.bind("XF86AudioMute", function(_ctx)
        return { kylver.action.audio_toggle_mute() }
    end)
    kylver.bind("Mod+Shift+B", function(_ctx)
        return { kylver.action.toggle_bar() }
    end)
    kylver.bind("Mod+Shift+P", function(_ctx)
        return { kylver.action.open_power_menu() }
    end)
    kylver.bind("Mod+Ctrl+1", function(_ctx)
        return { kylver.action.audio_volume_step(150) }
    end)
    kylver.bind("Mod+Ctrl+2", function(_ctx)
        return { kylver.action.brightness_step(0 / 0) }
    end)
    kylver.bind("Mod+Ctrl+3", function(_ctx)
        return { kylver.action.kbd_brightness_step(1.5) }
    end)
    kylver.bind("Mod+Ctrl+4", function(_ctx)
        return { kylver.action.open_shell_modal("   ") }
    end)
    kylver.bind("Mod+Ctrl+5", function(_ctx)
        return { kylver.action.open_shell_modal("menu.confirm", { bad = 0 / 0 }) }
    end)
end
return M
"#,
        )
        .expect("write init.luau");

        let plugin = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load restricted plugin");

        let err_hw = plugin
            .trigger(&KeyChord::parse("XF86AudioMute").expect("parse"), &ctx)
            .expect_err("hardware action must require hardware.control");
        assert!(matches!(
            err_hw,
            LuauError::CapabilityDenied {
                capability: "hardware.control",
                ..
            }
        ));

        let err_shell = plugin
            .trigger(&KeyChord::parse("Mod+Shift+B").expect("parse"), &ctx)
            .expect_err("toggle_bar must require shell.control");
        assert!(matches!(
            err_shell,
            LuauError::CapabilityDenied {
                capability: "shell.control",
                ..
            }
        ));

        let err_session = plugin
            .trigger(&KeyChord::parse("Mod+Shift+P").expect("parse"), &ctx)
            .expect_err("open_power_menu must require session.control");
        assert!(matches!(
            err_session,
            LuauError::CapabilityDenied {
                capability: "session.control",
                ..
            }
        ));

        for chord_str in [
            "Mod+Ctrl+1",
            "Mod+Ctrl+2",
            "Mod+Ctrl+3",
            "Mod+Ctrl+4",
            "Mod+Ctrl+5",
        ] {
            let chord = KeyChord::parse(chord_str).expect("parse invalid arg chord");
            assert!(
                plugin.trigger(&chord, &ctx).is_err(),
                "{chord_str} must reject invalid argument"
            );
        }
    }

    #[test]
    fn modal_args_json_enforces_dag_node_budget_and_preserves_two_pow_63_float() {
        let ctx = sample_ctx();
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            tmp.path().join("manifest.toml"),
            r#"
id = "test.modal_args_bounds"
name = "Modal Args Bounds"
version = "0.1.0"
kind = "workflow"
entry = "init.luau"
capabilities = ["shell.control"]
"#,
        )
        .expect("write manifest");
        std::fs::write(
            tmp.path().join("init.luau"),
            r#"
local M = {}
function M.setup(kylver)
    kylver.bind("Mod+Ctrl+1", function(_ctx)
        -- Shared-reference DAG of depth 7 (within depth limit 8) with 2^8 = 256 leaf tables
        -- and 6 entries per leaf = 1536+ nodes, exceeding MAX_MODAL_ARGS_NODES (1024).
        local t: any = { a = 1, b = 2, c = 3, d = 4, e = 5, f = 6 }
        for _ = 1, 7 do
            t = { l = t, r = t }
        end
        return { kylver.action.open_shell_modal("menu.confirm", t) }
    end)
    kylver.bind("Mod+Ctrl+2", function(_ctx)
        local wide: { [string]: number } = {}
        for i = 1, 2000 do
            wide["k" .. tostring(i)] = i
        end
        return { kylver.action.open_shell_modal("menu.confirm", wide) }
    end)
    kylver.bind("Mod+Ctrl+3", function(_ctx)
        return { kylver.action.open_shell_modal("menu.confirm", { big = 2 ^ 63, neg = -(2 ^ 63) }) }
    end)
end
return M
"#,
        )
        .expect("write init.luau");

        let plugin = LuauWorkflowPlugin::load_dir(tmp.path()).expect("load modal args test plugin");

        let dag_err = plugin
            .trigger(&KeyChord::parse("Mod+Ctrl+1").expect("parse"), &ctx)
            .expect_err("shared-reference DAG exceeding node budget must fail fast");
        assert!(
            dag_err.to_string().contains("budget"),
            "unexpected DAG error: {dag_err}"
        );

        let wide_err = plugin
            .trigger(&KeyChord::parse("Mod+Ctrl+2").expect("parse"), &ctx)
            .expect_err("wide flat table exceeding node budget must fail fast");
        assert!(
            wide_err.to_string().contains("budget"),
            "unexpected wide table error: {wide_err}"
        );

        let big_actions = plugin
            .trigger(&KeyChord::parse("Mod+Ctrl+3").expect("parse"), &ctx)
            .expect("trigger 2^63 args")
            .expect("action list");
        let Some(Action::OpenShellModal {
            modal_id,
            args_json: Some(json_str),
        }) = big_actions.first()
        else {
            panic!("expected OpenShellModal with args_json, got {big_actions:?}");
        };
        assert_eq!(modal_id, "menu.confirm");
        let parsed: serde_json::Value =
            serde_json::from_str(json_str).expect("parse encoded modal args JSON");
        assert_eq!(
            parsed["big"].as_f64(),
            Some(9_223_372_036_854_775_808.0_f64),
            "2^63 must remain exact float 2^63, NOT saturate to i64::MAX (json={json_str})"
        );
        assert_ne!(
            parsed["big"].as_i64(),
            Some(i64::MAX),
            "2^63 must NOT saturate to i64::MAX"
        );
        assert_eq!(parsed["neg"].as_i64(), Some(i64::MIN));
    }
}
