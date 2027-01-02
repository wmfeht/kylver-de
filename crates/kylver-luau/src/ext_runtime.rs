// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use mlua::{Function, Lua, LuaSerdeExt, MultiValue, Table, Value, VmState};
use serde::{Deserialize, Serialize};

use crate::{
    error::LuauError,
    ext_api::{
        ExtensionBindings, IPC_HANDLERS_KEY, LocalTimerQueue, TOPIC_HANDLERS_KEY, merge_config,
        register_shell_module_with_runtime, to_lua_value,
    },
    ext_manifest::{ExtensionKind, ExtensionManifest, ManifestSource, ModalSpec},
    host_bridge::HostBridge,
    view_node::{ViewNode, register_ui_module},
};

const MODULE_KEY: &str = "__kylver_ext_module";
const STATE_KEY: &str = "__kylver_ext_state";

mod callbacks;
mod events;
mod init;
mod interrupt;
mod isolation;
mod modal;
mod render;
mod require;
#[cfg(test)]
mod tests;

pub(crate) use interrupt::*;
pub use isolation::{
    BarRenderOutcome, DEFAULT_BAR_RENDER_WAIT, DEFAULT_WIDGET_STALE_TIMEOUT, ExtensionHandle,
    InFlightGuard,
};

type CallResult<T> = Result<T, (bool, String, String)>;

pub const DEFAULT_INTERRUPT_BUDGET: Duration = Duration::from_millis(50);

pub const DEFAULT_WALL_BUDGET: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorCtx {
    pub monitor_name: String,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub bar_position: String,
    pub bar_thickness: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_bar_span: Option<f32>,
    pub font_scale: f32,
    pub vertical: bool,
    pub panel_open: bool,
    pub fullscreen: bool,
    pub reduce_motion: bool,
}

impl Default for MonitorCtx {
    fn default() -> Self {
        Self {
            monitor_name: "primary".to_owned(),
            width: 1920,
            height: 1080,
            scale: 1.0,
            bar_position: "top".to_owned(),
            bar_thickness: 28.0,
            available_bar_span: None,
            font_scale: 1.0,
            vertical: false,
            panel_open: false,
            fullscreen: false,
            reduce_motion: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelCtx {
    pub monitor_name: String,
    #[serde(default)]
    pub panel_id: Option<String>,
    pub width: f32,
    pub max_height: f32,
    pub font_scale: f32,
    pub reduce_motion: bool,
}

impl Default for PanelCtx {
    fn default() -> Self {
        Self {
            monitor_name: "primary".to_owned(),
            panel_id: None,
            width: 380.0,
            max_height: 680.0,
            font_scale: 1.0,
            reduce_motion: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverlayCtx {
    pub monitor_name: String,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub font_scale: f32,
    pub reduce_motion: bool,
}

impl Default for OverlayCtx {
    fn default() -> Self {
        let monitor = MonitorCtx::default();
        Self {
            monitor_name: monitor.monitor_name,
            width: monitor.width,
            height: monitor.height,
            scale: monitor.scale,
            font_scale: monitor.font_scale,
            reduce_motion: monitor.reduce_motion,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModalCtx {
    pub monitor_name: String,
    pub monitor_width: u32,
    pub monitor_height: u32,
    pub scale: f64,
    pub font_scale: f32,
    pub corner_radius: f32,
    #[serde(default = "ModalCtx::default_card_border_width")]
    pub card_border_width: f32,
    pub reduce_motion: bool,
    pub is_light: bool,
    #[serde(default = "ModalCtx::default_emoji_font")]
    pub emoji_font: bool,
    #[serde(default)]
    pub caps_lock: bool,
    #[serde(default)]
    pub lid_closed: bool,
    #[serde(default)]
    pub xkb_layout: String,
    pub open_generation: u64,
    #[serde(default)]
    pub args: serde_json::Value,
}

impl ModalCtx {
    const fn default_emoji_font() -> bool {
        true
    }

    const fn default_card_border_width() -> f32 {
        1.0
    }
}

impl Default for ModalCtx {
    fn default() -> Self {
        Self {
            monitor_name: "primary".to_owned(),
            monitor_width: 1920,
            monitor_height: 1080,
            scale: 1.0,
            font_scale: 1.0,
            corner_radius: 12.0,
            card_border_width: Self::default_card_border_width(),
            reduce_motion: false,
            is_light: false,
            emoji_font: Self::default_emoji_font(),
            caps_lock: false,
            lid_closed: false,
            xkb_layout: String::new(),
            open_generation: 0,
            args: serde_json::Value::Null,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModalOpenOutcome {
    #[serde(default)]
    pub cancel: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ExtensionStatus {
    Active,
    Disabled,
    Error { message: String, traceback: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionDiagnostics {
    pub bar_renders: u64,
    pub bar_cache_hits: u64,
    pub panel_renders: u64,
    pub hud_renders: u64,
    #[serde(default)]
    pub modal_renders: u64,
    pub last_render_us: u64,
    pub reloads: u64,
    pub errors: u64,
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub timeouts: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionSummary {
    pub id: String,
    pub manifest: ExtensionManifest,
    pub source: ManifestSource,
    pub dir: PathBuf,
    pub status: ExtensionStatus,
    pub diagnostics: ExtensionDiagnostics,
}

struct CachedBarRender {
    ctx: MonitorCtx,
    node: Option<ViewNode>,
}

struct ExtensionInstance {
    manifest: ExtensionManifest,
    source: ManifestSource,
    dir: PathBuf,
    lua: Option<Lua>,
    bindings: Arc<Mutex<ExtensionBindings>>,
    interrupt_budget: Arc<InterruptBudget>,
    status: ExtensionStatus,
    diagnostics: ExtensionDiagnostics,
    bar_cache: HashMap<String, CachedBarRender>,
    last_panel_open: HashMap<String, bool>,
    dirty: bool,
}

impl ExtensionInstance {
    fn disabled(
        manifest: ExtensionManifest,
        source: ManifestSource,
        dir: PathBuf,
        diagnostics: ExtensionDiagnostics,
    ) -> Self {
        Self {
            manifest,
            source,
            dir,
            lua: None,
            bindings: Arc::new(Mutex::new(ExtensionBindings::default())),
            interrupt_budget: InterruptBudget::new(),
            status: ExtensionStatus::Disabled,
            diagnostics,
            bar_cache: HashMap::new(),
            last_panel_open: HashMap::new(),
            dirty: true,
        }
    }
}

struct ManagedExtension {
    handle: ExtensionHandle,
    status: ExtensionStatus,
    diagnostics: ExtensionDiagnostics,
}

impl ManagedExtension {
    fn new(handle: ExtensionHandle) -> Self {
        let status = handle.status();
        let diagnostics = handle.diagnostics();
        Self {
            handle,
            status,
            diagnostics,
        }
    }

    fn sync_from_handle(&mut self) {
        self.status = self.handle.status();
        self.diagnostics = self.handle.diagnostics();
    }
}

pub struct ExtensionManager {
    host: Arc<dyn HostBridge>,
    bundled_dir: Option<PathBuf>,
    user_dir: Option<PathBuf>,
    interrupt_budget: Duration,
    wall_budget: Duration,
    extensions: BTreeMap<String, ManagedExtension>,
    disabled: BTreeSet<String>,
    local_timers: Arc<Mutex<LocalTimerQueue>>,
    state_revision: u64,
}

impl ExtensionManager {
    #[must_use]
    pub fn new(host: Arc<dyn HostBridge>) -> Self {
        Self::with_dirs(host, None, None)
    }

    #[must_use]
    pub fn with_dirs(
        host: Arc<dyn HostBridge>,
        bundled_dir: Option<PathBuf>,
        user_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            host,
            bundled_dir,
            user_dir,
            interrupt_budget: DEFAULT_INTERRUPT_BUDGET,
            wall_budget: DEFAULT_WALL_BUDGET,
            extensions: BTreeMap::new(),
            disabled: BTreeSet::new(),
            local_timers: Arc::new(Mutex::new(LocalTimerQueue::default())),
            state_revision: 1,
        }
    }

    #[must_use]
    pub const fn state_revision(&self) -> u64 {
        self.state_revision
    }

    #[must_use]
    pub fn panel_owner_ids(&self) -> BTreeSet<String> {
        self.extensions
            .values()
            .filter(|ext| ext.handle.has_kind(ExtensionKind::Panel))
            .map(|ext| ext.handle.id().to_owned())
            .collect()
    }

    #[must_use]
    pub fn extension_handle(&self, ext_id: &str) -> Option<ExtensionHandle> {
        self.extensions.get(ext_id).map(|ext| ext.handle.clone())
    }

    #[must_use]
    pub fn extension_handles(&self) -> Vec<ExtensionHandle> {
        self.extensions
            .values()
            .map(|ext| ext.handle.clone())
            .collect()
    }

    fn bump_state_revision(&mut self) {
        self.state_revision = self.state_revision.wrapping_add(1);
    }

    #[must_use]
    pub fn with_interrupt_budget(mut self, budget: Duration) -> Self {
        self.interrupt_budget = budget;
        self
    }

    #[must_use]
    pub fn with_wall_budget(mut self, budget: Duration) -> Self {
        self.wall_budget = budget;
        self
    }

    #[must_use]
    pub fn bundled_dir(&self) -> Option<&Path> {
        self.bundled_dir.as_deref()
    }

    #[must_use]
    pub fn user_dir(&self) -> Option<&Path> {
        self.user_dir.as_deref()
    }

    pub fn set_disabled_ids(&mut self, disabled: &BTreeSet<String>) {
        self.disabled = disabled
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect();
    }

    pub fn discover_and_load(&mut self) -> Vec<LuauError> {
        self.discover_candidates_and_load()
    }

    pub fn discover_and_load_with_disabled(
        &mut self,
        disabled: &BTreeSet<String>,
    ) -> Vec<LuauError> {
        self.set_disabled_ids(disabled);
        self.discover_candidates_and_load()
    }

    fn discover_candidates_and_load(&mut self) -> Vec<LuauError> {
        let mut candidates: BTreeMap<String, (PathBuf, ManifestSource)> = BTreeMap::new();
        let mut errors = Vec::new();

        for (dir_opt, source) in [
            (self.bundled_dir.clone(), ManifestSource::Bundled),
            (self.user_dir.clone(), ManifestSource::User),
        ] {
            let Some(root) = dir_opt else {
                continue;
            };
            collect_candidates(root, source, &mut candidates, &mut errors);
        }

        for (id, (ext_dir, source)) in candidates {
            if self.disabled.contains(&id) {
                if let Err(err) = self.register_disabled_extension_dir(&ext_dir, source) {
                    errors.push(err);
                }
                continue;
            }
            if let Err(err) = self.load_extension_dir(&ext_dir, source) {
                errors.push(err);
            }
        }

        errors
    }

    fn update_disabled_flag(&mut self, ext_id: &str, enabled: bool) {
        let normalized_id = ext_id.trim();
        if enabled {
            self.disabled.remove(normalized_id);
        } else if !normalized_id.is_empty() {
            self.disabled.insert(normalized_id.to_owned());
        }
    }

    fn register_disabled_extension_dir(
        &mut self,
        dir: &Path,
        source: ManifestSource,
    ) -> Result<String, LuauError> {
        let manifest_path = dir.join("manifest.toml");
        let manifest = ExtensionManifest::from_file(&manifest_path)?;
        self.validate_modal_command_uniqueness(&manifest)?;
        let ext_id = manifest.id.clone();

        let previous_reloads = self
            .extensions
            .get(&ext_id)
            .map_or(0, |old| old.diagnostics.reloads);
        if self.extensions.contains_key(&ext_id) {
            self.destroy_extension(&ext_id);
        }

        let instance = ExtensionInstance::disabled(
            manifest,
            source,
            dir.to_path_buf(),
            ExtensionDiagnostics {
                reloads: previous_reloads,
                ..ExtensionDiagnostics::default()
            },
        );
        let handle = ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
        self.extensions
            .insert(ext_id.clone(), ManagedExtension::new(handle));
        self.bump_state_revision();
        Ok(ext_id)
    }

    pub fn load_extension_dir(
        &mut self,
        dir: &Path,
        source: ManifestSource,
    ) -> Result<String, LuauError> {
        let manifest_path = dir.join("manifest.toml");
        let manifest = ExtensionManifest::from_file(&manifest_path)?;
        self.validate_modal_command_uniqueness(&manifest)?;
        let ext_id = manifest.id.clone();

        let previous_reloads = self
            .extensions
            .get(&ext_id)
            .map_or(0, |old| old.diagnostics.reloads);

        if self.extensions.contains_key(&ext_id) {
            self.destroy_extension(&ext_id);
        }

        let (mut instance, load_err) =
            self.instantiate_extension(manifest, source, dir.to_path_buf());
        instance.diagnostics.reloads = previous_reloads;

        let handle = ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
        self.extensions
            .insert(ext_id.clone(), ManagedExtension::new(handle));
        self.bump_state_revision();

        if let Some(err) = load_err {
            self.cancel_all_timers_for(&ext_id);
            Err(err)
        } else {
            Ok(ext_id)
        }
    }

    pub fn unload_extension(&mut self, ext_id: &str) -> bool {
        if !self.extensions.contains_key(ext_id) {
            return false;
        }
        self.destroy_extension(ext_id);
        self.extensions.remove(ext_id);
        self.bump_state_revision();
        true
    }

    pub fn reload_extension(&mut self, ext_id: &str) -> Result<(), LuauError> {
        let was_disabled = matches!(
            self.extensions.get(ext_id).map(|e| &e.status),
            Some(ExtensionStatus::Disabled)
        );
        let (target_dir, target_source) = self.resolve_extension_location(ext_id)?;

        self.destroy_extension(ext_id);

        let manifest_path = target_dir.join("manifest.toml");
        let manifest = match ExtensionManifest::from_file(&manifest_path)
            .and_then(|m| self.validate_modal_command_uniqueness(&m).map(|()| m))
        {
            Ok(m) => m,
            Err(err) => {
                self.record_reload_failure(ext_id, was_disabled, &err);
                return Err(err);
            }
        };

        let prev_reloads = self
            .extensions
            .get(ext_id)
            .map_or(0, |old| old.diagnostics.reloads);

        if was_disabled {
            let instance = ExtensionInstance::disabled(
                manifest,
                target_source,
                target_dir,
                ExtensionDiagnostics {
                    reloads: prev_reloads + 1,
                    ..ExtensionDiagnostics::default()
                },
            );
            let handle = ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
            self.extensions
                .insert(ext_id.to_owned(), ManagedExtension::new(handle));
            self.bump_state_revision();
            return Ok(());
        }

        let (mut instance, reload_err) =
            self.instantiate_extension(manifest, target_source, target_dir);
        instance.diagnostics.reloads = prev_reloads + 1;

        let handle = ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
        self.extensions
            .insert(ext_id.to_owned(), ManagedExtension::new(handle));
        self.bump_state_revision();

        if let Some(err) = reload_err {
            self.cancel_all_timers_for(ext_id);
            Err(err)
        } else {
            Ok(())
        }
    }

    fn record_reload_failure(&mut self, ext_id: &str, was_disabled: bool, err: &LuauError) {
        if let Some(existing) = self.extensions.get_mut(ext_id) {
            if let Ok(mut inst) = existing.handle.instance_arc().try_lock() {
                inst.lua = None;
                if !was_disabled {
                    inst.status = ExtensionStatus::Error {
                        message: err.to_string(),
                        traceback: String::new(),
                    };
                }
                inst.diagnostics.errors += 1;
                inst.diagnostics.last_error = Some(err.to_string());
                inst.dirty = true;
                inst.bar_cache.clear();
                inst.last_panel_open.clear();
                existing.handle.lock_health().sync_from(&inst);
            } else {
                let mut health = existing.handle.lock_health();
                if !was_disabled {
                    health.status = ExtensionStatus::Error {
                        message: err.to_string(),
                        traceback: String::new(),
                    };
                }
                health.diagnostics.errors = health.diagnostics.errors.saturating_add(1);
                health.diagnostics.last_error = Some(err.to_string());
            }
            existing.sync_from_handle();
        }
        self.bump_state_revision();
    }

    pub fn reload_all(&mut self) -> Vec<LuauError> {
        let ids: Vec<String> = self.extensions.keys().cloned().collect();
        let mut errors = Vec::new();
        for id in ids {
            if let Err(err) = self.reload_extension(&id) {
                errors.push(err);
            }
        }
        errors
    }

    pub fn set_enabled(&mut self, ext_id: &str, enabled: bool) -> Result<(), LuauError> {
        let current_disabled = {
            let ext = self
                .extensions
                .get(ext_id)
                .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;
            matches!(ext.status, ExtensionStatus::Disabled)
        };
        self.update_disabled_flag(ext_id, enabled);

        if enabled {
            if current_disabled {
                let (manifest, source, dir, prev_reloads) = {
                    let ext = self
                        .extensions
                        .get(ext_id)
                        .ok_or_else(|| LuauError::ExtensionNotFound(ext_id.to_owned()))?;
                    (
                        ext.handle.manifest().clone(),
                        ext.handle.source(),
                        ext.handle.dir().to_path_buf(),
                        ext.handle.diagnostics().reloads,
                    )
                };
                let (mut instance, init_err) = self.instantiate_extension(manifest, source, dir);
                instance.diagnostics.reloads = prev_reloads;
                let handle =
                    ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
                self.extensions
                    .insert(ext_id.to_owned(), ManagedExtension::new(handle));
                self.bump_state_revision();
                if let Some(err) = init_err {
                    self.cancel_all_timers_for(ext_id);
                    return Err(err);
                }
            }
        } else {
            if !current_disabled {
                self.destroy_extension(ext_id);
            } else {
                self.cancel_all_timers_for(ext_id);
            }
            if let Some(ext) = self.extensions.get(ext_id) {
                let instance = ExtensionInstance::disabled(
                    ext.handle.manifest().clone(),
                    ext.handle.source(),
                    ext.handle.dir().to_path_buf(),
                    ext.handle.diagnostics(),
                );
                let handle =
                    ExtensionHandle::new(instance, self.interrupt_budget, self.wall_budget);
                self.extensions
                    .insert(ext_id.to_owned(), ManagedExtension::new(handle));
            }
            self.bump_state_revision();
        }
        Ok(())
    }

    pub fn invalidate_render_cache(&mut self, ext_id: &str) {
        self.invalidate_bar_cache(ext_id);
    }

    pub fn invalidate_bar_cache(&mut self, ext_id: &str) {
        if let Some(ext) = self.extensions.get_mut(ext_id) {
            ext.handle.mark_dirty_nonblocking();
            ext.sync_from_handle();
            self.bump_state_revision();
        }
    }

    pub fn invalidate_all_bar_caches(&mut self) {
        for ext in self.extensions.values_mut() {
            ext.handle.mark_dirty_nonblocking();
            ext.sync_from_handle();
        }
        self.bump_state_revision();
    }

    #[must_use]
    pub fn list_extensions(&self) -> Vec<ExtensionSummary> {
        self.extensions
            .values()
            .map(|ext| ext.handle.summary())
            .collect()
    }

    #[must_use]
    pub fn extension_status(&self, ext_id: &str) -> Option<&ExtensionStatus> {
        self.extensions.get(ext_id).map(|e| &e.status)
    }

    #[must_use]
    pub fn extension_status_live(&self, ext_id: &str) -> Option<ExtensionStatus> {
        self.extensions.get(ext_id).map(|e| e.handle.status())
    }

    #[must_use]
    pub fn extension_manifest(&self, ext_id: &str) -> Option<&ExtensionManifest> {
        self.extensions.get(ext_id).map(|e| e.handle.manifest())
    }

    #[must_use]
    pub fn diagnostics(&self, ext_id: &str) -> Option<&ExtensionDiagnostics> {
        self.extensions.get(ext_id).map(|e| &e.diagnostics)
    }

    #[must_use]
    pub fn extension_diagnostics(&self, ext_id: &str) -> Option<&ExtensionDiagnostics> {
        self.diagnostics(ext_id)
    }

    #[must_use]
    pub fn diagnostics_live(&self, ext_id: &str) -> Option<ExtensionDiagnostics> {
        self.extensions.get(ext_id).map(|e| e.handle.diagnostics())
    }

    #[must_use]
    pub fn extension_source(&self, ext_id: &str) -> Option<ManifestSource> {
        self.extensions.get(ext_id).map(|e| e.handle.source())
    }

    #[must_use]
    pub fn extension_id_for_path(&self, path: &Path) -> Option<String> {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        for (id, ext) in &self.extensions {
            let ext_dir = ext.handle.dir();
            let ext_root = std::fs::canonicalize(ext_dir).unwrap_or_else(|_| ext_dir.to_path_buf());
            if canonical.starts_with(&ext_root) {
                return Some(id.clone());
            }
        }
        None
    }

    fn cancel_all_timers_for(&self, ext_id: &str) {
        let _ = self.host.timer_cancel_all(ext_id);
        let mut queue = self
            .local_timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.cancel_all(ext_id);
    }

    fn destroy_extension(&mut self, ext_id: &str) {
        let budget = self.interrupt_budget;
        let wall_budget = self.wall_budget;
        if let Some(ext) = self.extensions.get(ext_id) {
            // Never block teardown/reload on an extension VM currently stalled in a worker.
            if let Ok(mut inst) = ext.handle.instance_arc().try_lock()
                && let Some(lua) = inst.lua.as_ref()
            {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let module: Table = lua.named_registry_value(MODULE_KEY)?;
                    let state: Value = lua.named_registry_value(STATE_KEY)?;
                    if let Some(destroy_fn) = module.get::<Option<Function>>("destroy")? {
                        let _guard =
                            InterruptGuard::new(lua, &inst.interrupt_budget, budget, wall_budget);
                        destroy_fn.call::<()>(state)?;
                    }
                    Ok::<(), mlua::Error>(())
                }));
                match res {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(extension = %ext_id, "error during destroy(): {err}");
                    }
                    Err(payload) => {
                        tracing::error!(
                            extension = %ext_id,
                            panic = %panic_message(payload.as_ref()),
                            "isolated panic during extension destroy()"
                        );
                    }
                }
                inst.lua = None;
            }
        }
        self.cancel_all_timers_for(ext_id);
    }

    fn resolve_extension_location(
        &self,
        ext_id: &str,
    ) -> Result<(PathBuf, ManifestSource), LuauError> {
        // Check user_dir first so newly added user overrides take precedence on reload.
        if let Some(user_root) = &self.user_dir
            && let Some(dir) = find_extension_dir_by_id(user_root, ext_id)
        {
            return Ok((dir, ManifestSource::User));
        }
        if let Some(bundled_root) = &self.bundled_dir
            && let Some(dir) = find_extension_dir_by_id(bundled_root, ext_id)
        {
            return Ok((dir, ManifestSource::Bundled));
        }
        if let Some(existing) = self.extensions.get(ext_id) {
            return Ok((
                existing.handle.dir().to_path_buf(),
                existing.handle.source(),
            ));
        }
        Err(LuauError::ExtensionNotFound(ext_id.to_owned()))
    }
}

pub(super) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

fn record_extension_error(ext: &mut ExtensionInstance, message: &str, traceback: &str) {
    tracing::error!(
        extension = %ext.manifest.id,
        error = %message,
        traceback = %traceback,
        "Luau extension runtime error"
    );
    ext.status = ExtensionStatus::Error {
        message: message.to_owned(),
        traceback: traceback.to_owned(),
    };
    ext.diagnostics.errors += 1;
    ext.diagnostics.last_error = Some(message.to_owned());
    ext.bar_cache.clear();
    ext.last_panel_open.clear();
    ext.dirty = true;
}

fn split_lua_error(err: &mlua::Error, timed_out: bool) -> (bool, String, String) {
    match err {
        mlua::Error::CallbackError { traceback, cause } => {
            (timed_out, cause.to_string(), traceback.clone())
        }
        other => (timed_out, other.to_string(), String::new()),
    }
}

fn drop_timeout((_, message, traceback): (bool, String, String)) -> (String, String) {
    (message, traceback)
}

fn find_extension_dir_by_id(root: &Path, ext_id: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("manifest.toml");
        if let Ok(manifest) = ExtensionManifest::from_file(&manifest_path)
            && manifest.id == ext_id
        {
            return Some(dir);
        }
    }
    None
}

fn collect_candidates(
    root: PathBuf,
    source: ManifestSource,
    candidates: &mut BTreeMap<String, (PathBuf, ManifestSource)>,
    errors: &mut Vec<LuauError>,
) {
    if !root.is_dir() {
        return;
    }
    let entries = match std::fs::read_dir(&root) {
        Ok(e) => e,
        Err(io_err) => {
            errors.push(LuauError::Io {
                path: root,
                source: io_err,
            });
            return;
        }
    };

    let mut subdirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    subdirs.sort();

    for ext_dir in subdirs {
        collect_candidate_manifest(ext_dir, source, candidates, errors);
    }
}

fn collect_candidate_manifest(
    ext_dir: PathBuf,
    source: ManifestSource,
    candidates: &mut BTreeMap<String, (PathBuf, ManifestSource)>,
    errors: &mut Vec<LuauError>,
) {
    let manifest_path = ext_dir.join("manifest.toml");
    if !manifest_path.is_file() {
        return;
    }
    match ExtensionManifest::from_file(&manifest_path) {
        Ok(manifest) if manifest.has_kind(ExtensionKind::Desktop) => {}
        Ok(manifest) => {
            candidates.insert(manifest.id, (ext_dir, source));
        }
        Err(err) => {
            tracing::error!(
                path = %manifest_path.display(),
                "failed to parse extension manifest: {err}"
            );
            errors.push(err);
        }
    }
}
