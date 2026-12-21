// SPDX-License-Identifier: MIT

//! Native Kylver compositor state snapshot adapted from `kylver_protocol::ipc::CompositorSnapshot`.

use kylver_protocol::ipc::{
    CompositorSnapshot, OutputSummary, PanelSummary, WindowSummary, WorkspaceSnapshot,
};

/// Live compositor state maintained inside [`crate::ShellSnapshot`].
///
/// Updated directly when `kylver-shell-core` receives a `kylver_shell_v1.state_snapshot` event
/// from the compositor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KylverCompositorSnapshot {
    raw: CompositorSnapshot,
    connected: bool,
}

impl KylverCompositorSnapshot {
    /// Creates a disconnected empty snapshot (used before the first compositor push or in
    /// offline mode).
    #[must_use]
    pub fn disconnected() -> Self {
        Self {
            raw: CompositorSnapshot::default(),
            connected: false,
        }
    }

    /// Builds a snapshot directly from a protocol [`CompositorSnapshot`] payload.
    #[must_use]
    pub fn from_protocol(snapshot: CompositorSnapshot) -> Self {
        Self {
            raw: snapshot,
            connected: true,
        }
    }

    /// Returns a deterministic preview snapshot with sample workspaces, windows, and an output
    /// for offline UI demos and tests.
    #[must_use]
    pub fn preview_demo() -> Self {
        Self {
            raw: CompositorSnapshot {
                wayland_display: "wayland-preview".to_owned(),
                xwayland_display: None,
                available_layouts: vec![
                    "master".to_owned(),
                    "dwindle".to_owned(),
                    "scroll".to_owned(),
                    "floating".to_owned(),
                ],
                focused_window_id: Some(1),
                shell_connected: true,
                theme_name: "kylver".to_owned(),
                roundness_percent: 100,
                windows: vec![WindowSummary {
                    id: 1,
                    app_id: "foot".to_owned(),
                    title: "Terminal".to_owned(),
                    workspace_id: 1,
                    focused: true,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [12, 42, 1896, 1026],
                    ..WindowSummary::default()
                }],
                outputs: vec![OutputSummary {
                    name: "DP-1".to_owned(),
                    width: 1920,
                    height: 1080,
                    refresh_mhz: 60_000,
                    scale_120: 120,
                    focused: true,
                    active_workspace: 1,
                    active_layout: "master".to_owned(),
                    workspaces: vec![
                        WorkspaceSnapshot {
                            id: 1,
                            name: "1".to_owned(),
                            layout_id: "master".to_owned(),
                            window_count: 1,
                            active: true,
                            urgent: false,
                        },
                        WorkspaceSnapshot {
                            id: 2,
                            name: "2".to_owned(),
                            layout_id: "dwindle".to_owned(),
                            window_count: 0,
                            active: false,
                            urgent: false,
                        },
                    ],
                    ..OutputSummary::default()
                }],
                panels: Vec::new(),
                capture: Default::default(),
                overview: None,
                compositor_fps: 60,
                compositor_cpu_tenths: 12,
                ..CompositorSnapshot::default()
            },
            connected: false,
        }
    }

    /// Returns `true` if a live compositor snapshot has been received.
    #[must_use]
    pub const fn is_connected(&self) -> bool {
        self.connected
    }

    /// Returns the underlying wire [`CompositorSnapshot`].
    #[must_use]
    pub const fn raw(&self) -> &CompositorSnapshot {
        &self.raw
    }

    /// Returns the active Wayland display socket name (e.g. `"wayland-1"`).
    #[must_use]
    pub fn wayland_display(&self) -> &str {
        &self.raw.wayland_display
    }

    #[must_use]
    pub fn active_workspace_id(&self) -> u32 {
        self.focused_output().map_or(0, |out| out.active_workspace)
    }

    #[must_use]
    pub fn active_workspace(&self) -> Option<&WorkspaceSnapshot> {
        let out = self.focused_output()?;
        out.workspaces
            .iter()
            .find(|ws| ws.id == out.active_workspace)
            .or_else(|| out.workspaces.iter().find(|ws| ws.active))
    }

    #[must_use]
    pub fn output_active_workspace_id(&self, output_name: &str) -> Option<u32> {
        self.raw
            .outputs
            .iter()
            .find(|out| out.name == output_name)
            .map(|out| out.active_workspace)
            .filter(|&id| id > 0)
    }

    #[must_use]
    pub fn output_workspaces(&self, output_name: &str) -> &[WorkspaceSnapshot] {
        self.raw
            .outputs
            .iter()
            .find(|out| out.name == output_name)
            .map_or(&[], |out| out.workspaces.as_slice())
    }

    #[must_use]
    pub fn output_active_layout(&self, output_name: &str) -> &str {
        self.raw
            .outputs
            .iter()
            .find(|out| out.name == output_name)
            .map_or("", |out| out.active_layout.as_str())
    }

    #[must_use]
    pub const fn workspace_switching(&self) -> kylver_core::WorkspaceSwitchingMode {
        self.raw.workspace_switching
    }

    #[must_use]
    pub const fn workspace_count(&self) -> u32 {
        crate::clamp_workspace_count(self.raw.workspace_count)
    }

    #[must_use]
    pub fn workspaces(&self) -> &[WorkspaceSnapshot] {
        self.focused_output()
            .map_or(&[], |out| out.workspaces.as_slice())
    }

    /// Returns all currently open top-level windows.
    #[must_use]
    pub fn open_windows(&self) -> &[WindowSummary] {
        &self.raw.windows
    }

    /// Returns all non-stashed top-level windows currently participating in regular workspaces.
    #[must_use]
    pub fn visible_windows(&self) -> Vec<&WindowSummary> {
        self.raw.windows.iter().filter(|w| !w.stashed).collect()
    }

    /// Returns the currently focused non-stashed top-level window, if any.
    #[must_use]
    pub fn focused_window(&self) -> Option<&WindowSummary> {
        let windows = &self.raw.windows;
        self.raw
            .focused_window_id
            .and_then(|id| windows.iter().find(|w| w.id == id && !w.stashed))
            .or_else(|| windows.iter().find(|w| w.focused && !w.stashed))
    }

    #[must_use]
    pub fn active_layout(&self) -> &str {
        if let Some(out) = self.focused_output()
            && !out.active_layout.is_empty()
        {
            return &out.active_layout;
        }
        self.active_workspace()
            .map_or("", |ws| ws.layout_id.as_str())
    }

    /// Returns a canonical vector icon slug for the active layout plugin.
    #[must_use]
    pub fn active_layout_icon(&self) -> &'static str {
        layout_icon_for(self.active_layout())
    }

    /// Returns all registered layout plugin IDs reported by the compositor.
    #[must_use]
    pub fn available_layouts(&self) -> &[String] {
        &self.raw.available_layouts
    }

    /// Returns all connected display outputs.
    #[must_use]
    pub fn outputs(&self) -> &[OutputSummary] {
        &self.raw.outputs
    }

    /// Returns the currently focused display output, if any.
    #[must_use]
    pub fn focused_output(&self) -> Option<&OutputSummary> {
        self.raw
            .outputs
            .iter()
            .find(|out| out.focused)
            .or_else(|| self.raw.outputs.first())
    }

    /// Returns the primary display output (independent of transient pointer/window focus): the
    /// enabled, non-mirrored output anchored at `(0, 0)`, falling back to the first enabled
    /// non-mirrored output, first enabled output, or first output in compositor order.
    #[must_use]
    pub fn primary_output(&self) -> Option<&OutputSummary> {
        primary_output_summary(&self.raw.outputs)
    }

    /// Returns all registered `kylver_shell_panel_v1` surfaces.
    #[must_use]
    pub fn panels(&self) -> &[PanelSummary] {
        &self.raw.panels
    }

    /// Returns the active theme name reported by the compositor.
    #[must_use]
    pub fn theme_name(&self) -> &str {
        &self.raw.theme_name
    }

    /// Returns the active parametric roundness percentage (`0..=200`).
    #[must_use]
    pub const fn roundness_percent(&self) -> u16 {
        self.raw.roundness_percent
    }

    /// Returns the compositor's recent presented frame rate (frames per second).
    #[must_use]
    pub const fn compositor_fps(&self) -> u32 {
        self.raw.compositor_fps
    }

    /// Returns the `kylver` compositor process CPU load in tenths of a percent (`34` = `3.4%`).
    #[must_use]
    pub const fn compositor_cpu_tenths(&self) -> u32 {
        self.raw.compositor_cpu_tenths
    }
}

impl From<CompositorSnapshot> for KylverCompositorSnapshot {
    fn from(snapshot: CompositorSnapshot) -> Self {
        Self::from_protocol(snapshot)
    }
}

/// Resolves the primary [`OutputSummary`] from an ordered slice of compositor outputs,
/// independent of transient pointer/window focus.
///
/// Prefers the first enabled, non-mirrored output positioned at `(0, 0)`, then the first enabled
/// non-mirrored output, then the first enabled output, and finally the first output in slice order.
#[must_use]
pub fn primary_output_summary(outputs: &[OutputSummary]) -> Option<&OutputSummary> {
    outputs
        .iter()
        .find(|out| out.enabled && out.mirror_of.is_none() && out.x == 0 && out.y == 0)
        .or_else(|| {
            outputs
                .iter()
                .find(|out| out.enabled && out.mirror_of.is_none())
        })
        .or_else(|| outputs.iter().find(|out| out.enabled))
        .or_else(|| outputs.first())
}

/// Maps a Kylver layout plugin ID (e.g. `"master"`, `"dwindle"`, `"scroll"`, `"floating"`) to a
/// canonical vector icon identifier.
#[must_use]
pub fn layout_icon_for(layout_id: &str) -> &'static str {
    match layout_id.trim().to_ascii_lowercase().as_str() {
        "master" | "master-stack" | "tile" => "layout-panel-left",
        "dwindle" | "bsp" | "grid" => "layout-grid",
        "scroll" | "scrolling" | "columns" => "columns-3",
        "floating" | "float" => "layers",
        "monocle" | "fullscreen" | "max" => "maximize-2",
        "tabbed" | "tabs" | "stack" | "stacked" => "panel-top",
        _ => "layout-dashboard",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_workspace_snapshot() -> CompositorSnapshot {
        CompositorSnapshot {
            wayland_display: "wayland-1".to_owned(),
            xwayland_display: None,
            available_layouts: vec!["master".to_owned(), "dwindle".to_owned()],
            focused_window_id: Some(42),
            shell_connected: true,
            theme_name: "tokyo-night".to_owned(),
            roundness_percent: 120,
            windows: vec![
                WindowSummary {
                    id: 10,
                    app_id: "firefox".to_owned(),
                    title: "Docs".to_owned(),
                    workspace_id: 1,
                    focused: false,
                    geometry: [0, 30, 1280, 1410],
                    ..WindowSummary::default()
                },
                WindowSummary {
                    id: 42,
                    app_id: "foot".to_owned(),
                    title: "nvim".to_owned(),
                    workspace_id: 2,
                    focused: true,
                    geometry: [1280, 30, 1280, 1410],
                    ..WindowSummary::default()
                },
            ],
            outputs: vec![OutputSummary {
                name: "DP-1".to_owned(),
                width: 2560,
                height: 1440,
                refresh_mhz: 240_000,
                scale_120: 120,
                focused: true,
                active_workspace: 2,
                active_layout: "dwindle".to_owned(),
                workspaces: vec![
                    WorkspaceSnapshot {
                        id: 1,
                        name: "1".to_owned(),
                        layout_id: "master".to_owned(),
                        window_count: 1,
                        active: false,
                        urgent: false,
                    },
                    WorkspaceSnapshot {
                        id: 2,
                        name: "code".to_owned(),
                        layout_id: "dwindle".to_owned(),
                        window_count: 2,
                        active: true,
                        urgent: false,
                    },
                ],
                ..OutputSummary::default()
            }],
            panels: Vec::new(),
            capture: Default::default(),
            overview: None,
            compositor_fps: 144,
            compositor_cpu_tenths: 28,
            ..CompositorSnapshot::default()
        }
    }

    #[test]
    fn queries_active_workspace_focused_window_layout_and_outputs() {
        let snap = KylverCompositorSnapshot::from_protocol(two_workspace_snapshot());
        assert!(snap.is_connected());
        assert_eq!(snap.active_workspace_id(), 2);
        assert_eq!(
            snap.active_workspace().map(|ws| ws.name.as_str()),
            Some("code")
        );
        assert_eq!(snap.workspaces().len(), 2);
        assert_eq!(snap.open_windows().len(), 2);
        assert_eq!(snap.focused_window().map(|w| w.id), Some(42));
        assert_eq!(snap.active_layout(), "dwindle");
        assert_eq!(snap.active_layout_icon(), "layout-grid");
        assert_eq!(snap.outputs().len(), 1);
        assert_eq!(snap.focused_output().map(|o| o.name.as_str()), Some("DP-1"));
        assert_eq!(layout_icon_for("master"), "layout-panel-left");
        assert_eq!(layout_icon_for("scroll"), "columns-3");
        assert_eq!(layout_icon_for("floating"), "layers");
        assert_eq!(layout_icon_for("custom-unknown"), "layout-dashboard");
    }

    #[test]
    fn prefers_focused_workspace_id_over_other_visible_workspaces() {
        let ws = |id: u32| WorkspaceSnapshot {
            id,
            name: id.to_string(),
            layout_id: "master".to_owned(),
            window_count: 0,
            active: true,
            urgent: false,
        };
        let output = |name: &str, active_workspace: u32, focused: bool| OutputSummary {
            name: name.to_owned(),
            focused,
            active_workspace,
            workspaces: if active_workspace > 0 {
                vec![ws(active_workspace)]
            } else {
                Vec::new()
            },
            ..OutputSummary::default()
        };
        let snap = KylverCompositorSnapshot::from_protocol(CompositorSnapshot {
            outputs: vec![
                output("eDP-1", 2, true),
                output("HDMI-A-1", 1, false),
                output("DP-1", 0, false),
            ],
            ..CompositorSnapshot::default()
        });
        assert_eq!(snap.active_workspace().map(|ws| ws.id), Some(2));
        assert_eq!(snap.output_active_workspace_id("HDMI-A-1"), Some(1));
        assert_eq!(snap.output_active_workspace_id("eDP-1"), Some(2));
        assert_eq!(snap.output_active_workspace_id("DP-1"), None);
        assert_eq!(snap.output_active_workspace_id("DP-9"), None);
    }

    #[test]
    fn falls_back_to_active_workspace_layout_when_top_level_empty() {
        let proto = CompositorSnapshot {
            outputs: vec![OutputSummary {
                name: "DP-1".to_owned(),
                focused: true,
                active_workspace: 3,
                workspaces: vec![WorkspaceSnapshot {
                    id: 3,
                    name: "3".to_owned(),
                    layout_id: "scroll".to_owned(),
                    window_count: 1,
                    active: true,
                    urgent: false,
                }],
                ..OutputSummary::default()
            }],
            ..CompositorSnapshot::default()
        };
        let snap = KylverCompositorSnapshot::from(proto);
        assert_eq!(snap.active_layout(), "scroll");
        assert_eq!(snap.active_layout_icon(), "columns-3");
    }

    #[test]
    fn primary_output_prefers_origin_independent_enabled_output_over_focus() {
        let left_focused = OutputSummary {
            name: "DP-2".to_owned(),
            x: -1920,
            y: 0,
            focused: true,
            enabled: true,
            ..OutputSummary::default()
        };
        let origin_primary = OutputSummary {
            name: "DP-1".to_owned(),
            x: 0,
            y: 0,
            focused: false,
            enabled: true,
            ..OutputSummary::default()
        };
        let snap = KylverCompositorSnapshot::from(CompositorSnapshot {
            outputs: vec![left_focused.clone(), origin_primary.clone()],
            ..CompositorSnapshot::default()
        });
        assert_eq!(snap.focused_output().map(|o| o.name.as_str()), Some("DP-2"));
        assert_eq!(snap.primary_output().map(|o| o.name.as_str()), Some("DP-1"));

        // Disabled or mirrored origin outputs are skipped in favor of an enabled independent output.
        let mut disabled_origin = origin_primary.clone();
        disabled_origin.enabled = false;
        assert_eq!(
            primary_output_summary(&[disabled_origin, left_focused.clone()])
                .map(|o| o.name.as_str()),
            Some("DP-2")
        );

        let mut mirrored_origin = origin_primary;
        mirrored_origin.mirror_of = Some("DP-2".to_owned());
        assert_eq!(
            primary_output_summary(&[mirrored_origin, left_focused]).map(|o| o.name.as_str()),
            Some("DP-2")
        );
        assert_eq!(primary_output_summary(&[]), None);
    }

    #[test]
    fn compositor_snapshot_exposes_output_vrr_capability_and_mode() {
        use kylver_protocol::ipc::VrrMode;

        let raw = CompositorSnapshot {
            outputs: vec![
                OutputSummary {
                    name: "eDP-1".to_owned(),
                    width: 2560,
                    height: 1600,
                    refresh_mhz: 120_000,
                    vrr: VrrMode::Off,
                    vrr_capable: false,
                    vrr_active: false,
                    ..OutputSummary::default()
                },
                OutputSummary {
                    name: "DP-1".to_owned(),
                    width: 3840,
                    height: 2160,
                    refresh_mhz: 240_000,
                    vrr: VrrMode::FullscreenOnly,
                    vrr_capable: true,
                    vrr_active: true,
                    ..OutputSummary::default()
                },
            ],
            ..CompositorSnapshot::default()
        };
        let encoded = serde_json::to_string(&raw).expect("serialize snapshot");
        let decoded: CompositorSnapshot =
            serde_json::from_str(&encoded).expect("deserialize snapshot");
        let snap = KylverCompositorSnapshot::from_protocol(decoded);

        assert_eq!(snap.outputs().len(), 2);
        assert_eq!(snap.outputs()[0].vrr, VrrMode::Off);
        assert!(!snap.outputs()[0].vrr_capable);
        assert!(!snap.outputs()[0].vrr_active);
        assert_eq!(snap.outputs()[1].vrr, VrrMode::FullscreenOnly);
        assert!(snap.outputs()[1].vrr_capable);
        assert!(snap.outputs()[1].vrr_active);
    }
}
