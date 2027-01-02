// SPDX-License-Identifier: MIT

use std::fmt::Write as _;

use kylver_protocol::ipc::{
    CompositorSnapshot, GpuSummary, LayerSurfaceSummary, OutputSummary, OverviewSnapshot,
    PanelSummary, WindowSummary, WorkspaceSnapshot,
};
use serde_json::Value;

use super::table::{append_section, format_table};
use super::{fallback_text, format_list, list_value, non_empty_or, object_with_any, pluralize};
use crate::shell_control::ShellStatusReport;

pub(super) fn format_status(message: Option<&str>, data: Option<&Value>) -> String {
    let keys = [
        "wayland_display",
        "available_layouts",
        "windows",
        "outputs",
        "panels",
    ];
    let Some(snapshot) = object_with_any(data, &keys)
        .and_then(|v| serde_json::from_value::<CompositorSnapshot>(v.clone()).ok())
    else {
        return fallback_text(message, data, "ok");
    };
    let focused_output = snapshot
        .outputs
        .iter()
        .find(|o| o.focused)
        .or_else(|| snapshot.outputs.first());
    let mut out = String::new();
    append_workspace(&mut out, &snapshot, focused_output);
    if let Some(ov) = snapshot.overview.as_ref().filter(|ov| ov.active) {
        append_overview(&mut out, ov);
    }
    append_shell(&mut out, &snapshot);
    append_session(&mut out, &snapshot);
    if !snapshot.gpus.is_empty() {
        append_section(&mut out, "GPUs:", &snapshot.gpus, render_gpus_table);
    }
    append_section(
        &mut out,
        "Outputs:",
        &snapshot.outputs,
        render_outputs_table,
    );
    if let Some(focused) = focused_output {
        append_section(
            &mut out,
            "Workspaces:",
            &focused.workspaces,
            render_workspaces_table,
        );
    }
    append_section(
        &mut out,
        "Windows:",
        &snapshot.windows,
        render_windows_table,
    );
    if !snapshot.panels.is_empty() {
        append_section(&mut out, "Panels:", &snapshot.panels, render_panels_table);
    }
    if !snapshot.layer_surfaces.is_empty() {
        append_section(
            &mut out,
            "Layers:",
            &snapshot.layer_surfaces,
            render_layers_table,
        );
    }
    out.trim_end().to_owned()
}

fn append_workspace(
    out: &mut String,
    snapshot: &CompositorSnapshot,
    focused_output: Option<&OutputSummary>,
) {
    let display = non_empty_or(&snapshot.wayland_display, "none");
    let _ = writeln!(out, "Display:    {display}");
    if let Some(xdisp) = snapshot
        .xwayland_display
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        let _ = writeln!(out, "XWayland:   {xdisp}");
    }

    let active_ws = focused_output.map_or(0, |o| o.active_workspace);
    let active_layout = focused_output.map_or("", |o| o.active_layout.as_str());
    if active_layout.trim().is_empty() {
        let _ = writeln!(out, "Workspace:  {active_ws}");
    } else {
        let _ = writeln!(out, "Workspace:  {active_ws} (layout: {active_layout})");
    }
    let _ = writeln!(out, "Switching:  {}", snapshot.workspace_switching.as_str());

    if !snapshot.available_layouts.is_empty() {
        let _ = writeln!(out, "Layouts:    {}", snapshot.available_layouts.join(", "));
    }

    let focused_str = format_focused_window(snapshot.focused_window_id, &snapshot.windows);
    let _ = writeln!(out, "Focused:    {focused_str}");
}

fn append_overview(out: &mut String, ov: &OverviewSnapshot) {
    let selected = match (ov.selected_window_id, ov.selected_ghost_app_id.as_deref()) {
        (Some(id), _) => id.to_string(),
        (None, Some(ghost_id)) => format!("ghost:{ghost_id}"),
        (None, None) => "none".to_owned(),
    };
    let mut details = vec![
        format!("workspace {}", ov.workspace),
        format!("{} windows", ov.window_ids.len()),
    ];
    if !ov.ghost_app_ids.is_empty() {
        details.push(format!("{} ghosts", ov.ghost_app_ids.len()));
    }
    if ov.stashed_window_count > 0 {
        details.push(format!("{} stashed", ov.stashed_window_count));
    }
    if ov.stash_only {
        details.push("stash only".to_owned());
    }
    details.push(format!("selected: {selected}"));
    if !ov.filter_query.is_empty() {
        let total = ov.total_window_count.max(ov.window_ids.len());
        details.push(format!(
            "filter: {:?} ({}/{})",
            ov.filter_query,
            ov.window_ids.len(),
            total
        ));
    }
    let _ = writeln!(out, "Overview:   active ({})", details.join(", "));
}

fn append_shell(out: &mut String, snapshot: &CompositorSnapshot) {
    let is_disabled = snapshot.shell_ownership_mode.as_deref() == Some("disabled")
        || snapshot.shell_supervisor_state.as_deref() == Some("disabled");
    if is_disabled {
        let reason = snapshot
            .shell_disable_reason
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("unspecified");
        let active_layers = snapshot
            .layer_surfaces
            .iter()
            .filter(|layer| layer.mapped)
            .count();
        let layer_noun = pluralize(active_layers, "surface", "surfaces");
        let _ = writeln!(
            out,
            "Shell:      disabled ({reason}), {active_layers} wlr-layer-shell {layer_noun} active"
        );
    } else {
        let shell_state = if snapshot.shell_connected {
            "connected"
        } else {
            "disconnected"
        };
        if snapshot.panels.is_empty() {
            let _ = writeln!(out, "Shell:      {shell_state}");
        } else {
            let noun = pluralize(snapshot.panels.len(), "panel", "panels");
            let _ = writeln!(
                out,
                "Shell:      {shell_state} ({} {noun})",
                snapshot.panels.len()
            );
        }
    }

    let theme_name = non_empty_or(&snapshot.theme_name, "default");
    let _ = writeln!(
        out,
        "Theme:      {theme_name} (roundness: {}%)",
        snapshot.roundness_percent
    );
}

fn append_session(out: &mut String, snapshot: &CompositorSnapshot) {
    let lock_state = if snapshot.locked {
        "locked"
    } else {
        "unlocked"
    };
    let dpms_state = if snapshot.dpms_on { "on" } else { "off" };
    let _ = writeln!(out, "Session:    {lock_state} (DPMS: {dpms_state})");

    if let Some(ref nl) = snapshot.night_light {
        let nl_state = if !nl.enabled {
            "off"
        } else if nl.active {
            "on"
        } else {
            "standby"
        };
        let _ = writeln!(
            out,
            "NightLight: {nl_state} ({}K, mode: {})",
            nl.effective_kelvin,
            non_empty_or(&nl.mode, "off"),
        );
    }
}

pub(super) fn format_window_list(message: Option<&str>, data: Option<&Value>) -> String {
    let items = list_value(data, "windows").and_then(|v| serde_json::from_value(v.clone()).ok());
    format_list(items, "No open windows.", render_windows_table, |empty| {
        fallback_text(message, data, empty)
    })
}

pub(super) fn format_shell_list(message: Option<&str>, data: Option<&Value>) -> String {
    let items = list_value(data, "panels").and_then(|v| serde_json::from_value(v.clone()).ok());
    format_list(
        items,
        "No shell panels registered.",
        render_panels_table,
        |empty| fallback_text(message, data, empty),
    )
}

pub(super) fn format_layers_list(message: Option<&str>, data: Option<&Value>) -> String {
    let items =
        list_value(data, "layer_surfaces").and_then(|v| serde_json::from_value(v.clone()).ok());
    format_list(
        items,
        "No layer surfaces registered.",
        render_layers_table,
        |empty| fallback_text(message, data, empty),
    )
}

pub(super) fn format_shell_status(message: Option<&str>, data: Option<&Value>) -> String {
    if let Some(report) = data.and_then(ShellStatusReport::from_ipc_value) {
        return format_shell_status_report(&report);
    }
    fallback_text(message, data, "Shell status unavailable.")
}

pub(crate) fn format_shell_status_report(report: &ShellStatusReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Source:     {}", report.source);
    if let Some(config_enabled) = report.config_enabled {
        let state = if config_enabled {
            "enabled"
        } else {
            "disabled"
        };
        let _ = writeln!(out, "Config:     {state}");
    }
    let _ = writeln!(out, "Ownership:  {}", report.ownership_mode);
    if let Some(ref reason) = report.disable_reason {
        let _ = writeln!(out, "Reason:     {reason}");
    }
    let connected = if report.connected { "yes" } else { "no" };
    let _ = writeln!(out, "Connected:  {connected}");
    if let Some(ref supervisor) = report.supervisor_state {
        let _ = writeln!(out, "Supervisor: {supervisor}");
    }
    if let Some(restarts) = report.restart_count {
        let _ = writeln!(out, "Restarts:   {restarts}");
    }
    let _ = writeln!(out, "Panels:     {}", report.panel_count);
    let _ = writeln!(out, "Layers:     {}", report.layer_surface_count);
    match (&report.systemd_enabled, &report.systemd_active) {
        (Some(enabled), Some(active)) => {
            let _ = writeln!(out, "Systemd:    {enabled} ({active})");
        }
        (Some(enabled), None) => {
            let _ = writeln!(out, "Systemd:    {enabled}");
        }
        (None, Some(active)) => {
            let _ = writeln!(out, "Systemd:    {active}");
        }
        (None, None) => {}
    }
    out.trim_end().to_owned()
}

fn format_focused_window(focused_id: Option<u64>, windows: &[WindowSummary]) -> String {
    let Some(id) = focused_id else {
        return "none".to_owned();
    };

    if let Some(win) = windows.iter().find(|w| w.id == id) {
        let app = win.app_id.trim();
        let title = win.title.trim();
        return match (app.is_empty(), title.is_empty()) {
            (false, false) => format!("{id} ({app} - {title})"),
            (false, true) => format!("{id} ({app})"),
            (true, false) => format!("{id} ({title})"),
            (true, true) => id.to_string(),
        };
    }

    id.to_string()
}

fn render_gpus_table(gpus: &[GpuSummary]) -> String {
    let rows: Vec<Vec<String>> = gpus
        .iter()
        .map(|g| {
            let render = g
                .render_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("-");
            let pci = g
                .pci_bus_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("-");
            let adapter = g
                .adapter_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("-");
            let tier = g
                .presentation_tier
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("-");
            let sync = if g.explicit_sync { "yes" } else { "no" };
            let outputs = if g.connected_outputs.is_empty() {
                "-".to_owned()
            } else {
                g.connected_outputs.join(",")
            };
            vec![
                g.card_path.clone(),
                render.to_owned(),
                pci.to_owned(),
                non_empty_or(&g.driver, "-").to_owned(),
                adapter.to_owned(),
                g.role.as_str().to_owned(),
                tier.to_owned(),
                sync.to_owned(),
                outputs,
            ]
        })
        .collect();
    format_table(
        &[
            "CARD", "RENDER", "PCI", "DRIVER", "ADAPTER", "ROLE", "TIER", "SYNC", "OUTPUTS",
        ],
        &rows,
    )
}

fn render_outputs_table(outputs: &[OutputSummary]) -> String {
    let show_gpu_telemetry = outputs
        .iter()
        .any(|o| o.gpu_pci_slot.is_some() || o.direct_scanout_hits > 0);
    let rows: Vec<Vec<String>> = outputs
        .iter()
        .map(|o| {
            let mode = if o.refresh_mhz > 0 {
                format!(
                    "{}x{} @ {:.2}Hz",
                    o.width,
                    o.height,
                    f64::from(o.refresh_mhz) / 1000.0
                )
            } else {
                format!("{}x{}", o.width, o.height)
            };
            let scale = format!("{:.2}x", f64::from(o.scale_120) / 120.0);
            let focus = if o.focused { "*" } else { "-" };
            if show_gpu_telemetry {
                let gpu = o
                    .gpu_pci_slot
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("-");
                vec![
                    o.name.clone(),
                    mode,
                    scale,
                    focus.to_owned(),
                    gpu.to_owned(),
                    o.direct_scanout_hits.to_string(),
                ]
            } else {
                vec![o.name.clone(), mode, scale, focus.to_owned()]
            }
        })
        .collect();
    if show_gpu_telemetry {
        format_table(&["NAME", "MODE", "SCALE", "FOCUS", "GPU", "SCANOUT"], &rows)
    } else {
        format_table(&["NAME", "MODE", "SCALE", "FOCUS"], &rows)
    }
}

fn render_workspaces_table(workspaces: &[WorkspaceSnapshot]) -> String {
    let rows: Vec<Vec<String>> = workspaces
        .iter()
        .map(|ws| {
            let mut flags = Vec::new();
            if ws.active {
                flags.push("active");
            }
            if ws.urgent {
                flags.push("urgent");
            }
            let state = if flags.is_empty() {
                "-".to_owned()
            } else {
                flags.join(",")
            };
            vec![
                ws.id.to_string(),
                non_empty_or(&ws.name, "-").to_owned(),
                non_empty_or(&ws.layout_id, "-").to_owned(),
                ws.window_count.to_string(),
                state,
            ]
        })
        .collect();
    format_table(&["ID", "NAME", "LAYOUT", "WINDOWS", "STATE"], &rows)
}

fn format_stash_indicator(suspend_state: &str) -> &'static str {
    match suspend_state {
        "process_frozen" => "[stashed: frozen]",
        "wayland_suspended" => "[stashed: suspended]",
        _ => "[stashed: active]",
    }
}

fn render_windows_table(windows: &[WindowSummary]) -> String {
    let rows: Vec<Vec<String>> = windows
        .iter()
        .map(|w| {
            let mut flags = Vec::new();
            if w.focused {
                flags.push("focused");
            }
            if w.floating {
                flags.push("floating");
            }
            if w.fullscreen {
                flags.push("fullscreen");
            }
            if w.minimized {
                flags.push("[minimized]");
            }
            if w.stashed {
                flags.push(format_stash_indicator(&w.suspend_state));
            }
            let state = if flags.is_empty() {
                "-".to_owned()
            } else {
                flags.join(",")
            };
            vec![
                w.id.to_string(),
                w.workspace_id.to_string(),
                non_empty_or(&w.app_id, "-").to_owned(),
                state,
                non_empty_or(&w.title, "-").to_owned(),
            ]
        })
        .collect();
    format_table(&["ID", "WS", "APP_ID", "STATE", "TITLE"], &rows)
}

fn render_panels_table(panels: &[PanelSummary]) -> String {
    let rows: Vec<Vec<String>> = panels
        .iter()
        .map(|p| {
            let output = p
                .output_name
                .as_deref()
                .filter(|o| !o.trim().is_empty())
                .unwrap_or("-");
            let visible = if p.visible { "yes" } else { "no" };
            let size = format!("{}x{}", p.width, p.height);
            vec![
                p.panel_id.clone(),
                p.role.clone(),
                p.layer.clone(),
                output.to_owned(),
                visible.to_owned(),
                size,
            ]
        })
        .collect();
    format_table(&["ID", "ROLE", "LAYER", "OUTPUT", "VISIBLE", "SIZE"], &rows)
}

fn render_layers_table(layers: &[LayerSurfaceSummary]) -> String {
    let rows: Vec<Vec<String>> = layers
        .iter()
        .map(|layer| {
            let mapped = if layer.mapped { "yes" } else { "no" };
            let geometry = format!("{},{} {}x{}", layer.x, layer.y, layer.width, layer.height);
            vec![
                layer.id.to_string(),
                non_empty_or(&layer.namespace, "-").to_owned(),
                non_empty_or(&layer.layer, "-").to_owned(),
                non_empty_or(&layer.output_name, "-").to_owned(),
                mapped.to_owned(),
                geometry,
                layer.exclusive_zone.to_string(),
                non_empty_or(&layer.keyboard_interactivity, "-").to_owned(),
            ]
        })
        .collect();
    format_table(
        &[
            "ID",
            "NAMESPACE",
            "LAYER",
            "OUTPUT",
            "MAPPED",
            "GEOMETRY",
            "EXCLUSIVE",
            "KEYBOARD",
        ],
        &rows,
    )
}

#[cfg(test)]
mod tests {
    use kylver_protocol::ipc::GpuRole;

    use super::*;

    #[test]
    fn format_status_renders_gpus_and_direct_scanout_hits() {
        let snap = CompositorSnapshot {
            wayland_display: "wayland-1".to_owned(),
            outputs: vec![OutputSummary {
                name: "HDMI-A-1".to_owned(),
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
                scale_120: 120,
                focused: true,
                gpu_pci_slot: Some("0000:01:00.0".to_owned()),
                direct_scanout_hits: 17,
                ..OutputSummary::default()
            }],
            gpus: vec![
                GpuSummary {
                    card_path: "/dev/dri/card0".to_owned(),
                    render_path: Some("/dev/dri/renderD128".to_owned()),
                    pci_bus_id: Some("0000:00:02.0".to_owned()),
                    driver: "i915".to_owned(),
                    adapter_name: Some("Intel Iris Xe".to_owned()),
                    role: GpuRole::PrimaryRender,
                    device_class: kylver_protocol::ipc::GpuDeviceClass::Integrated,
                    presentation_tier: Some("local".to_owned()),
                    explicit_sync: true,
                    connected_outputs: vec!["eDP-1".to_owned()],
                },
                GpuSummary {
                    card_path: "/dev/dri/card1".to_owned(),
                    render_path: Some("/dev/dri/renderD129".to_owned()),
                    pci_bus_id: Some("0000:01:00.0".to_owned()),
                    driver: "nvidia-drm".to_owned(),
                    adapter_name: Some("NVIDIA GeForce RTX 4060".to_owned()),
                    role: GpuRole::SecondaryDisplay,
                    device_class: kylver_protocol::ipc::GpuDeviceClass::Discrete,
                    presentation_tier: Some("gpu-blit".to_owned()),
                    explicit_sync: true,
                    connected_outputs: vec!["HDMI-A-1".to_owned()],
                },
            ],
            ..CompositorSnapshot::default()
        };
        let data = serde_json::to_value(&snap).expect("encode snapshot");
        let rendered = format_status(Some("status"), Some(&data));
        for expected in [
            "GPUs:",
            "/dev/dri/card0",
            "/dev/dri/renderD128",
            "0000:00:02.0",
            "i915",
            "Intel Iris Xe",
            "primary-render",
            "local",
            "/dev/dri/card1",
            "/dev/dri/renderD129",
            "0000:01:00.0",
            "nvidia-drm",
            "secondary-display",
            "gpu-blit",
            "HDMI-A-1",
            "SCANOUT",
            "17",
        ] {
            assert!(
                rendered.contains(expected),
                "missing `{expected}` in:\n{rendered}"
            );
        }
    }
}
