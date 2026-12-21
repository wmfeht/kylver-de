// SPDX-License-Identifier: MIT

//! Theme, decorations and wallpaper commands.

use std::sync::Arc;

use kylver_protocol::ipc::{ControlResponse, DecorationCommand, ThemeCommand, WallpaperCommand};
use kylver_tokens::{ThemeSnapshot, WallpaperFit, WallpaperMode};
use serde_json::json;

use super::{dispatch::DispatchOutcome, shell::relay};
use crate::state::KylverState;

pub(super) fn theme(state: &mut KylverState, command: ThemeCommand) -> ControlResponse {
    match command {
        ThemeCommand::Get => {
            let snap = state.theme_store.snapshot();
            ControlResponse::ok_data(
                "theme",
                json!({
                    "tokens": snap.tokens,
                    "active_preset": snap.active_preset,
                    "revision": snap.revision,
                }),
            )
        }
        ThemeCommand::List => {
            let snap = state.theme_store.snapshot();
            ControlResponse::ok_data(
                "themes",
                json!({
                    "themes": state.theme_store.available_themes(),
                    "active": snap.active_preset,
                }),
            )
        }
        ThemeCommand::Reload => {
            let snap = state.reload_theme();
            ControlResponse::ok_data(
                format!(
                    "Theme reloaded ({}, rev {})",
                    snap.tokens.name, snap.revision
                ),
                json!({
                    "name": snap.tokens.name,
                    "active_preset": snap.active_preset,
                    "revision": snap.revision,
                }),
            )
        }
        ThemeCommand::Set { name } => match state.set_theme_preset(&name) {
            Ok(snap) => ControlResponse::ok_data(
                format!("Theme set to {}", snap.tokens.name),
                json!({
                    "name": snap.tokens.name,
                    "active_preset": snap.active_preset,
                    "revision": snap.revision,
                }),
            ),
            Err(err) => ControlResponse::err(err),
        },
        ThemeCommand::Roundness { percent } => {
            let snap = state.set_theme_roundness(percent);
            let roundness_percent = (snap.tokens.roundness * 100.0).round() as u16;
            ControlResponse::ok_data(
                format!("Theme roundness set to {roundness_percent}%"),
                json!({
                    "roundness_percent": roundness_percent,
                    "roundness": snap.tokens.roundness,
                    "revision": snap.revision,
                }),
            )
        }
    }
}

pub(super) fn decoration(state: &mut KylverState, command: DecorationCommand) -> ControlResponse {
    match command {
        DecorationCommand::Get => ControlResponse::ok_data(
            "decoration",
            json!({
                "active_decoration": state.decoration_registry.active_id(),
                "loaded": state.decoration_registry.is_plugin_loaded(),
                "revision": state.decoration_registry.revision(),
            }),
        ),
        DecorationCommand::List => ControlResponse::ok_data(
            "decorations",
            json!({
                "decorations": state.decoration_registry.ordered_decoration_ids(),
                "active": state.decoration_registry.active_id(),
            }),
        ),
        DecorationCommand::Set { id } => match state.set_decoration_pack(&id) {
            Ok(canonical) => ControlResponse::ok_data(
                format!("Decoration set to {canonical}"),
                json!({
                    "active_decoration": canonical,
                    "revision": state.decoration_registry.revision(),
                }),
            ),
            Err(err) => ControlResponse::err(err),
        },
        DecorationCommand::Reload => {
            state.reload_decorations();
            ControlResponse::ok_data(
                format!(
                    "Decorations reloaded ({}, rev {})",
                    state.decoration_registry.active_id(),
                    state.decoration_registry.revision()
                ),
                json!({
                    "active_decoration": state.decoration_registry.active_id(),
                    "decorations": state.decoration_registry.ordered_decoration_ids(),
                    "revision": state.decoration_registry.revision(),
                }),
            )
        }
    }
}

pub(super) fn wallpaper(state: &mut KylverState, command: WallpaperCommand) -> DispatchOutcome {
    match command {
        WallpaperCommand::Get => DispatchOutcome::Immediate(ControlResponse::ok_data(
            "wallpaper",
            state.wallpaper_status_json(),
        )),
        WallpaperCommand::List { all } => list_wallpapers(state, all),
        WallpaperCommand::Set {
            path,
            fit,
            output,
            mode,
        } => set_wallpaper(
            state,
            &path,
            fit.as_deref(),
            output.as_deref(),
            mode.as_deref(),
        ),
        WallpaperCommand::Mode { mode } => match WallpaperMode::parse_str(&mode) {
            Some(parsed) => {
                let snap = state.set_wallpaper_mode(parsed);
                DispatchOutcome::Immediate(ControlResponse::ok_data(
                    format!(
                        "Wallpaper mode set to {}",
                        snap.wallpaper_config.mode.as_str()
                    ),
                    state.wallpaper_status_json(),
                ))
            }
            None => DispatchOutcome::Immediate(ControlResponse::err(format!(
                "unknown wallpaper mode `{mode}` (expected same, per-monitor, or span)"
            ))),
        },
        WallpaperCommand::Next { output } => {
            let res = state.cycle_wallpaper_targeted(1, output.as_deref());
            wallpaper_result(state, res, output.as_deref(), "none")
        }
        WallpaperCommand::Prev { output } => {
            let res = state.cycle_wallpaper_targeted(-1, output.as_deref());
            wallpaper_result(state, res, output.as_deref(), "none")
        }
        WallpaperCommand::Clear { output } => {
            match state.clear_wallpaper_targeted(output.as_deref()) {
                Ok(_) => DispatchOutcome::Immediate(ControlResponse::ok_data(
                    match output.as_deref() {
                        Some(out) => format!("Wallpaper cleared for {out}"),
                        None => "Wallpaper cleared".to_owned(),
                    },
                    state.wallpaper_status_json(),
                )),
                Err(err) => DispatchOutcome::Immediate(ControlResponse::err(err)),
            }
        }
        WallpaperCommand::Picker => relay(
            state,
            "luau-modal",
            "toggle",
            &["kylver.wallpaper-picker".to_owned()],
        ),
    }
}

fn list_wallpapers(state: &KylverState, all: bool) -> DispatchOutcome {
    let snap = state.theme_store.snapshot();
    let active = snap.tokens.wallpaper.as_deref();
    let entries: Vec<serde_json::Value> = state
        .list_wallpapers(all)
        .into_iter()
        .map(|entry| {
            let path_str = entry.path.to_string_lossy().into_owned();
            let is_active = active.is_some_and(|a| a == path_str);
            json!({
                "path": path_str,
                "filename": entry.filename,
                "label": entry.label,
                "theme_slug": entry.theme_slug,
                "is_user": entry.is_user,
                "is_active": is_active,
            })
        })
        .collect();
    DispatchOutcome::Immediate(ControlResponse::ok_data(
        "wallpapers",
        json!({
            "wallpapers": entries,
            "active": snap.tokens.wallpaper,
            "mode": snap.wallpaper_config.mode.as_str(),
            "theme": snap.active_preset,
        }),
    ))
}

fn set_wallpaper(
    state: &mut KylverState,
    path: &str,
    fit: Option<&str>,
    output: Option<&str>,
    mode: Option<&str>,
) -> DispatchOutcome {
    let parsed_fit = match fit {
        Some(raw) => match WallpaperFit::parse_str(raw) {
            Some(f) => Some(f),
            None => {
                return DispatchOutcome::Immediate(ControlResponse::err(format!(
                    "unknown wallpaper fit mode `{raw}` (expected cover, contain, stretch, or center)"
                )));
            }
        },
        None => None,
    };
    let parsed_mode = match mode {
        Some(raw) => match WallpaperMode::parse_str(raw) {
            Some(m) => Some(m),
            None => {
                return DispatchOutcome::Immediate(ControlResponse::err(format!(
                    "unknown wallpaper mode `{raw}` (expected same, per-monitor, or span)"
                )));
            }
        },
        None => None,
    };

    let res = state.set_wallpaper_targeted(path, parsed_fit, output, parsed_mode);
    wallpaper_result(state, res, output, path)
}

fn resolved_wallpaper_message(
    snap: &ThemeSnapshot,
    data: &serde_json::Value,
    target_output: Option<&str>,
    focused_output: Option<&str>,
    fallback: &str,
) -> (String, String) {
    let trimmed = target_output.map(str::trim).filter(|s| !s.is_empty());
    let is_all = trimmed.is_some_and(|s| s.eq_ignore_ascii_case("all"));
    let resolved_output = match trimmed {
        Some(_) if is_all => None,
        Some(name) => Some(name),
        None if snap.wallpaper_config.mode == WallpaperMode::PerMonitor => {
            focused_output.map(str::trim).filter(|s| !s.is_empty())
        }
        None => None,
    };
    if let Some(name) = resolved_output
        && let Some(out_path) = data
            .get("outputs")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| {
                arr.iter().find(|entry| {
                    entry
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
                })
            })
            .and_then(|entry| entry.get("path"))
            .and_then(serde_json::Value::as_str)
    {
        return (
            format!("Wallpaper set on {name} to {out_path}"),
            out_path.to_owned(),
        );
    }
    if !is_all && snap.wallpaper_config.mode == WallpaperMode::Span {
        let path = data
            .get("span")
            .and_then(|s| s.get("path"))
            .and_then(serde_json::Value::as_str)
            .or(snap.tokens.wallpaper.as_deref())
            .unwrap_or(fallback);
        return (format!("Span wallpaper set to {path}"), path.to_owned());
    }
    let path = snap.tokens.wallpaper.as_deref().unwrap_or(fallback);
    (format!("Wallpaper set to {path}"), path.to_owned())
}

fn wallpaper_result(
    state: &KylverState,
    result: Result<Arc<ThemeSnapshot>, String>,
    target_output: Option<&str>,
    fallback: &str,
) -> DispatchOutcome {
    match result {
        Ok(snap) => {
            let mut data = state.wallpaper_status_json();
            let focused_name = state
                .outputs
                .get(state.core.focused_output())
                .map(|out| out.info.name.as_str());
            let (message, reported_path) =
                resolved_wallpaper_message(&snap, &data, target_output, focused_name, fallback);
            if let Some(obj) = data.as_object_mut() {
                obj.entry("wallpaper")
                    .or_insert_with(|| json!(reported_path));
            }
            DispatchOutcome::Immediate(ControlResponse::ok_data(message, data))
        }
        Err(err) => DispatchOutcome::Immediate(ControlResponse::err(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolved_wallpaper_message_reports_target_output_and_span_paths() {
        let mut tokens = kylver_tokens::SemanticTokens::dark_default();
        tokens.wallpaper = Some("/wp/default.png".to_owned());
        let mut snap = ThemeSnapshot {
            tokens,
            revision: 1,
            active_preset: "kylver-dark".to_owned(),
            wallpaper_config: kylver_tokens::ThemeWallpaperSelection {
                mode: WallpaperMode::PerMonitor,
                ..kylver_tokens::ThemeWallpaperSelection::default()
            },
        };
        let data = json!({
            "span": { "path": "/wp/span.png", "fit": "cover" },
            "outputs": [
                { "name": "DP-1", "path": "/wp/dp1.png" },
                { "name": "DP-2", "path": "/wp/default.png" },
            ]
        });
        assert_eq!(
            resolved_wallpaper_message(&snap, &data, Some("DP-1"), Some("DP-2"), "/wp/fb.png"),
            (
                "Wallpaper set on DP-1 to /wp/dp1.png".to_owned(),
                "/wp/dp1.png".to_owned()
            )
        );
        assert_eq!(
            resolved_wallpaper_message(&snap, &data, None, Some("DP-1"), "/wp/fb.png"),
            (
                "Wallpaper set on DP-1 to /wp/dp1.png".to_owned(),
                "/wp/dp1.png".to_owned()
            )
        );
        assert_eq!(
            resolved_wallpaper_message(&snap, &data, Some("all"), Some("DP-1"), "/wp/fb.png"),
            (
                "Wallpaper set to /wp/default.png".to_owned(),
                "/wp/default.png".to_owned()
            )
        );
        snap.wallpaper_config.mode = WallpaperMode::Span;
        assert_eq!(
            resolved_wallpaper_message(&snap, &data, None, Some("DP-1"), "/wp/fb.png"),
            (
                "Span wallpaper set to /wp/span.png".to_owned(),
                "/wp/span.png".to_owned()
            )
        );
        assert_eq!(
            resolved_wallpaper_message(&snap, &data, Some("all"), Some("DP-1"), "/wp/fb.png"),
            (
                "Wallpaper set to /wp/default.png".to_owned(),
                "/wp/default.png".to_owned()
            )
        );
    }
}
