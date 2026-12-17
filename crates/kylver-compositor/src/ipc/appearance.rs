// SPDX-License-Identifier: MIT

//! Theme, decorations and wallpaper commands.

use std::sync::Arc;

use kylver_protocol::ipc::{ControlResponse, DecorationCommand, ThemeCommand, WallpaperCommand};
use kylver_tokens::{ThemeSnapshot, WallpaperFit};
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
        WallpaperCommand::Get => {
            let snap = state.theme_store.snapshot();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                "wallpaper",
                json!({
                    "wallpaper": snap.tokens.wallpaper,
                    "fit": snap.tokens.wallpaper_fit.as_str(),
                    "theme": snap.active_preset,
                    "revision": snap.revision,
                }),
            ))
        }

        WallpaperCommand::List { all } => list_wallpapers(state, all),
        WallpaperCommand::Set { path, fit } => set_wallpaper(state, &path, fit.as_deref()),
        WallpaperCommand::Next => wallpaper_result(state.cycle_wallpaper(1), "none"),
        WallpaperCommand::Prev => wallpaper_result(state.cycle_wallpaper(-1), "none"),
        WallpaperCommand::Clear => {
            let snap = state.clear_wallpaper();
            DispatchOutcome::Immediate(ControlResponse::ok_data(
                "Wallpaper cleared",
                json!({
                    "wallpaper": snap.tokens.wallpaper,
                    "theme": snap.active_preset,
                    "revision": snap.revision,
                }),
            ))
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
            "theme": snap.active_preset,
        }),
    ))
}

fn set_wallpaper(state: &mut KylverState, path: &str, fit: Option<&str>) -> DispatchOutcome {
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

    wallpaper_result(state.set_wallpaper(path, parsed_fit), path)
}

fn wallpaper_result(result: Result<Arc<ThemeSnapshot>, String>, fallback: &str) -> DispatchOutcome {
    match result {
        Ok(snap) => DispatchOutcome::Immediate(ControlResponse::ok_data(
            format!(
                "Wallpaper set to {}",
                snap.tokens.wallpaper.as_deref().unwrap_or(fallback)
            ),
            json!({
                "wallpaper": snap.tokens.wallpaper,
                "fit": snap.tokens.wallpaper_fit.as_str(),
                "theme": snap.active_preset,
                "revision": snap.revision,
            }),
        )),
        Err(err) => DispatchOutcome::Immediate(ControlResponse::err(err)),
    }
}
