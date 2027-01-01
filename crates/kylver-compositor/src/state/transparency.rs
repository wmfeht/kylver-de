// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
    time::SystemTime,
};

use kylver_core::{
    WindowId,
    rules::{
        EffectiveWindowTransparency, MAX_TRANSPARENCY_BLUR_PX, NativeTransparencySource,
        OPACITY_SYNC_PLUGIN_SPECS, TransparencyContext, WindowRuleInput,
        resolve_effective_transparency, resolve_transparency,
    },
};
use kylver_protocol::{
    ipc::{SyncTargetMode, SyncTargetState},
    shm_ring::PanelGlassSpec,
};
#[cfg(not(test))]
use kylver_tokens::XdgEnv;
use kylver_tokens::rules::{TransparencyRuleSection, WindowRule};
use serde::Deserialize;
use smithay::{
    reexports::wayland_server::Resource,
    wayland::compositor::{TraversalAction, with_surface_tree_downward},
};

use crate::xwayland::ManagedWindow;

use super::KylverState;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MinimalSyncConfig {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default)]
    targets: BTreeMap<String, MinimalSyncTargetConfig>,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MinimalSyncTargetConfig {
    #[serde(default)]
    mode: Option<SyncTargetMode>,
    #[serde(default)]
    settings: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MinimalSyncLedger {
    #[serde(default)]
    targets: BTreeMap<String, MinimalSyncLedgerEntry>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MinimalSyncLedgerEntry {
    #[serde(default)]
    last_status: SyncTargetState,
    #[serde(default)]
    owned_files: HashMap<String, serde_json::Value>,
}

#[must_use]
pub fn parse_active_opacity_sync_plugins(
    sync_toml: Option<&str>,
    sync_state_json: Option<&str>,
) -> Vec<String> {
    let config: MinimalSyncConfig = sync_toml
        .and_then(|raw| toml::from_str(raw).ok())
        .unwrap_or(MinimalSyncConfig {
            enabled: true,
            targets: BTreeMap::new(),
        });
    if !config.enabled {
        return Vec::new();
    }
    let Some(ledger_raw) = sync_state_json else {
        return Vec::new();
    };
    let Ok(ledger) = serde_json::from_str::<MinimalSyncLedger>(ledger_raw) else {
        return Vec::new();
    };

    let mut active = Vec::new();
    for &(plugin_id, setting_key, default_enabled) in OPACITY_SYNC_PLUGIN_SPECS {
        let target_cfg = config.targets.get(plugin_id);
        if target_cfg.and_then(|c| c.mode) == Some(SyncTargetMode::Disabled) {
            continue;
        }
        let Some(entry) = ledger.targets.get(plugin_id) else {
            continue;
        };
        if entry.last_status != SyncTargetState::Ok || entry.owned_files.is_empty() {
            continue;
        }
        let setting_on = target_cfg
            .and_then(|c| c.settings.get(setting_key))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(default_enabled);
        if setting_on {
            active.push(plugin_id.to_owned());
        }
    }
    active
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl FileStamp {
    fn from_path(path: Option<&PathBuf>) -> Option<Self> {
        let meta = fs::metadata(path?).ok()?;
        Some(Self {
            modified: meta.modified().ok(),
            len: meta.len(),
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct ActiveSyncOpacityCache {
    config_path: Option<PathBuf>,
    ledger_path: Option<PathBuf>,
    last_stamps: (Option<FileStamp>, Option<FileStamp>),
    active_plugins: Vec<String>,
    explicit_override: bool,
}

impl ActiveSyncOpacityCache {
    #[cfg(not(test))]
    #[must_use]
    pub(crate) fn load_default() -> Self {
        let xdg = XdgEnv::from_env();
        let config_path = xdg.kylver_config_dir().map(|d| d.join("sync.toml"));
        let ledger_path = xdg.kylver_state_dir().map(|d| d.join("sync-state.json"));
        let mut cache = Self {
            config_path,
            ledger_path,
            last_stamps: (None, None),
            active_plugins: Vec::new(),
            explicit_override: false,
        };
        cache.refresh_from_disk();
        cache
    }

    pub(crate) fn set_override(&mut self, plugins: Vec<String>) {
        self.active_plugins = plugins;
        self.explicit_override = true;
    }

    pub(crate) fn refresh_if_changed(&mut self) -> bool {
        if self.explicit_override {
            return false;
        }
        let stamps = (
            FileStamp::from_path(self.config_path.as_ref()),
            FileStamp::from_path(self.ledger_path.as_ref()),
        );
        if stamps == self.last_stamps {
            return false;
        }
        self.last_stamps = stamps;
        let sync_toml = self
            .config_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok());
        let ledger_json = self
            .ledger_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok());
        let next = parse_active_opacity_sync_plugins(sync_toml.as_deref(), ledger_json.as_deref());
        let changed = next != self.active_plugins;
        self.active_plugins = next;
        changed
    }

    #[cfg(not(test))]
    fn refresh_from_disk(&mut self) {
        self.last_stamps = (
            FileStamp::from_path(self.config_path.as_ref()),
            FileStamp::from_path(self.ledger_path.as_ref()),
        );
        let sync_toml = self
            .config_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok());
        let ledger_json = self
            .ledger_path
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok());
        self.active_plugins =
            parse_active_opacity_sync_plugins(sync_toml.as_deref(), ledger_json.as_deref());
    }

    #[must_use]
    pub(crate) fn plugins(&self) -> &[String] {
        &self.active_plugins
    }
}

impl KylverState {
    pub fn set_active_opacity_sync_plugins(&mut self, plugins: impl IntoIterator<Item = String>) {
        self.sync_opacity_cache
            .set_override(plugins.into_iter().collect());
    }

    #[must_use]
    pub fn active_opacity_sync_plugins(&self) -> &[String] {
        self.sync_opacity_cache.plugins()
    }

    pub(super) fn refresh_sync_opacity_plugins_if_changed(&mut self) -> bool {
        self.sync_opacity_cache.refresh_if_changed()
    }

    #[must_use]
    pub fn is_window_rune_surface(&self, id: WindowId) -> bool {
        let Some(managed) = self.windows.get(&id) else {
            return false;
        };
        let Some(wl_surface) = managed.wl_surface() else {
            return false;
        };
        if self.rune_surfaces.surface(&wl_surface.id()).is_some() {
            return true;
        }
        wl_surface
            .client()
            .is_some_and(|client| self.shell.is_shell_client(&client))
    }

    #[must_use]
    pub fn transparency_rule_match_for_window(
        &self,
        id: WindowId,
    ) -> Option<(&WindowRule, &TransparencyRuleSection)> {
        let win = self.core.window(id)?;
        let (output_name, output_serial) = self
            .core
            .output_for_window(id)
            .and_then(|oid| self.outputs.get(oid))
            .map_or(("", ""), |out| {
                (out.info.name.as_str(), out.info.serial.as_str())
            });
        let signals = self.window_dialog_signals(id);
        let input = WindowRuleInput {
            app_id: win.app_id.as_str(),
            title: win.title.as_str(),
            tag: self.toplevel_tag.window_tag(id),
            output_name,
            output_serial,
            is_dialog: signals.is_dialog(),
            is_modal: signals.is_modal,
        };
        resolve_transparency(self.rules_store.rules(), input)
    }

    #[must_use]
    pub fn rune_surface_glass(&self, id: WindowId) -> Option<PanelGlassSpec> {
        let wl_surface = self.windows.get(&id)?.wl_surface()?;
        self.rune_surfaces
            .surface(&wl_surface.id())
            .map(|record| record.last_glass)
    }

    #[must_use]
    pub fn resolve_window_transparency(
        &self,
        id: WindowId,
        is_focused: bool,
        is_fullscreen: bool,
    ) -> EffectiveWindowTransparency {
        let Some(win) = self.core.window(id) else {
            return EffectiveWindowTransparency::OPAQUE;
        };
        if let Some((_, section)) = self.transparency_rule_match_for_window(id) {
            let theme = self.theme_store.snapshot();
            let trans = &theme.tokens.transparency;
            let blur_px = match section.blur {
                Some(true) => {
                    effective_blur_px(trans).max(client_backdrop_blur_px_from_tokens(trans))
                }
                _ => effective_blur_px(trans),
            };
            let ctx = TransparencyContext {
                is_focused,
                is_fullscreen,
                is_rune_surface: self.is_window_rune_surface(id),
                active_sync_plugins: self.sync_opacity_cache.plugins(),
                theme_surface_opacity: trans.effective_surface_opacity(),
                theme_unfocused_multiplier: trans.unfocused_multiplier,
                theme_backdrop_blur_px: blur_px,
            };
            return resolve_effective_transparency(Some(section), win.app_id.as_str(), &ctx);
        }
        let Some(glass) = self.rune_surface_glass(id) else {
            return EffectiveWindowTransparency::OPAQUE;
        };
        let theme = self.theme_store.snapshot();
        resolve_rune_glass_transparency(glass, &theme.tokens.transparency, is_fullscreen)
    }

    #[must_use]
    pub fn resolve_window_transparency_for_current_state(
        &self,
        id: WindowId,
    ) -> EffectiveWindowTransparency {
        let Some(win) = self.core.window(id) else {
            return EffectiveWindowTransparency::OPAQUE;
        };
        let is_focused = self.core.focused_window() == Some(id);
        self.resolve_window_transparency(id, is_focused, win.fullscreen)
    }

    #[must_use]
    pub fn client_backdrop_blur_px(&self) -> u32 {
        let theme = self.theme_store.snapshot();
        client_backdrop_blur_px_from_tokens(&theme.tokens.transparency)
    }

    #[must_use]
    pub fn window_compositor_blur_overrides_client(&self, id: WindowId) -> bool {
        if self
            .transparency_rule_match_for_window(id)
            .is_some_and(|(_, section)| section.blur.is_some())
        {
            return true;
        }
        let eff = self.resolve_window_transparency_for_current_state(id);
        eff.blur_enabled && eff.blur_px > 0
    }

    #[must_use]
    pub fn window_has_effective_client_blur(&self, id: WindowId) -> bool {
        if self.client_backdrop_blur_px() == 0 || self.window_compositor_blur_overrides_client(id) {
            return false;
        }
        let Some(wl_surface) = self.windows.get(&id).and_then(ManagedWindow::wl_surface) else {
            return false;
        };
        let root_id = wl_surface.id();
        let found = std::cell::Cell::new(false);
        with_surface_tree_downward(
            &wl_surface,
            (),
            |_, _, ()| {
                if found.get() {
                    TraversalAction::SkipChildren
                } else {
                    TraversalAction::DoChildren(())
                }
            },
            |surf, states, ()| {
                if found.get() {
                    return;
                }
                let is_root = surf.id() == root_id;
                if let Some(sz) =
                    super::surface_geometry::surface_local_logical_size(states, is_root, None)
                    && crate::background_effect::states_have_effective_blur_region(
                        states,
                        (sz.w, sz.h),
                    )
                {
                    found.set(true);
                }
            },
            |_, _, ()| !found.get(),
        );
        found.get()
    }

    #[must_use]
    pub fn window_root_alpha_multiplier(&self, id: WindowId) -> f32 {
        self.windows
            .get(&id)
            .and_then(ManagedWindow::wl_surface)
            .map_or(1.0, |wl| {
                crate::alpha_modifier::surface_alpha_multiplier(&wl)
            })
    }

    #[must_use]
    pub(crate) fn window_tree_has_non_opaque_client_alpha(&self, id: WindowId) -> bool {
        let Some(wl_surface) = self.windows.get(&id).and_then(ManagedWindow::wl_surface) else {
            return false;
        };
        let root_id = wl_surface.id();
        let found = std::cell::Cell::new(false);
        with_surface_tree_downward(
            &wl_surface,
            (),
            |_, _, ()| {
                if found.get() {
                    TraversalAction::SkipChildren
                } else {
                    TraversalAction::DoChildren(())
                }
            },
            |surf, states, ()| {
                if found.get() {
                    return;
                }
                let is_root = surf.id() == root_id;
                if super::surface_geometry::surface_local_logical_size(states, is_root, None)
                    .is_some()
                    && crate::alpha_modifier::states_has_non_opaque_alpha_modifier(states)
                {
                    found.set(true);
                }
            },
            |_, _, ()| !found.get(),
        );
        found.get()
    }

    #[must_use]
    pub fn window_has_non_opaque_client_alpha(&self, id: WindowId) -> bool {
        if self
            .resolve_window_transparency_for_current_state(id)
            .overrides_client_alpha_modifier()
        {
            return false;
        }
        self.window_tree_has_non_opaque_client_alpha(id)
    }
}

fn resolve_rune_glass_transparency(
    glass: PanelGlassSpec,
    trans: &kylver_tokens::TransparencyTokens,
    is_fullscreen: bool,
) -> EffectiveWindowTransparency {
    if is_fullscreen || glass.blur_px == 0 {
        return EffectiveWindowTransparency::OPAQUE;
    }
    if !trans.is_enabled() || !trans.frosted_glass {
        return EffectiveWindowTransparency::OPAQUE;
    }
    EffectiveWindowTransparency {
        ruled: false,
        opacity_multiplier: 1.0,
        blur_enabled: true,
        blur_px: glass.blur_px.min(MAX_TRANSPARENCY_BLUR_PX),
        native_source: NativeTransparencySource::RuneSurface,
        fullscreen_exempted: false,
    }
}

fn client_backdrop_blur_px_from_tokens(trans: &kylver_tokens::TransparencyTokens) -> u32 {
    // Bundled opaque presets (including the default `everfjord` theme) set
    // `enabled = Some(false)` to keep shell chrome opaque while leaving
    // `frosted_glass` and `backdrop_blur` configured; client-requested blur
    // should remain available unless `frosted_glass` or `backdrop_blur` disables it.
    if !trans.frosted_glass {
        return 0;
    }
    if trans.backdrop_blur.is_finite() && trans.backdrop_blur > 0.0 {
        trans.backdrop_blur.round().clamp(1.0, 64.0) as u32
    } else {
        0
    }
}

fn effective_blur_px(trans: &kylver_tokens::TransparencyTokens) -> u32 {
    if !trans.is_enabled() {
        return 0;
    }
    if trans.backdrop_blur.is_finite() && trans.backdrop_blur > 0.0 {
        trans.backdrop_blur.round().clamp(1.0, 64.0) as u32
    } else {
        0
    }
}
