// SPDX-License-Identifier: MIT

//! Theme presets, decoration packs, wallpapers, roundness, workspace layouts, and workflow
//! reloading on [`KylverState`].

use std::{collections::BTreeMap, path::Path, sync::Arc};

use kylver_core::{Action, OutputId, WindowId, WorkspaceKey, monitor_selector_specificity};
use kylver_luau::{OutputWorkspaceLayoutConfig, WorkspaceLayoutConfig};
use kylver_tokens::{
    MonitorIdentity, MonitorKey, MonitorSelector, ThemeOverride, ThemeSnapshot, WallpaperEntry,
    WallpaperFit, discover_wallpapers_in_dirs, is_supported_wallpaper_path,
};
use tracing::{debug, info, warn};

use super::{KylverState, managed_window_metadata};

// The display name can differ from the slug used for per-theme shell preferences.
fn shell_theme_payload(snap: &ThemeSnapshot) -> String {
    #[derive(serde::Serialize)]
    struct Payload<'a> {
        preset: &'a str,
        #[serde(flatten)]
        tokens: &'a kylver_tokens::SemanticTokens,
    }
    toml::to_string_pretty(&Payload {
        preset: &snap.active_preset,
        tokens: &snap.tokens,
    })
    .unwrap_or_default()
}

impl KylverState {
    fn broadcast_theme_snapshot(&mut self, snap: &ThemeSnapshot) {
        let payload = shell_theme_payload(snap);
        self.shell.broadcast_theme_changed(&payload);
        self.push_shell_state_snapshot();
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    pub(super) fn apply_reloaded_theme_snapshot(&mut self, snap: &ThemeSnapshot) {
        self.sync_motion_config();
        self.sync_window_gaps_from_theme();
        self.decoration_registry
            .sync_from_theme(&snap.tokens.decoration);
        self.broadcast_theme_snapshot(snap);
    }

    /// Serializes the active `kylver_tokens::SemanticTokens` snapshot to TOML for
    /// `kylver_shell_manager_v1.theme_changed`.
    #[must_use]
    pub fn theme_toml_payload(&self) -> String {
        shell_theme_payload(&self.theme_store.snapshot())
    }

    /// Synchronizes motion tokens (such as `motion.workspace_slide_gap`) from the active theme
    /// snapshot into [`Self::reconciler`]'s `SpringConfig`.
    pub fn sync_motion_config(&mut self) {
        let gap = self
            .theme_store
            .snapshot()
            .tokens
            .motion
            .workspace_slide_gap;
        let mut cfg = self.reconciler.config();
        if (cfg.workspace_slide_gap - gap).abs() > f32::EPSILON {
            cfg.workspace_slide_gap = gap;
            self.reconciler.set_config(cfg);
        }
    }

    /// Synchronizes tiled window spacing (`space.inner_gap`, `space.outer_gap`) from the active
    /// theme snapshot into [`Self::core`], re-laying out active workspaces live when changed.
    pub fn sync_window_gaps_from_theme(&mut self) {
        let space = self.theme_store.snapshot().tokens.space;
        let inner_gap = space.inner_gap_px();
        let outer_gap = space.outer_gap_px();
        if self.core.inner_gap() != inner_gap || self.core.outer_gap() != outer_gap {
            self.dispatch(Action::SetWindowGaps {
                inner_gap,
                outer_gap,
            });
        }
    }

    /// Reloads layered system/user theme TOML files and broadcasts `theme_changed` +
    /// `state_snapshot` to any connected `kylver-shell`.
    pub fn reload_theme(&mut self) -> Arc<ThemeSnapshot> {
        let snap = self.theme_store.reload();
        self.apply_reloaded_theme_snapshot(&snap);
        snap
    }

    fn persist_theme_preset(&self, slug: &str) -> bool {
        if self.theme_store.user_path().is_none() {
            return false;
        }
        match self.theme_store.persist_user_preset(slug) {
            Ok(()) => {
                if let Some(watcher) = &self.theme_watcher {
                    watcher.drain();
                }
                true
            }
            Err(err) => {
                warn!(
                    preset = %slug,
                    error = %err,
                    "failed to persist theme preset to theme.toml; applying in memory"
                );
                false
            }
        }
    }

    /// Switches the active theme to a recognized custom theme (`~/.config/kylver/themes/*.toml`)
    /// or bundled preset (e.g. `"everforest"`, `"nord"`, `"tokyo-night"`), persists `preset` into
    /// the configured user `theme.toml`, and broadcasts `theme_changed` + `state_snapshot`.
    ///
    /// # Errors
    /// Returns an error string if `name` does not match any custom or built-in theme.
    pub fn set_theme_preset(&mut self, name: &str) -> Result<Arc<ThemeSnapshot>, String> {
        let Some((slug, _)) = self.theme_store.resolve_theme(name) else {
            return Err(format!("unknown theme preset `{name}`"));
        };
        let snap = if self.persist_theme_preset(&slug) {
            self.theme_store.reload()
        } else {
            self.theme_store
                .set_theme(&slug)
                .map_err(|err| err.to_string())?
        };
        self.apply_reloaded_theme_snapshot(&snap);
        Ok(snap)
    }

    /// Switches the active `.luau` window decoration pack by ID or short alias (e.g. `"neon"` ->
    /// `"kylver.neon"`), persists `decoration` into user `theme.toml`, synchronizes the active
    /// theme token snapshot, and triggers a redraw.
    ///
    /// # Errors
    /// Returns an error message if no matching decoration pack exists or loading fails.
    pub fn set_decoration_pack(&mut self, requested: &str) -> Result<String, String> {
        let canonical = self
            .decoration_registry
            .set_active(requested)
            .map_err(|err| err.to_string())?;
        if let Err(err) = self.theme_store.persist_user_decoration(&canonical) {
            warn!(
                decoration = %canonical,
                error = %err,
                "failed to persist decoration pack to theme.toml; applying in memory"
            );
        } else if let Some(watcher) = &self.theme_watcher {
            watcher.drain();
        }
        let snap = self.theme_store.apply_override(&ThemeOverride {
            decoration: Some(canonical.clone()),
            ..ThemeOverride::default()
        });
        self.broadcast_theme_snapshot(&snap);
        Ok(canonical)
    }

    /// Rescans and reloads all `.luau` window decoration packs from disk.
    pub fn reload_decorations(&mut self) {
        self.decoration_registry.rescan_and_reload();
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    /// Lists discovered Kylver wallpapers for the active theme and global wallpaper folders.
    #[must_use]
    pub fn list_wallpapers(&self, include_all_themes: bool) -> Vec<WallpaperEntry> {
        let active_theme = self.theme_store.snapshot().active_preset.clone();
        discover_wallpapers_in_dirs(
            self.theme_store.wallpaper_dirs(),
            Some(&active_theme),
            include_all_themes,
        )
    }

    fn persist_wallpaper_selection(
        &self,
        active_preset: &str,
        canon_str: &str,
        fit: Option<WallpaperFit>,
    ) -> bool {
        if self.theme_store.wallpaper_state_path().is_none() {
            return false;
        }
        match self
            .theme_store
            .persist_user_wallpaper(active_preset, Some(canon_str), fit)
        {
            Ok(()) => {
                if let Some(watcher) = &self.theme_watcher {
                    watcher.drain();
                }
                true
            }
            Err(err) => {
                warn!(
                    wallpaper = %canon_str,
                    error = %err,
                    "failed to persist wallpaper selection; applying in memory"
                );
                false
            }
        }
    }

    /// Sets the active theme's desktop wallpaper to `path` (with optional `fit`), persists the
    /// per-theme selection to `wallpapers.toml`, and broadcasts `theme_changed` + `state_snapshot`.
    ///
    /// # Errors
    /// Returns an error string if `path` does not exist or is not a supported still-image format.
    pub fn set_wallpaper(
        &mut self,
        path: &str,
        fit: Option<WallpaperFit>,
    ) -> Result<Arc<ThemeSnapshot>, String> {
        let raw = Path::new(path.trim());
        if !raw.is_file() {
            return Err(format!("wallpaper file not found: {}", raw.display()));
        }
        if !is_supported_wallpaper_path(raw) {
            return Err(format!(
                "unsupported wallpaper format (expected png, jpg, jpeg, webp, bmp, or gif): {}",
                raw.display()
            ));
        }
        let canonical = std::fs::canonicalize(raw).unwrap_or_else(|_| raw.to_path_buf());
        let canon_str = canonical.to_string_lossy().into_owned();
        let active_preset = self.theme_store.snapshot().active_preset.clone();
        let snap = if self.persist_wallpaper_selection(&active_preset, &canon_str, fit) {
            self.theme_store.reload()
        } else {
            self.theme_store.apply_override(&ThemeOverride {
                wallpaper: Some(canon_str),
                wallpaper_fit: fit,
                ..ThemeOverride::default()
            })
        };
        self.sync_motion_config();
        self.sync_window_gaps_from_theme();
        self.broadcast_theme_snapshot(&snap);
        Ok(snap)
    }

    /// Clears the active theme's wallpaper back to the solid theme backdrop (`surface.base`).
    pub fn clear_wallpaper(&mut self) -> Arc<ThemeSnapshot> {
        let active_preset = self.theme_store.snapshot().active_preset.clone();
        if let Err(err) = self
            .theme_store
            .persist_user_wallpaper(&active_preset, None, None)
        {
            warn!(
                theme = %active_preset,
                error = %err,
                "failed to clear persisted wallpaper selection"
            );
        } else if let Some(watcher) = &self.theme_watcher {
            watcher.drain();
        }
        let snap = self.theme_store.apply_override(&ThemeOverride {
            wallpaper: Some(String::new()),
            ..ThemeOverride::default()
        });
        self.broadcast_theme_snapshot(&snap);
        snap
    }

    /// Cycles forward (`delta > 0`) or backward (`delta < 0`) through discovered wallpapers for
    /// the active theme and global folders.
    ///
    /// # Errors
    /// Returns an error string if no wallpapers are found in the configured Kylver directories.
    pub fn cycle_wallpaper(&mut self, delta: isize) -> Result<Arc<ThemeSnapshot>, String> {
        let entries = self.list_wallpapers(false);
        if entries.is_empty() {
            return Err(
                "no wallpapers found in ~/.config/kylver/wallpapers or ~/Pictures/Wallpapers"
                    .to_owned(),
            );
        }
        let current = self.theme_store.snapshot().tokens.wallpaper.clone();
        let current_idx = current.as_deref().and_then(|cur| {
            let cur_canon = std::fs::canonicalize(cur).unwrap_or_else(|_| cur.into());
            entries
                .iter()
                .position(|e| e.path == cur_canon || e.path.to_string_lossy() == cur)
        });
        let len = entries.len() as isize;
        let next_idx = match current_idx {
            Some(idx) => ((idx as isize + delta).rem_euclid(len)) as usize,
            None if delta < 0 => entries.len() - 1,
            None => 0,
        };
        let target = entries[next_idx].path.to_string_lossy().into_owned();
        self.set_wallpaper(&target, None)
    }

    /// Requests `kylver-shell` to toggle the interactive `kylver.wallpaper-picker` modal.
    pub fn open_wallpaper_picker(&mut self) -> bool {
        if !self.shell.is_connected() {
            debug!("ignoring OpenWallpaperPicker while kylver-shell is not connected");
            return false;
        }
        let seq = self.shell.next_command_seq();
        let args_json = r#"["kylver.wallpaper-picker"]"#;
        self.shell
            .send_shell_command(seq, "luau-modal", "toggle", args_json);
        true
    }

    /// Updates the `0-200%` parametric roundness multiplier, persists it to user `theme.toml`,
    /// and broadcasts `theme_changed` + `state_snapshot`.
    pub fn set_theme_roundness(&mut self, percent: u16) -> Arc<ThemeSnapshot> {
        let clamped_pct = percent.min(200);
        let roundness = f32::from(clamped_pct) / 100.0;
        if let Err(err) = self.theme_store.persist_user_roundness(roundness) {
            warn!(
                roundness_percent = clamped_pct,
                error = %err,
                "failed to persist roundness to theme.toml; applying in memory"
            );
        } else if let Some(watcher) = &self.theme_watcher {
            watcher.drain();
        }
        let snap = self.theme_store.apply_override(&ThemeOverride {
            roundness: Some(roundness),
            ..ThemeOverride::default()
        });
        self.broadcast_theme_snapshot(&snap);
        snap
    }

    /// Activates a named layout plugin on the active workspace (accepting either full plugin IDs
    /// such as `"kylver.dwindle"` or short suffixes like `"dwindle"`).
    ///
    /// # Errors
    /// Returns an error message if no registered layout plugin matches `requested`.
    pub fn set_layout(&mut self, requested: &str) -> Result<String, String> {
        let needle = requested.trim();
        let available = self.core.available_layouts();
        let resolved = available
            .iter()
            .find(|id| id.eq_ignore_ascii_case(needle))
            .or_else(|| {
                let prefixed = format!("kylver.{needle}");
                available
                    .iter()
                    .find(|id| id.eq_ignore_ascii_case(&prefixed))
            })
            .cloned()
            .ok_or_else(|| format!("layout `{needle}` is not registered"))?;

        if self.core.active_layout_id() != resolved {
            self.dispatch(Action::SetWorkspaceLayout(resolved.clone()));
        }
        Ok(resolved)
    }

    pub fn set_layout_on_output(
        &mut self,
        output: kylver_core::OutputId,
        layout_id: &str,
    ) -> Result<String, String> {
        let needle = layout_id.trim();
        if needle.is_empty() {
            return Err("layout name must not be empty".to_owned());
        }
        let available = self.core.available_layouts();
        let resolved = available
            .iter()
            .find(|id| id.eq_ignore_ascii_case(needle))
            .or_else(|| {
                let prefixed = format!("kylver.{needle}");
                available
                    .iter()
                    .find(|id| id.eq_ignore_ascii_case(&prefixed))
            })
            .cloned()
            .ok_or_else(|| format!("layout `{needle}` is not registered"))?;

        if self.core.active_layout_id_on(output) != resolved {
            self.dispatch(Action::SetWorkspaceLayoutOnOutput {
                output,
                layout_id: resolved.clone(),
            });
        }
        Ok(resolved)
    }

    /// Focuses window `id`, switching to its output and workspace first if needed. Returns `true`
    /// if the window exists and is not stashed.
    pub fn focus_window(&mut self, id: WindowId) -> bool {
        let Some((output, workspace)) = self
            .core
            .window(id)
            .filter(|w| !w.stashed)
            .map(|w| (w.output, w.workspace))
        else {
            return false;
        };
        if self.core.focused_output() != output {
            self.dispatch(Action::FocusOutput { id: output });
        }
        if workspace != self.core.active_workspace_on(output) {
            self.dispatch(Action::SwitchWorkspaceOnOutput { output, workspace });
        }
        self.dispatch(Action::FocusWindow { id });
        true
    }

    /// Finds the first managed window matching `app_id` (checking live Wayland/X11 surface
    /// metadata first and falling back to `kylver_core::WindowState::app_id`).
    #[must_use]
    pub fn find_window_by_app_id(&self, app_id: &str) -> Option<WindowId> {
        let needle = app_id.trim();
        if needle.is_empty() {
            return None;
        }
        self.core.window_order().iter().copied().find(|&id| {
            if let Some(managed) = self.windows.get(&id) {
                let (live_app_id, _) = managed_window_metadata(managed);
                if live_app_id == needle {
                    return true;
                }
            }
            self.core.window(id).is_some_and(|win| win.app_id == needle)
        })
    }

    fn saved_monitor_id(&self, name: &str, ident: &MonitorIdentity) -> Option<String> {
        let serial = (!ident.serial.trim().is_empty()).then_some(ident.serial.as_str());
        self.monitor_store
            .get_for_output(name, serial)
            .and_then(|s| s.id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    fn selector_for_output(
        &self,
        out_id: OutputId,
        name: &str,
        ident: &MonitorIdentity,
    ) -> MonitorSelector {
        if let Some(id) = self.saved_monitor_id(name, ident) {
            return MonitorSelector::by_id(id);
        }
        let key = self
            .core
            .monitor_key_for_output(out_id)
            .cloned()
            .unwrap_or_else(|| MonitorKey::ConnectorName(name.to_owned()));
        match key {
            MonitorKey::EdidIdentifier(edid) => MonitorSelector {
                pnp_id: Some(edid.pnp_id),
                product_code: Some(edid.product_code),
                serial: Some(edid.serial),
                manufacture_week: Some(edid.manufacture_week),
                manufacture_year: Some(edid.manufacture_year),
                ..MonitorSelector::default()
            },
            MonitorKey::EdidHash(hash) => MonitorSelector {
                edid_hash: Some(hash),
                ..MonitorSelector::default()
            },
            MonitorKey::MstPath(path) => MonitorSelector {
                mst_path: Some(path),
                ..MonitorSelector::default()
            },
            MonitorKey::ConnectorName(connector) => MonitorSelector::by_connector(connector),
        }
    }

    pub(super) fn persist_workspace_layouts(
        &self,
        prev_layouts: &BTreeMap<WorkspaceKey, String>,
        target_output: Option<OutputId>,
    ) {
        let Some(ref path) = self.workspace_layouts_path else {
            return;
        };
        let curr_layouts = self.core.all_workspace_layouts();
        let mut cfg = WorkspaceLayoutConfig::load_from_path(path).unwrap_or_default();
        let changed = diff_workspace_layouts(prev_layouts, curr_layouts);
        let effective_target = target_output.or_else(|| {
            let focused = self.core.focused_output();
            self.best_matching_output_entry(&cfg, focused)
                .map(|_| focused)
        });
        if let Some(out_id) = effective_target {
            self.persist_output_layout_changes(&mut cfg, out_id, &changed);
        } else {
            apply_global_layout_changes(&mut cfg, &changed);
        }
        if let Err(err) = cfg.save_atomic(path) {
            warn!(
                path = %path.display(),
                error = %err,
                "failed to persist workspace layouts to layouts.toml"
            );
        } else if let Some(watcher) = &self.layouts_config_watcher {
            watcher.drain();
        }
    }

    fn best_matching_output_entry(
        &self,
        cfg: &WorkspaceLayoutConfig,
        out_id: OutputId,
    ) -> Option<usize> {
        let managed = self.outputs.get(out_id).filter(|m| m.is_independent())?;
        let ident = self
            .core
            .output_identity(out_id)
            .cloned()
            .unwrap_or_else(|| MonitorIdentity::connector_only(&managed.info.name));
        let saved_id = self.saved_monitor_id(&managed.info.name, &ident);
        cfg.outputs
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| {
                monitor_selector_specificity(&entry.monitor, &ident, saved_id.as_deref())
                    .map(|rank| (rank, idx))
            })
            .max()
            .map(|(_, idx)| idx)
    }

    fn persist_output_layout_changes(
        &self,
        cfg: &mut WorkspaceLayoutConfig,
        out_id: OutputId,
        changed: &[(WorkspaceKey, Option<String>)],
    ) {
        let Some(managed) = self.outputs.get(out_id).filter(|m| m.is_independent()) else {
            return;
        };
        let out_changes: Vec<(u32, Option<&str>)> = changed
            .iter()
            .filter(|(key, _)| key.output == out_id)
            .map(|(key, val)| (key.index, val.as_deref()))
            .collect();
        if out_changes.is_empty() {
            return;
        }
        let target_map = if let Some(idx) = self.best_matching_output_entry(cfg, out_id) {
            &mut cfg.outputs[idx].workspaces
        } else {
            let ident = self
                .core
                .output_identity(out_id)
                .cloned()
                .unwrap_or_else(|| MonitorIdentity::connector_only(&managed.info.name));
            let selector = self.selector_for_output(out_id, &managed.info.name, &ident);
            cfg.outputs.push(OutputWorkspaceLayoutConfig {
                monitor: selector,
                workspaces: BTreeMap::new(),
            });
            let last = cfg.outputs.len() - 1;
            &mut cfg.outputs[last].workspaces
        };
        for (ws, val) in out_changes {
            match val {
                Some(layout) => {
                    target_map.insert(ws, layout.to_owned());
                }
                None => {
                    target_map.remove(&ws);
                }
            }
        }
    }

    pub fn reload_workspace_layouts(&mut self) {
        let Some(ref path) = self.workspace_layouts_path else {
            return;
        };
        match WorkspaceLayoutConfig::load_from_path(path) {
            Ok(cfg) => {
                let available = self.core.available_layouts().to_vec();
                let outputs: Vec<(OutputId, String, MonitorIdentity)> =
                    self.outputs
                        .iter()
                        .filter(|m| m.is_independent())
                        .map(|m| {
                            let ident =
                                self.core.output_identity(m.id).cloned().unwrap_or_else(|| {
                                    MonitorIdentity::connector_only(&m.info.name)
                                });
                            (m.id, m.info.name.clone(), ident)
                        })
                        .collect();
                for (out_id, name, ident) in outputs {
                    let saved_id = self.saved_monitor_id(&name, &ident);
                    let resolved = cfg.resolve_for_output(&ident, saved_id.as_deref(), &available);
                    self.dispatch(Action::SetOutputWorkspaceLayouts {
                        output: out_id,
                        layouts: resolved,
                    });
                }
            }
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to reload layouts.toml; keeping current workspace layouts"
                );
            }
        }
    }

    /// Reloads `.luau` keybind/workflow plugins and `keybinds.toml` overrides from disk.
    pub fn reload_workflows(&mut self) {
        self.workflow_registry.rescan_and_reload();
        if let Some(watcher) = &self.keybinds_watcher {
            watcher.drain();
        }
        self.push_shell_keybinds_snapshot();
        info!(
            workflows = ?self.workflow_registry.loaded_ids(),
            overrides = self.workflow_registry.overrides().bindings.len(),
            "reloaded Luau workflows and keybinds.toml overrides"
        );
    }
}

fn diff_workspace_layouts(
    prev: &BTreeMap<WorkspaceKey, String>,
    curr: &BTreeMap<WorkspaceKey, String>,
) -> Vec<(WorkspaceKey, Option<String>)> {
    let mut changed = Vec::new();
    for (&key, val) in curr {
        if prev.get(&key) != Some(val) {
            changed.push((key, Some(val.clone())));
        }
    }
    for &key in prev.keys() {
        if !curr.contains_key(&key) {
            changed.push((key, None));
        }
    }
    changed
}

fn apply_global_layout_changes(
    cfg: &mut WorkspaceLayoutConfig,
    changed: &[(WorkspaceKey, Option<String>)],
) {
    for (key, val) in changed {
        match val {
            Some(layout) => {
                cfg.workspaces.insert(key.index, layout.clone());
            }
            None => {
                cfg.workspaces.remove(&key.index);
            }
        }
    }
}
