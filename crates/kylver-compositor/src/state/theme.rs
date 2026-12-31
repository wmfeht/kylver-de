// SPDX-License-Identifier: MIT

use std::{collections::BTreeMap, path::Path, sync::Arc};

use kylver_core::{
    Action, OutputId, OutputWallpaperInput, Rect, ResolvedWallpaper, WallpaperSource, WindowId,
    WorkspaceKey, compute_span_bbox, monitor_selector_specificity, resolve_output_wallpaper,
};
use kylver_luau::{OutputWorkspaceLayoutConfig, WorkspaceLayoutConfig};
use kylver_tokens::{
    MonitorIdentity, MonitorKey, MonitorSelector, ThemeOverride, ThemeSnapshot, WallpaperEntry,
    WallpaperFit, WallpaperMode, discover_wallpapers_in_dirs, is_supported_wallpaper_path,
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
        self.sync_background_effect_capabilities();
        self.broadcast_theme_snapshot(snap);
    }

    #[must_use]
    pub fn theme_toml_payload(&self) -> String {
        shell_theme_payload(&self.theme_store.snapshot())
    }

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

    pub fn reload_theme(&mut self) -> Arc<ThemeSnapshot> {
        let snap = self.theme_store.reload();
        self.apply_reloaded_theme_snapshot(&snap);
        snap
    }

    fn persist_theme_preset(&self, slug: &str) -> bool {
        if self.theme_store.user_path().is_none() {
            return false;
        }
        match self.theme_store.persist_active_theme_clean(slug) {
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

    pub fn reload_decorations(&mut self) {
        if let Some(watcher) = &mut self.plugin_watcher {
            watcher.refresh_watches();
        }
        self.decoration_registry.rescan_and_reload();
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    #[must_use]
    pub fn list_wallpapers(&self, include_all_themes: bool) -> Vec<WallpaperEntry> {
        let active_theme = self.theme_store.snapshot().active_preset.clone();
        discover_wallpapers_in_dirs(
            self.theme_store.wallpaper_dirs(),
            Some(&active_theme),
            include_all_themes,
        )
    }

    pub(crate) fn independent_output_rects(&self) -> Vec<Rect> {
        self.outputs
            .iter()
            .filter(|out| out.is_independent())
            .map(|out| {
                let sz = out.logical_size();
                Rect::new(
                    out.info.x as f32,
                    out.info.y as f32,
                    sz.width.max(1) as f32,
                    sz.height.max(1) as f32,
                )
            })
            .collect()
    }

    #[must_use]
    pub fn resolved_output_wallpaper(&self, out_id: OutputId) -> ResolvedWallpaper {
        let snap = self.theme_store.snapshot();
        let Some(managed) = self.outputs.get(out_id) else {
            return ResolvedWallpaper {
                path: snap.tokens.wallpaper.clone(),
                fit: snap.tokens.wallpaper_fit,
                crop: None,
                source: WallpaperSource::Default,
            };
        };
        if let Some(mirror_target) = managed.info.mirror_of.as_deref()
            && let Some(src_out) = self.outputs.output_by_name(mirror_target)
            && src_out.id != out_id
        {
            let mut inherited = self.resolved_output_wallpaper(src_out.id);
            inherited.source = WallpaperSource::Mirror;
            return inherited;
        }
        let ident = self
            .core
            .output_identity(out_id)
            .cloned()
            .unwrap_or_else(|| MonitorIdentity::connector_only(&managed.info.name));
        let saved_id = self.saved_monitor_id(&managed.info.name, &ident);
        let sz = managed.logical_size();
        let logical_rect = Rect::new(
            managed.info.x as f32,
            managed.info.y as f32,
            sz.width.max(1) as f32,
            sz.height.max(1) as f32,
        );
        let all_rects = self.independent_output_rects();
        resolve_output_wallpaper(
            &snap.wallpaper_config,
            snap.tokens.wallpaper.as_deref(),
            snap.tokens.wallpaper_fit,
            OutputWallpaperInput {
                logical_rect,
                identity: &ident,
                saved_id: saved_id.as_deref(),
            },
            &all_rects,
        )
    }

    fn resolve_target_output(&self, name: &str) -> Result<OutputId, String> {
        let needle = name.trim();
        let managed = self
            .outputs
            .iter()
            .find(|out| out.info.name.eq_ignore_ascii_case(needle))
            .ok_or_else(|| format!("unknown output `{needle}`"))?;
        if let Some(mirror_of) = managed.info.mirror_of.as_deref()
            && let Some(src) = self.outputs.output_by_name(mirror_of)
        {
            return Ok(src.id);
        }
        Ok(managed.id)
    }

    fn drain_theme_watcher(&self) {
        if let Some(watcher) = &self.theme_watcher {
            watcher.drain();
        }
    }

    fn finish_wallpaper_change(&mut self, snap: Arc<ThemeSnapshot>) -> Arc<ThemeSnapshot> {
        self.sync_motion_config();
        self.sync_window_gaps_from_theme();
        self.broadcast_theme_snapshot(&snap);
        snap
    }

    fn validate_wallpaper_file(path: &str) -> Result<String, String> {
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
        Ok(canonical.to_string_lossy().into_owned())
    }

    pub fn set_wallpaper_mode(&mut self, mode: WallpaperMode) -> Arc<ThemeSnapshot> {
        let active_preset = self.theme_store.snapshot().active_preset.clone();
        let snap = if self.theme_store.wallpaper_state_path().is_some() {
            if let Err(err) = self
                .theme_store
                .persist_user_wallpaper_mode(&active_preset, mode)
            {
                warn!(mode = %mode, error = %err, "failed to persist wallpaper mode");
            } else {
                self.drain_theme_watcher();
            }
            self.theme_store.reload()
        } else {
            self.theme_store.snapshot()
        };
        self.finish_wallpaper_change(snap)
    }

    fn output_selector(&self, out_id: OutputId) -> Option<MonitorSelector> {
        let managed = self.outputs.get(out_id)?;
        let ident = self
            .core
            .output_identity(out_id)
            .cloned()
            .unwrap_or_else(|| MonitorIdentity::connector_only(&managed.info.name));
        Some(self.selector_for_output(out_id, &managed.info.name, &ident))
    }

    fn resolve_wallpaper_write_target(
        &self,
        target_arg: Option<&str>,
        is_all: bool,
        effective_mode: WallpaperMode,
    ) -> Result<WallpaperWriteTarget, String> {
        if !is_all && target_arg.is_some() && effective_mode == WallpaperMode::Span {
            return Err(
                "cannot combine --output with --mode span (use --output all or omit --output)"
                    .to_owned(),
            );
        }
        match (is_all, target_arg, effective_mode) {
            (true, _, WallpaperMode::Span) => Ok(WallpaperWriteTarget::DefaultAndSpan),
            (true, _, _) | (false, None, WallpaperMode::Same) => Ok(WallpaperWriteTarget::Default),
            (false, None, WallpaperMode::Span) => Ok(WallpaperWriteTarget::Span),
            (false, Some(name), _) => {
                let out_id = self.resolve_target_output(name)?;
                let selector = self
                    .output_selector(out_id)
                    .ok_or_else(|| format!("unknown output `{name}`"))?;
                Ok(WallpaperWriteTarget::Output(selector))
            }
            (false, None, WallpaperMode::PerMonitor) => {
                let focused = self.core.focused_output();
                Ok(self
                    .output_selector(focused)
                    .map_or(WallpaperWriteTarget::Default, WallpaperWriteTarget::Output))
            }
        }
    }

    pub fn set_wallpaper_targeted(
        &mut self,
        path: &str,
        fit: Option<WallpaperFit>,
        output: Option<&str>,
        mode: Option<WallpaperMode>,
    ) -> Result<Arc<ThemeSnapshot>, String> {
        let canon_str = Self::validate_wallpaper_file(path)?;
        let current_snap = self.theme_store.snapshot();
        let active_preset = current_snap.active_preset.clone();
        let effective_mode = mode.unwrap_or(current_snap.wallpaper_config.mode);
        let target_arg = output.map(str::trim).filter(|s| !s.is_empty());
        let is_all = target_arg.is_some_and(|s| s.eq_ignore_ascii_case("all"));
        let write_target =
            self.resolve_wallpaper_write_target(target_arg, is_all, effective_mode)?;

        let snap = if self.theme_store.wallpaper_state_path().is_some() {
            let clear_theme_toml = matches!(
                write_target,
                WallpaperWriteTarget::Default | WallpaperWriteTarget::DefaultAndSpan
            );
            self.theme_store
                .persist_user_wallpaper_update(&active_preset, clear_theme_toml, |entry| {
                    apply_wallpaper_write(entry, &write_target, &canon_str, fit, mode);
                })
                .map_err(|err| {
                    warn!(wallpaper = %canon_str, error = %err, "failed to persist wallpaper");
                    err.to_string()
                })?;
            self.drain_theme_watcher();
            self.theme_store.reload()
        } else {
            self.theme_store.apply_override(&ThemeOverride {
                wallpaper: Some(canon_str),
                wallpaper_fit: fit,
                ..ThemeOverride::default()
            })
        };
        Ok(self.finish_wallpaper_change(snap))
    }

    pub fn set_wallpaper(
        &mut self,
        path: &str,
        fit: Option<WallpaperFit>,
    ) -> Result<Arc<ThemeSnapshot>, String> {
        self.set_wallpaper_targeted(path, fit, None, None)
    }

    #[must_use]
    pub fn lockscreen_wallpaper_image(
        &self,
        snap: &ThemeSnapshot,
    ) -> Option<(String, WallpaperFit)> {
        if let Some(override_path) = self.portal_bridge.lockscreen_wallpaper_override() {
            return Some((override_path.to_owned(), snap.tokens.wallpaper_fit));
        }
        snap.wallpaper_config
            .lockscreen_image()
            .map(|(path, fit)| (path.to_owned(), fit))
    }

    #[must_use]
    pub fn lockscreen_wallpaper_path(&self) -> Option<String> {
        let snap = self.theme_store.snapshot();
        self.lockscreen_wallpaper_image(&snap)
            .map(|(path, _)| path)
            .or_else(|| snap.tokens.wallpaper.clone())
    }

    pub(crate) fn set_validated_wallpaper_target(
        &mut self,
        canon_path: String,
        target: crate::portal_bridge::PortalWallpaperTarget,
    ) -> Result<Arc<ThemeSnapshot>, String> {
        use crate::portal_bridge::PortalWallpaperTarget;

        let current_snap = self.theme_store.snapshot();
        let active_preset = current_snap.active_preset.clone();
        let snap = if self.theme_store.wallpaper_state_path().is_some() {
            let clear_theme_toml = matches!(
                target,
                PortalWallpaperTarget::Background | PortalWallpaperTarget::Both
            );
            self.theme_store
                .persist_user_wallpaper_update(&active_preset, clear_theme_toml, |entry| {
                    apply_portal_wallpaper_target(entry, target, &canon_path);
                })
                .map_err(|err| {
                    warn!(wallpaper = %canon_path, error = %err, "failed to persist portal wallpaper");
                    err.to_string()
                })?;
            self.portal_bridge.set_lockscreen_wallpaper_override(None);
            self.drain_theme_watcher();
            self.theme_store.reload()
        } else {
            match target {
                PortalWallpaperTarget::Background => {
                    self.theme_store.apply_override(&ThemeOverride {
                        wallpaper: Some(canon_path),
                        ..ThemeOverride::default()
                    })
                }
                PortalWallpaperTarget::Lockscreen => {
                    self.portal_bridge
                        .set_lockscreen_wallpaper_override(Some(canon_path));
                    self.theme_store.snapshot()
                }
                PortalWallpaperTarget::Both => {
                    self.portal_bridge.set_lockscreen_wallpaper_override(None);
                    self.theme_store.apply_override(&ThemeOverride {
                        wallpaper: Some(canon_path),
                        ..ThemeOverride::default()
                    })
                }
            }
        };
        Ok(self.finish_wallpaper_change(snap))
    }

    pub fn clear_wallpaper_targeted(
        &mut self,
        output: Option<&str>,
    ) -> Result<Arc<ThemeSnapshot>, String> {
        let current_snap = self.theme_store.snapshot();
        let active_preset = current_snap.active_preset.clone();
        let current_mode = current_snap.wallpaper_config.mode;
        let target_arg = output.map(str::trim).filter(|s| !s.is_empty());
        let is_all = target_arg.is_some_and(|s| s.eq_ignore_ascii_case("all"));

        let snap = if self.theme_store.wallpaper_state_path().is_some() {
            let persist_res: Result<(), String> = match (is_all, target_arg, current_mode) {
                (true, _, _) | (false, None, WallpaperMode::Same) => self
                    .theme_store
                    .persist_user_wallpaper(&active_preset, None, None)
                    .map_err(|err| err.to_string()),
                (false, None, WallpaperMode::Span) => self
                    .theme_store
                    .persist_user_span_wallpaper(&active_preset, None, None)
                    .map_err(|err| err.to_string()),
                (false, Some(name), _) => {
                    self.clear_matching_output_wallpaper(&active_preset, name)
                }
                (false, None, WallpaperMode::PerMonitor) => {
                    let focused = self.core.focused_output();
                    if let Some(name) = self.outputs.get(focused).map(|m| m.info.name.clone()) {
                        self.clear_matching_output_wallpaper(&active_preset, &name)
                    } else {
                        self.theme_store
                            .persist_user_wallpaper(&active_preset, None, None)
                            .map_err(|err| err.to_string())
                    }
                }
            };
            if let Err(err) = persist_res {
                warn!(theme = %active_preset, error = %err, "failed to clear persisted wallpaper");
                return Err(err);
            }
            self.drain_theme_watcher();
            self.theme_store.reload()
        } else {
            self.theme_store.apply_override(&ThemeOverride {
                wallpaper: Some(String::new()),
                ..ThemeOverride::default()
            })
        };
        Ok(self.finish_wallpaper_change(snap))
    }

    fn clear_matching_output_wallpaper(
        &self,
        active_preset: &str,
        name: &str,
    ) -> Result<(), String> {
        let out_id = self.resolve_target_output(name)?;
        let managed = self
            .outputs
            .get(out_id)
            .ok_or_else(|| format!("unknown output `{name}`"))?;
        let ident = self
            .core
            .output_identity(out_id)
            .cloned()
            .unwrap_or_else(|| MonitorIdentity::connector_only(&managed.info.name));
        let saved_id = self.saved_monitor_id(&managed.info.name, &ident);
        self.theme_store
            .persist_user_wallpaper_entry(active_preset, |entry| {
                entry.remove_output(|selector| {
                    monitor_selector_specificity(selector, &ident, saved_id.as_deref()).is_some()
                });
            })
            .map_err(|err| err.to_string())
    }

    pub fn clear_wallpaper(&mut self) -> Arc<ThemeSnapshot> {
        self.clear_wallpaper_targeted(None)
            .unwrap_or_else(|_| self.theme_store.snapshot())
    }

    pub fn cycle_wallpaper_targeted(
        &mut self,
        delta: isize,
        output: Option<&str>,
    ) -> Result<Arc<ThemeSnapshot>, String> {
        let entries = self.list_wallpapers(false);
        if entries.is_empty() {
            return Err(
                "no wallpapers found in ~/.config/kylver/wallpapers or ~/Pictures/Wallpapers"
                    .to_owned(),
            );
        }
        let snap = self.theme_store.snapshot();
        let current = match output.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) if !name.eq_ignore_ascii_case("all") => {
                let out_id = self.resolve_target_output(name)?;
                self.resolved_output_wallpaper(out_id).path
            }
            Some(_) => snap.tokens.wallpaper.clone(),
            None => match snap.wallpaper_config.mode {
                WallpaperMode::Same => snap.tokens.wallpaper.clone(),
                WallpaperMode::Span => snap
                    .wallpaper_config
                    .span_image()
                    .map(|(p, _)| p.to_owned())
                    .or_else(|| snap.tokens.wallpaper.clone()),
                WallpaperMode::PerMonitor => {
                    self.resolved_output_wallpaper(self.core.focused_output())
                        .path
                }
            },
        };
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
        self.set_wallpaper_targeted(&target, None, output, None)
    }

    pub fn cycle_wallpaper(&mut self, delta: isize) -> Result<Arc<ThemeSnapshot>, String> {
        self.cycle_wallpaper_targeted(delta, None)
    }

    #[must_use]
    pub fn wallpaper_status_json(&self) -> serde_json::Value {
        let snap = self.theme_store.snapshot();
        let bbox = compute_span_bbox(&self.independent_output_rects());
        let bbox_json = bbox.map(|b| {
            serde_json::json!({
                "width": f64::from(b.width.max(1.0)),
                "height": f64::from(b.height.max(1.0)),
            })
        });
        let span_json = snap.wallpaper_config.span.as_ref().map(|s| {
            serde_json::json!({
                "path": s.path,
                "fit": s.fit.as_str(),
            })
        });
        let lockscreen_json = self.lockscreen_wallpaper_image(&snap).map(|(path, fit)| {
            serde_json::json!({
                "path": path,
                "fit": fit.as_str(),
            })
        });
        let outputs: Vec<serde_json::Value> = self
            .outputs
            .iter()
            .filter(|out| out.info.enabled)
            .map(|out| {
                let resolved = self.resolved_output_wallpaper(out.id);
                let crop_json = resolved.crop.map(|c| {
                    serde_json::json!({
                        "x": c.x,
                        "y": c.y,
                        "width": c.width,
                        "height": c.height,
                    })
                });
                serde_json::json!({
                    "name": out.info.name,
                    "path": resolved.path,
                    "fit": resolved.fit.as_str(),
                    "source": resolved.source.as_str(),
                    "crop": crop_json,
                    "bbox": if resolved.crop.is_some() { bbox_json.clone() } else { None },
                    "mirror_of": out.info.mirror_of,
                })
            })
            .collect();
        serde_json::json!({
            "wallpaper": snap.tokens.wallpaper,
            "fit": snap.tokens.wallpaper_fit.as_str(),
            "mode": snap.wallpaper_config.mode.as_str(),
            "theme": snap.active_preset,
            "revision": snap.revision,
            "span": span_json,
            "lockscreen": lockscreen_json,
            "outputs": outputs,
        })
    }

    pub fn open_wallpaper_picker(&mut self) -> bool {
        if !self.shell.is_connected() {
            debug!("ignoring OpenWallpaperPicker while kylver-shell is not connected");
            return false;
        }
        let seq = self.shell.next_command_seq();
        let args_json = r#"["kylver.wallpaper-picker"]"#;
        self.shell
            .send_shell_command(seq, "luau-modal", "toggle", args_json)
            .is_ok()
    }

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
            if self.core.is_layout_disabled(&resolved) {
                return Err(format!("layout `{resolved}` is disabled"));
            }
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
            if self.core.is_layout_disabled(&resolved) {
                return Err(format!("layout `{resolved}` is disabled"));
            }
            self.dispatch(Action::SetWorkspaceLayoutOnOutput {
                output,
                layout_id: resolved.clone(),
            });
        }
        Ok(resolved)
    }

    pub fn focus_window(&mut self, id: WindowId) -> bool {
        let Some((output, workspace)) = self
            .core
            .window(id)
            .filter(|w| !w.stashed)
            .map(|w| (w.output, w.workspace))
        else {
            return false;
        };
        let needs_output_switch = self.core.focused_output() != output;
        let needs_workspace_switch = workspace != self.core.active_workspace_on(output);
        if needs_output_switch || needs_workspace_switch {
            let prev = std::mem::replace(&mut self.suppress_focus_effects, true);
            if needs_output_switch {
                self.dispatch(Action::FocusOutput { id: output });
            }
            if needs_workspace_switch {
                self.dispatch(Action::SwitchWorkspaceOnOutput { output, workspace });
            }
            self.suppress_focus_effects = prev;
        }
        self.dispatch(Action::FocusWindow { id });
        if (needs_output_switch || needs_workspace_switch)
            && !self.core.is_locked()
            && self.core.focused_window() == Some(id)
        {
            self.sync_window_configure_from_core(id);
            self.sync_keyboard_focus_to_focused_window(
                smithay::utils::SERIAL_COUNTER.next_serial(),
            );
        }
        true
    }

    fn window_matches_app_id(&self, id: WindowId, needle: &str) -> bool {
        if let Some(managed) = self.windows.get(&id) {
            let (live_app_id, _) = managed_window_metadata(managed);
            if live_app_id == needle {
                return true;
            }
        }
        self.core.window(id).is_some_and(|win| win.app_id == needle)
    }

    #[must_use]
    pub fn find_window_by_app_id(&self, app_id: &str) -> Option<WindowId> {
        let needle = app_id.trim();
        if needle.is_empty() {
            return None;
        }
        self.core
            .window_order()
            .iter()
            .copied()
            .find(|&id| self.window_matches_app_id(id, needle))
    }

    #[must_use]
    pub fn find_stashed_window_by_app_id(&self, app_id: &str) -> Option<WindowId> {
        let needle = app_id.trim();
        if needle.is_empty() {
            return None;
        }
        self.core
            .stashed_window_order()
            .iter()
            .copied()
            .find(|&id| self.window_matches_app_id(id, needle))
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
                let prev_disabled = self.core.disabled_layouts().clone();
                if prev_disabled != cfg.disabled {
                    self.dispatch(Action::SetDisabledLayouts(cfg.disabled.clone()));
                    self.metadata_revision = self.metadata_revision.wrapping_add(1);
                    self.needs_redraw = true;
                    self.push_shell_state_snapshot();
                }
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

    pub fn reload_workflows(&mut self) {
        if let Some(watcher) = &mut self.plugin_watcher {
            watcher.refresh_watches();
        }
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

enum WallpaperWriteTarget {
    DefaultAndSpan,
    Default,
    Span,
    Output(MonitorSelector),
}

fn apply_portal_wallpaper_target(
    entry: &mut kylver_tokens::ThemeWallpaperSelection,
    target: crate::portal_bridge::PortalWallpaperTarget,
    path: &str,
) {
    use crate::portal_bridge::PortalWallpaperTarget;

    match target {
        PortalWallpaperTarget::Background => {
            let write_target = if entry.mode == WallpaperMode::Span {
                WallpaperWriteTarget::DefaultAndSpan
            } else {
                WallpaperWriteTarget::Default
            };
            apply_wallpaper_write(entry, &write_target, path, None, None);
        }
        PortalWallpaperTarget::Lockscreen => {
            entry.lockscreen = Some(kylver_tokens::WallpaperImage {
                path: path.to_owned(),
                fit: entry.fit,
            });
        }
        PortalWallpaperTarget::Both => {
            let write_target = if entry.mode == WallpaperMode::Span {
                WallpaperWriteTarget::DefaultAndSpan
            } else {
                WallpaperWriteTarget::Default
            };
            apply_wallpaper_write(entry, &write_target, path, None, None);
            entry.lockscreen = if entry.outputs.is_empty() {
                None
            } else {
                Some(kylver_tokens::WallpaperImage {
                    path: path.to_owned(),
                    fit: entry.fit,
                })
            };
        }
    }
}

fn apply_wallpaper_write(
    entry: &mut kylver_tokens::ThemeWallpaperSelection,
    target: &WallpaperWriteTarget,
    path: &str,
    fit: Option<WallpaperFit>,
    mode: Option<WallpaperMode>,
) {
    if let Some(m) = mode {
        entry.mode = m;
    }
    match target {
        WallpaperWriteTarget::DefaultAndSpan => {
            entry.path = path.to_owned();
            entry.fit = fit.unwrap_or(entry.fit);
            entry.cleared = false;
            let span_fit = fit
                .or_else(|| entry.span.as_ref().map(|s| s.fit))
                .unwrap_or(entry.fit);
            entry.span = Some(kylver_tokens::WallpaperImage {
                path: path.to_owned(),
                fit: span_fit,
            });
        }
        WallpaperWriteTarget::Default => {
            entry.path = path.to_owned();
            entry.fit = fit.unwrap_or(entry.fit);
            entry.cleared = false;
        }
        WallpaperWriteTarget::Span => {
            let span_fit = fit
                .or_else(|| entry.span.as_ref().map(|s| s.fit))
                .unwrap_or(entry.fit);
            entry.span = Some(kylver_tokens::WallpaperImage {
                path: path.to_owned(),
                fit: span_fit,
            });
        }
        WallpaperWriteTarget::Output(selector) => {
            let sel = selector.clone().normalized();
            if sel.is_empty() {
                return;
            }
            let out_fit = fit
                .or_else(|| {
                    entry
                        .outputs
                        .iter()
                        .find(|e| e.monitor == sel)
                        .map(|e| e.fit)
                })
                .unwrap_or(entry.fit);
            entry.set_output(sel, path.to_owned(), out_fit);
        }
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
