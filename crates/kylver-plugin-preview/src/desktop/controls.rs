// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_luau::desktop::DesktopValue;
use rune::{El, el, row, text};
use serde_json::{Value, json};

use super::fixture::WallpaperBackdrop;
use super::host::{DesktopPreviewHost, DesktopPreviewInit};
use super::inspector::desktop_inspector_panel;
use super::scene_view::{SceneRenderOpts, lower_desktop_scene, wallpaper_backdrop_el};
use crate::cli::CliConfig;
use crate::detect::DetectedPlugin;
use crate::host::{PreviewApp, PreviewBackend};
use crate::state::{DiagnosticReport, PreviewAction, PreviewEffect, PreviewUiState};
use crate::view::{dispatch_ui_action, toolbar_btn};

pub fn try_parse_desktop_flag(
    cfg: &mut CliConfig,
    flag: &str,
    args: &mut impl Iterator<Item = String>,
) -> anyhow::Result<bool> {
    let mut need = || {
        args.next()
            .ok_or_else(|| anyhow::anyhow!("{flag} requires a value"))
    };
    match flag {
        "--freeze" => cfg.desktop_freeze = true,
        "--show-hit-regions" => cfg.desktop_show_hit_regions = true,
        "--show-mesh-points" => cfg.desktop_show_mesh_points = true,
        "--wallpaper" => {
            let raw = need()?;
            let wp = WallpaperBackdrop::parse(&raw).ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown --wallpaper `{raw}` (expected: midnight, dusk, light, checker, solid)"
                )
            })?;
            cfg.desktop_wallpaper = Some(wp.as_str().to_owned());
        }
        "--unix-time" => {
            let raw = need()?;
            cfg.desktop_unix_time = Some(
                raw.parse::<i64>()
                    .map_err(|e| anyhow::anyhow!("invalid --unix-time `{raw}`: {e}"))?,
            );
        }
        "--advance-ms" => {
            let raw = need()?;
            cfg.desktop_advance_ms = Some(
                raw.parse::<u64>()
                    .map_err(|e| anyhow::anyhow!("invalid --advance-ms `{raw}`: {e}"))?,
            );
        }
        "--trace-out" => cfg.trace_out = Some(std::path::PathBuf::from(need()?)),
        _ => return Ok(false),
    }
    Ok(true)
}

pub fn init_desktop_backend(
    plugin: &DetectedPlugin,
    ui: &mut PreviewUiState,
    cli: &CliConfig,
    tokens: &kylver_tokens::SemanticTokens,
) -> (DesktopPreviewHost, Option<DiagnosticReport>) {
    let mut desktop_host = DesktopPreviewHost::new(DesktopPreviewInit {
        plugin_dir: plugin.dir.clone(),
        plugin_id: plugin.id.clone(),
        tokens: tokens.clone(),
        active_preset: ui.active_preset().to_owned(),
        scale: ui.scale,
    });
    if let Some(ref raw_wp) = cli.desktop_wallpaper
        && let Some(wp) = WallpaperBackdrop::parse(raw_wp)
    {
        desktop_host.set_wallpaper(wp);
    }
    if let Some(unix_s) = cli.desktop_unix_time {
        desktop_host.set_unix_time(unix_s);
    }
    if cli.desktop_freeze {
        ui.desktop_frozen = true;
        desktop_host.set_frozen(true);
    }
    ui.desktop_show_hit_regions = cli.desktop_show_hit_regions;
    ui.desktop_show_mesh_points = cli.desktop_show_mesh_points;
    if let Some(ms) = cli.desktop_advance_ms {
        let _ = desktop_host.advance_time_ms(ms);
    }
    let diag = desktop_host.diagnostic().cloned();
    (desktop_host, diag)
}

pub fn execute_desktop_effect(
    desktop: &mut DesktopPreviewHost,
    ui: &mut PreviewUiState,
    effect: PreviewEffect,
) {
    match effect {
        PreviewEffect::DesktopStep => {
            let _ = desktop.step_one_message();
            ui.status_line = Some(format!("Stepped to {}ms", desktop.now_ms()));
        }
        PreviewEffect::DesktopAdvanceMs(ms) => {
            let _ = desktop.advance_time_ms(ms);
            ui.status_line = Some(format!("Clock at {}ms", desktop.now_ms()));
        }
        PreviewEffect::DesktopSetFrozen(frozen) => {
            desktop.set_frozen(frozen);
            ui.status_line = Some(if frozen {
                "Animations frozen".to_owned()
            } else {
                "Animations resumed".to_owned()
            });
        }
        PreviewEffect::DesktopCycleWallpaper => {
            let next = desktop.fixture.wallpaper.next();
            desktop.set_wallpaper(next);
            ui.status_line = Some(format!("Backdrop: {}", next.as_str()));
        }
        PreviewEffect::DesktopCyclePermission(rule_id) => {
            desktop.cycle_permission(&rule_id);
            let outcome = desktop
                .fixture
                .permissions
                .get(&rule_id)
                .copied()
                .map_or("pending", super::fixture::PermissionOutcome::as_str);
            ui.status_line = Some(format!("Permission {rule_id}: {outcome}"));
        }
        PreviewEffect::DesktopExportTrace => {
            ui.status_line = Some(match desktop.export_sanitized_trace() {
                Ok(_) => format!("Trace sanitized ({} steps)", desktop.timeline().len()),
                Err(err) => format!("Trace export failed: {err}"),
            });
        }
        _ => {}
    }
}

pub fn update_desktop_action(
    state: &mut PreviewUiState,
    action: &PreviewAction,
) -> Option<Vec<PreviewEffect>> {
    match action {
        PreviewAction::DesktopStep => Some(vec![PreviewEffect::DesktopStep]),
        PreviewAction::DesktopAdvanceMs(ms) => Some(vec![PreviewEffect::DesktopAdvanceMs(*ms)]),
        PreviewAction::DesktopToggleFreeze => {
            state.desktop_frozen = !state.desktop_frozen;
            Some(vec![PreviewEffect::DesktopSetFrozen(state.desktop_frozen)])
        }
        PreviewAction::DesktopToggleHitRegions => {
            state.desktop_show_hit_regions = !state.desktop_show_hit_regions;
            Some(Vec::new())
        }
        PreviewAction::DesktopToggleMeshPoints => {
            state.desktop_show_mesh_points = !state.desktop_show_mesh_points;
            Some(Vec::new())
        }
        PreviewAction::DesktopToggleInspector => {
            state.desktop_show_inspector = !state.desktop_show_inspector;
            Some(Vec::new())
        }
        PreviewAction::DesktopCycleWallpaper => Some(vec![PreviewEffect::DesktopCycleWallpaper]),
        PreviewAction::DesktopCyclePermission(rule_id) => {
            Some(vec![PreviewEffect::DesktopCyclePermission(rule_id.clone())])
        }
        PreviewAction::DesktopExportTrace => Some(vec![PreviewEffect::DesktopExportTrace]),
        _ => None,
    }
}

pub fn parse_desktop_action(
    name: &str,
    param: Option<&str>,
) -> Option<Result<PreviewAction, String>> {
    match name {
        "desktop_step" => Some(Ok(PreviewAction::DesktopStep)),
        "desktop_advance" => Some(
            param
                .unwrap_or("1000")
                .parse::<u64>()
                .map(PreviewAction::DesktopAdvanceMs)
                .map_err(|_| "invalid advance ms".to_owned()),
        ),
        "desktop_toggle_freeze" => Some(Ok(PreviewAction::DesktopToggleFreeze)),
        "desktop_toggle_hits" => Some(Ok(PreviewAction::DesktopToggleHitRegions)),
        "desktop_toggle_mesh" => Some(Ok(PreviewAction::DesktopToggleMeshPoints)),
        "desktop_toggle_inspector" => Some(Ok(PreviewAction::DesktopToggleInspector)),
        "desktop_cycle_wallpaper" => Some(Ok(PreviewAction::DesktopCycleWallpaper)),
        "desktop_cycle_perm" => Some(
            param
                .ok_or_else(|| "desktop_cycle_perm requires a rule id".to_owned())
                .map(|id| PreviewAction::DesktopCyclePermission(id.to_owned())),
        ),
        "desktop_export_trace" => Some(Ok(PreviewAction::DesktopExportTrace)),
        _ => None,
    }
}

pub fn handle_desktop_command(
    app: &mut PreviewApp,
    action: &str,
    args: &[String],
) -> Option<Result<Value, String>> {
    match action {
        "desktop_activate" => Some(run_activate(app, args)),
        "desktop_service" => Some(run_service(app, args)),
        "desktop_trace_json" => Some(run_trace_json(app)),
        _ => None,
    }
}

fn run_activate(app: &mut PreviewApp, args: &[String]) -> Result<Value, String> {
    let node = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| "desktop_activate requires node key".to_owned())?;
    let PreviewBackend::Desktop(desktop) = &mut app.backend else {
        return Err("desktop_activate requires a desktop widget".to_owned());
    };
    desktop
        .activate_node(node, args.get(1).map(String::as_str))
        .map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true }))
}

fn run_service(app: &mut PreviewApp, args: &[String]) -> Result<Value, String> {
    let source = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| "desktop_service requires source".to_owned())?;
    let available = args
        .get(1)
        .and_then(|s| s.parse::<bool>().ok())
        .unwrap_or(true);
    let raw_val = args.get(2).map_or("null", String::as_str);
    let json_val: Value =
        serde_json::from_str(raw_val).map_err(|e| format!("invalid JSON: {e}"))?;
    let dv = DesktopValue::from_json(&json_val)
        .ok_or_else(|| "value cannot be converted to DesktopValue".to_owned())?;
    let PreviewBackend::Desktop(desktop) = &mut app.backend else {
        return Err("desktop_service requires a desktop widget".to_owned());
    };
    desktop
        .deliver_service_sample(source, available, dv)
        .map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true }))
}

fn run_trace_json(app: &PreviewApp) -> Result<Value, String> {
    let PreviewBackend::Desktop(desktop) = &app.backend else {
        return Err("desktop_trace_json requires a desktop widget".to_owned());
    };
    desktop.export_sanitized_trace().map_err(|e| e.to_string())
}

#[must_use]
pub fn desktop_stage_view(app: &PreviewApp, desktop: &DesktopPreviewHost, look: &KylverLook) -> El {
    let backdrop = wallpaper_backdrop_el(desktop.fixture.wallpaper, look);
    let content = match desktop.instance() {
        Some(inst) => lower_desktop_scene(
            inst.scene(),
            SceneRenderOpts {
                look,
                cache: desktop.cache(),
                tracks: desktop.tracks(),
                now_ms: desktop.now_ms(),
                scale: app.ui.scale,
                frozen: app.ui.desktop_frozen,
                show_hit_regions: app.ui.desktop_show_hit_regions,
                show_mesh_points: app.ui.desktop_show_mesh_points,
            },
        ),
        None => text("No desktop widget scene loaded").color(look.text_strong),
    };
    let canvas_area = el()
        .key("desktop-stage-canvas")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(backdrop)
        .child(
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .center()
                .child(content),
        );
    let mut stage = row()
        .key("preview-desktop-stage")
        .w_full()
        .h_full()
        .child(canvas_area);
    if app.ui.desktop_show_inspector {
        stage = stage.child(desktop_inspector_panel(desktop, look));
    }
    stage
}

#[must_use]
pub fn desktop_toolbar_controls(bar: El, app: &PreviewApp, look: &KylverLook) -> El {
    let ui = &app.ui;
    bar.child(toolbar_btn(
        "toolbar-desktop-step",
        "Step",
        Some(IconName::Play),
        false,
        look,
        |host| dispatch_ui_action(host, "desktop_step", None),
    ))
    .child(toolbar_btn(
        "toolbar-desktop-advance",
        "+1s",
        None,
        false,
        look,
        |host| dispatch_ui_action(host, "desktop_advance", Some("1000".to_owned())),
    ))
    .child(toolbar_btn(
        "toolbar-desktop-freeze",
        "Freeze",
        Some(IconName::Pause),
        ui.desktop_frozen,
        look,
        |host| dispatch_ui_action(host, "desktop_toggle_freeze", None),
    ))
    .child(toolbar_btn(
        "toolbar-desktop-hits",
        "Hit Regions",
        None,
        ui.desktop_show_hit_regions,
        look,
        |host| dispatch_ui_action(host, "desktop_toggle_hits", None),
    ))
    .child(toolbar_btn(
        "toolbar-desktop-mesh",
        "Mesh Points",
        None,
        ui.desktop_show_mesh_points,
        look,
        |host| dispatch_ui_action(host, "desktop_toggle_mesh", None),
    ))
    .child(toolbar_btn(
        "toolbar-desktop-backdrop",
        "Backdrop",
        None,
        false,
        look,
        |host| dispatch_ui_action(host, "desktop_cycle_wallpaper", None),
    ))
    .child(toolbar_btn(
        "toolbar-desktop-inspector",
        "Inspector",
        None,
        ui.desktop_show_inspector,
        look,
        |host| dispatch_ui_action(host, "desktop_toggle_inspector", None),
    ))
}
