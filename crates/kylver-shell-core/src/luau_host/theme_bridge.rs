// SPDX-License-Identifier: MIT

//! Theme presets, typography, wallpaper selection and thumbnail events.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use kylver_luau::{ExtensionManager, HostError, HostResult, ServiceDomain};
use kylver_protocol::ipc::{ControlRequest, ControlResponse, WallpaperCommand, send_request};
use serde_json::{Value, json};

use super::arguments::{extract_f64, extract_str};
use super::monitor_settings::resolve_compositor_control_socket;
use super::runtime::panic_payload_message;
use super::{
    LOG_TARGET, RealHostBridge, serialize_json, service_err_to_host, snapshot_domain_to_json,
};
use crate::surface::{ShellAction, ShellDispatcher};

impl RealHostBridge {
    pub(super) fn handle_theme_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => {
                let mut value = snapshot_domain_to_json(&snap, ServiceDomain::Theme)?;
                if let Some(obj) = value.as_object_mut() {
                    obj.insert(
                        "available_presets".to_owned(),
                        json!(self.hub.available_themes()),
                    );
                }
                Ok(value)
            }
            "list" => serialize_json(&self.hub.list_theme_entries()),
            "current" => serialize_json(&self.hub.current_theme_info()),
            "reload" => {
                self.dispatcher.dispatch(ShellAction::ReloadTheme);
                let next = self.hub.reload_theme();
                Ok(json!({ "ok": true, "preset": next.active_preset }))
            }
            "apply" | "preset" => self.apply_theme(&params),
            "preview_colors" => self.preview_colors(&params),
            "remove" => self.remove_theme(&params),
            "backgrounds" => {
                let (theme_override, all_themes) = extract_background_query(&params);
                let entries = self.hub.list_wallpapers(theme_override, all_themes);
                serialize_json(&entries)
            }
            "current_background" => Ok(match self.hub.current_wallpaper() {
                Some(path) => json!(path),
                None => Value::Null,
            }),
            "wallpaper_dirs" => Ok(self.wallpaper_dirs_info()),
            "choose_wallpaper_image" => self.choose_wallpaper_image(),
            "open_wallpaper_folder" => self.open_wallpaper_folder(),
            "wallpaper_mode" => Ok(json!(self.hub.wallpaper_mode().as_str())),
            "wallpaper_outputs" => serialize_json(&self.hub.wallpaper_outputs()),
            "set_wallpaper_mode" => self.set_wallpaper_mode(&params),
            "set_background" => self.set_background(&params),
            "clear_background" => self.clear_background(&params),
            "next_background" => self.next_background(),
            "prefetch_thumbnails" => self.prefetch_thumbnails(&params),
            "text_size" => Ok(json!(snap.theme.tokens.typography.base_size)),
            "set_text_size" => self.set_text_size(&params),
            other => Err(HostError::Unsupported(format!("service.theme.{other}"))),
        }
    }

    fn apply_theme(&self, params: &Value) -> HostResult<Value> {
        let preset = theme_slug(params).ok_or_else(|| {
            HostError::InvalidArgument("theme.apply requires preset name".to_owned())
        })?;
        let next = self
            .hub
            .apply_theme_preset(preset)
            .map_err(service_err_to_host)?;
        self.dispatcher
            .dispatch(ShellAction::ApplyThemePreset(preset.to_owned()));
        Ok(json!({ "ok": true, "preset": next.active_preset }))
    }

    fn preview_colors(&self, params: &Value) -> HostResult<Value> {
        let slug = parse_theme_preview_slug(params)?;
        let next = self
            .hub
            .preview_theme_preset(slug.as_deref())
            .map_err(service_err_to_host)?;
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(json!({
            "ok": true,
            "preset": next.active_preset,
            "previewing": slug.is_some(),
            "revision": next.revision,
            "tokens": next.tokens,
        }))
    }

    fn remove_theme(&self, params: &Value) -> HostResult<Value> {
        let slug = theme_slug(params).ok_or_else(|| {
            HostError::InvalidArgument("theme.remove requires theme slug".to_owned())
        })?;
        self.hub
            .remove_user_theme(slug)
            .map_err(service_err_to_host)?;
        self.dispatcher.dispatch(ShellAction::RequestRedraw);
        Ok(json!({ "ok": true, "slug": slug }))
    }

    fn try_compositor_wallpaper_ipc(
        &self,
        command: WallpaperCommand,
    ) -> HostResult<Option<kylver_services::ThemeSnapshot>> {
        if self.offline_io_sandbox || self.hub.monitors().is_offline() {
            return Ok(None);
        }
        let snap = self.hub.snapshot();
        let sock = resolve_compositor_control_socket(&snap);
        match send_request(&sock, &ControlRequest::Wallpaper { command }) {
            Ok(ControlResponse::Ok { .. }) => Ok(Some(self.hub.reload_theme())),
            Ok(ControlResponse::Err { message }) => Err(HostError::OperationFailed(message)),
            Err(err) => {
                tracing::debug!(
                    target: LOG_TARGET,
                    error = %err,
                    "compositor wallpaper IPC unavailable; falling back to local service"
                );
                Ok(None)
            }
        }
    }

    fn set_wallpaper_mode(&self, params: &Value) -> HostResult<Value> {
        let raw = extract_str(params, &["mode", "value"]).ok_or_else(|| {
            HostError::InvalidArgument("theme.set_wallpaper_mode requires mode string".to_owned())
        })?;
        let mode = kylver_services::WallpaperMode::parse_str(raw).ok_or_else(|| {
            HostError::InvalidArgument(format!(
                "invalid wallpaper mode `{raw}` (expected same, per-monitor, or span)"
            ))
        })?;
        let next = match self.try_compositor_wallpaper_ipc(WallpaperCommand::Mode {
            mode: mode.as_str().to_owned(),
        })? {
            Some(snap) => snap,
            None => self
                .hub
                .set_wallpaper_mode(mode)
                .map_err(service_err_to_host)?,
        };
        self.dispatcher.dispatch(ShellAction::ReloadTheme);
        Ok(json!({
            "ok": true,
            "mode": next.wallpaper_config.mode.as_str(),
            "preset": next.active_preset,
        }))
    }

    fn clear_background(&self, params: &Value) -> HostResult<Value> {
        let output = extract_str(params, &["output", "output_name", "monitor"])
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let next = match self.try_compositor_wallpaper_ipc(WallpaperCommand::Clear {
            output: output.map(str::to_owned),
        })? {
            Some(snap) => snap,
            None => self
                .hub
                .clear_wallpaper_targeted(output)
                .map_err(service_err_to_host)?,
        };
        self.dispatcher.dispatch(ShellAction::ReloadTheme);
        Ok(json!({
            "ok": true,
            "wallpaper": next.tokens.wallpaper,
            "mode": next.wallpaper_config.mode.as_str(),
            "preset": next.active_preset,
        }))
    }

    fn set_background(&self, params: &Value) -> HostResult<Value> {
        let path = extract_str(params, &["path", "wallpaper", "file"]).ok_or_else(|| {
            HostError::InvalidArgument("theme.set_background requires image path".to_owned())
        })?;
        let fit = extract_background_fit(params);
        let output = extract_background_output(params);
        let mode = extract_background_mode(params);
        let next = match self.try_compositor_wallpaper_ipc(WallpaperCommand::Set {
            path: path.to_owned(),
            fit: fit.map(|f| f.as_str().to_owned()),
            output: output.map(str::to_owned),
            mode: mode.map(|m| m.as_str().to_owned()),
        })? {
            Some(snap) => snap,
            None => self
                .hub
                .set_wallpaper_targeted(path, fit, output, mode)
                .map_err(service_err_to_host)?,
        };
        self.dispatcher.dispatch(ShellAction::ReloadTheme);
        Ok(json!({
            "ok": true,
            "wallpaper": next.tokens.wallpaper,
            "fit": next.tokens.wallpaper_fit.as_str(),
            "mode": next.wallpaper_config.mode.as_str(),
            "preset": next.active_preset,
        }))
    }

    fn next_background(&self) -> HostResult<Value> {
        let next = self.hub.cycle_wallpaper(1).map_err(service_err_to_host)?;
        self.dispatcher.dispatch(ShellAction::ReloadTheme);
        Ok(json!({
            "ok": true,
            "wallpaper": next.tokens.wallpaper,
            "fit": next.tokens.wallpaper_fit.as_str(),
            "preset": next.active_preset,
        }))
    }

    fn wallpaper_dirs_info(&self) -> Value {
        let dirs: Vec<String> = self
            .hub
            .wallpaper_dirs()
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let user_dirs: Vec<String> = self
            .hub
            .user_wallpaper_dirs()
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let primary_dir = user_dirs.first().cloned();
        let can_open_folder = primary_dir.is_some();
        let can_choose_image = can_open_folder
            && !self.offline_io_sandbox
            && kylver_services::has_session_bus_env()
            && self
                .try_block_on_timeout(
                    std::time::Duration::from_millis(500),
                    "theme.wallpaper_dirs",
                    kylver_services::file_chooser_available(),
                )
                .unwrap_or(false);
        json!({
            "dirs": dirs,
            "user_dirs": user_dirs,
            "primary_dir": primary_dir,
            "can_choose_image": can_choose_image,
            "can_open_folder": can_open_folder,
        })
    }

    fn open_wallpaper_folder(&self) -> HostResult<Value> {
        let dir = self.hub.primary_wallpaper_dir().ok_or_else(|| {
            HostError::OperationFailed("no user wallpaper directory configured".to_owned())
        })?;
        std::fs::create_dir_all(&dir).map_err(|err| {
            HostError::OperationFailed(format!(
                "failed to create wallpaper directory {}: {err}",
                dir.display()
            ))
        })?;
        let dir_str = dir.to_string_lossy().into_owned();
        self.dispatcher
            .dispatch(ShellAction::OpenFile(dir_str.clone()));
        Ok(json!({ "ok": true, "path": dir_str }))
    }

    fn choose_wallpaper_image(&self) -> HostResult<Value> {
        if self.hub.primary_wallpaper_dir().is_none() {
            return Ok(json!({ "ok": false, "reason": "no_wallpaper_dir" }));
        }
        if self.offline_io_sandbox || !kylver_services::has_session_bus_env() {
            return Ok(json!({ "ok": false, "reason": "portal_unavailable" }));
        }
        if self
            .choosing_wallpaper
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(json!({ "ok": false, "reason": "already_open" }));
        }

        let seq = self.file_chooser_counter.fetch_add(1, Ordering::Relaxed);
        let job = WallpaperChooserJob {
            hub: self.hub.clone(),
            weak_ext: self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            dispatcher: self.dispatcher.clone(),
            flag: Arc::clone(&self.choosing_wallpaper),
            token: format!("kylver_wp_{}_{seq}", std::process::id()),
        };
        self.hub.spawn_task(run_wallpaper_file_chooser(job));
        Ok(json!({ "ok": true, "started": true }))
    }

    fn prefetch_thumbnails(&self, params: &Value) -> HostResult<Value> {
        let (paths, max_px) = extract_prefetch_args(params);
        let queued = paths.len();
        if queued > 0 {
            let weak_ext = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let dispatcher = self.dispatcher.clone();
            self.hub
                .prefetch_wallpaper_thumbnails(paths, max_px, move |ready| {
                    if let Some(ext_arc) = weak_ext.as_ref().and_then(Weak::upgrade) {
                        let payload = json!({
                            "source_path": ready.source_path.to_string_lossy(),
                            "thumbnail_path": ready.thumbnail_path.to_string_lossy(),
                        });
                        notify_theme_event(&ext_arc, &dispatcher, "theme.thumbnail_ready", payload);
                    }
                });
        }
        Ok(json!({ "ok": true, "queued": queued }))
    }

    fn set_text_size(&self, params: &Value) -> HostResult<Value> {
        let px_f64 = extract_f64(params, &["size", "px", "base_size", "value"])
            .filter(|v| v.is_finite())
            .ok_or_else(|| {
                HostError::InvalidArgument(
                    "theme.set_text_size requires finite numeric px size".to_owned(),
                )
            })?;
        let next = self
            .hub
            .set_text_size(px_f64 as f32)
            .map_err(service_err_to_host)?;
        self.dispatcher.dispatch(ShellAction::ReloadTheme);
        Ok(json!({
            "ok": true,
            "base_size": next.tokens.typography.base_size,
            "revision": next.revision,
        }))
    }
}

struct ResetFlagGuard(Arc<AtomicBool>);

impl Drop for ResetFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct WallpaperChooserJob {
    hub: kylver_services::ServiceHub,
    weak_ext: Option<Weak<Mutex<ExtensionManager>>>,
    dispatcher: ShellDispatcher,
    flag: Arc<AtomicBool>,
    token: String,
}

async fn run_wallpaper_file_chooser(job: WallpaperChooserJob) {
    let _reset = ResetFlagGuard(job.flag);
    let picked = match kylver_services::choose_wallpaper_image_via_portal(&job.token).await {
        Ok(Some(path)) => path,
        Ok(None) => return,
        Err(err) => {
            tracing::warn!(target: LOG_TARGET, error = %err, "wallpaper file chooser failed");
            return;
        }
    };
    let import_hub = job.hub.clone();
    let dest = match job
        .hub
        .spawn_blocking(move || import_hub.import_wallpaper(&picked))
        .await
    {
        Ok(Ok(path)) => path,
        Ok(Err(err)) => {
            tracing::warn!(target: LOG_TARGET, error = %err, "failed to import chosen wallpaper");
            return;
        }
        Err(err) => {
            tracing::warn!(target: LOG_TARGET, error = %err, "wallpaper import task failed");
            return;
        }
    };
    if let Some(ext_arc) = job.weak_ext.as_ref().and_then(Weak::upgrade) {
        let payload = json!({ "path": dest.to_string_lossy() });
        notify_theme_event(
            &ext_arc,
            &job.dispatcher,
            "theme.wallpaper_imported",
            payload,
        );
    }
}

fn notify_theme_event(
    ext_arc: &Mutex<ExtensionManager>,
    dispatcher: &ShellDispatcher,
    topic: &str,
    payload: Value,
) {
    let handles = match catch_unwind(AssertUnwindSafe(|| {
        let mgr = ext_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mgr.extension_handles()
    })) {
        Ok(list) => list,
        Err(err_payload) => {
            tracing::error!(target: LOG_TARGET,
                panic = %panic_payload_message(err_payload.as_ref()),
                topic,
                "isolated panic reading extension handles for theme event"
            );
            return;
        }
    };
    super::service_events::fan_out_event(&handles, topic, &payload, dispatcher);
}

fn extract_background_query(params: &Value) -> (Option<&str>, bool) {
    let target = match params {
        Value::Array(arr) => arr.first().unwrap_or(params),
        other => other,
    };
    if let Some(s) = target.as_str() {
        return (Some(s), false);
    }
    if let Some(obj) = target.as_object() {
        let theme = obj
            .get("theme")
            .or_else(|| obj.get("preset"))
            .and_then(Value::as_str);
        let all = obj
            .get("all_themes")
            .or_else(|| obj.get("all"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        return (theme, all);
    }
    (None, false)
}

fn extract_background_fit(params: &Value) -> Option<kylver_services::WallpaperFit> {
    let raw = if let Some(obj) = params.as_object() {
        obj.get("fit").and_then(Value::as_str)
    } else if let Some(arr) = params.as_array() {
        match arr.get(1) {
            Some(Value::String(s)) => Some(s.as_str()),
            Some(Value::Object(opts)) => opts.get("fit").and_then(Value::as_str),
            _ => None,
        }
    } else {
        None
    };
    raw.and_then(kylver_services::WallpaperFit::parse_str)
}

fn extract_background_output(params: &Value) -> Option<&str> {
    if let Some(obj) = params.as_object() {
        return obj
            .get("output")
            .or_else(|| obj.get("output_name"))
            .or_else(|| obj.get("monitor"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
    }
    if let Some(arr) = params.as_array() {
        if let Some(opts) = arr.get(1).and_then(Value::as_object) {
            return opts
                .get("output")
                .or_else(|| opts.get("monitor"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
        }
        return arr
            .get(2)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
    }
    None
}

fn extract_background_mode(params: &Value) -> Option<kylver_services::WallpaperMode> {
    let raw = if let Some(obj) = params.as_object() {
        obj.get("mode").and_then(Value::as_str)
    } else if let Some(arr) = params.as_array() {
        if let Some(opts) = arr.get(1).and_then(Value::as_object) {
            opts.get("mode").and_then(Value::as_str)
        } else {
            arr.get(3).and_then(Value::as_str)
        }
    } else {
        None
    };
    raw.and_then(kylver_services::WallpaperMode::parse_str)
}

fn extract_prefetch_args(params: &Value) -> (Vec<PathBuf>, u32) {
    let (paths, px) = match params {
        Value::Object(obj) => (
            obj.get("paths").and_then(Value::as_array),
            obj.get("max_px"),
        ),
        Value::Array(arr) => match arr.first().and_then(Value::as_array) {
            Some(paths) => (Some(paths), arr.get(1)),
            None => (Some(arr), None),
        },
        _ => (None, None),
    };
    let paths = paths
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .collect();
    let max_px = px
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(960);
    (paths, max_px)
}

fn theme_slug(params: &Value) -> Option<&str> {
    extract_str(params, &["slug", "preset", "name", "theme"])
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_theme_preview_slug(params: &Value) -> HostResult<Option<String>> {
    let raw = match params {
        Value::Null => return Ok(None),
        Value::String(s) => {
            let trimmed = s.trim();
            return Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()));
        }
        Value::Array(arr) => match arr.first() {
            None | Some(Value::Null) => return Ok(None),
            Some(v) => v,
        },
        Value::Object(map) => {
            if map.is_empty() {
                return Ok(None);
            }
            match ["slug", "preset", "name", "theme"]
                .iter()
                .find_map(|k| map.get(*k))
            {
                None | Some(Value::Null) => return Ok(None),
                Some(v) => v,
            }
        }
        other => other,
    };
    match raw {
        Value::Null => Ok(None),
        Value::String(s) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        other => Err(HostError::InvalidArgument(format!(
            "theme.preview_colors expects optional string slug, got {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_services::WallpaperFit;

    #[test]
    fn extract_background_fit_reads_object_string_and_array_opts_table() {
        assert_eq!(
            extract_background_fit(&json!({ "path": "/wp/a.png", "fit": "contain" })),
            Some(WallpaperFit::Contain)
        );
        assert_eq!(
            extract_background_fit(&json!(["/wp/a.png", "stretch"])),
            Some(WallpaperFit::Stretch)
        );
        assert_eq!(
            extract_background_fit(&json!([
                "/wp/a.png",
                { "fit": "contain", "output": "DP-1" }
            ])),
            Some(WallpaperFit::Contain)
        );
        assert_eq!(
            extract_background_fit(&json!(["/wp/a.png", { "output": "DP-1" }])),
            None
        );
    }
}
