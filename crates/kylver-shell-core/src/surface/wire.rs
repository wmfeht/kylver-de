// SPDX-License-Identifier: MIT

use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    DpmsMode as ProtocolDpmsMode, Edge as ProtocolEdge,
    KeyboardInteractivity as ProtocolKeyboardInteractivity, PanelLayer as ProtocolPanelLayer,
    PanelRole as ProtocolPanelRole,
};
pub use kylver_services::BarEdge;
use serde::{Deserialize, Serialize};

/// Converts a [`BarEdge`] into its `kylver_shell_manager_v1::Edge` wire enum.
#[must_use]
pub const fn bar_edge_to_protocol(edge: BarEdge) -> ProtocolEdge {
    match edge {
        BarEdge::Top => ProtocolEdge::Top,
        BarEdge::Bottom => ProtocolEdge::Bottom,
        BarEdge::Left => ProtocolEdge::Left,
        BarEdge::Right => ProtocolEdge::Right,
    }
}

/// Parses a case-insensitive screen edge name (`"top"`, `"bottom"`, `"left"`, `"right"`).
#[must_use]
pub fn parse_bar_edge(raw: &str) -> Option<BarEdge> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "top" => Some(BarEdge::Top),
        "bottom" => Some(BarEdge::Bottom),
        "left" => Some(BarEdge::Left),
        "right" => Some(BarEdge::Right),
        _ => None,
    }
}

/// Compositor Z-ordering layer for a `kylver_shell_panel_v1` surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SurfaceLayer {
    /// Wallpaper and desktop background layer.
    Background,
    /// Below regular client windows.
    Bottom,
    /// Docked status bar layer above tiled windows.
    #[default]
    Bar,
    /// Above regular windows and the status bar.
    Top,
    /// Topmost overlay layer above fullscreen windows.
    Overlay,
}

impl SurfaceLayer {
    /// Converts this layer into its `kylver_shell_manager_v1::PanelLayer` wire value.
    #[must_use]
    pub const fn to_protocol(self) -> ProtocolPanelLayer {
        match self {
            Self::Background => ProtocolPanelLayer::Background,
            Self::Bottom => ProtocolPanelLayer::Bottom,
            Self::Bar => ProtocolPanelLayer::Bar,
            Self::Top => ProtocolPanelLayer::Top,
            Self::Overlay => ProtocolPanelLayer::Overlay,
        }
    }

    /// Returns the canonical lowercase string label matching `PanelSummary::layer`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Bottom => "bottom",
            Self::Bar => "bar",
            Self::Top => "top",
            Self::Overlay => "overlay",
        }
    }
}

/// Semantic desktop chrome role for a `kylver_shell_panel_v1` surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PanelRole {
    /// Edge-docked or floating status bar.
    #[default]
    Bar,
    /// Centered start menu or application launcher.
    Launcher,
    /// Anchored popup or quick-settings panel.
    Panel,
    /// Centered modal dialog or picker.
    Modal,
    /// Non-interactive on-screen display or HUD.
    Hud,
    /// Notification toast overlay.
    Notification,
}

impl PanelRole {
    /// Converts this role into its `kylver_shell_manager_v1::PanelRole` wire value.
    #[must_use]
    pub const fn to_protocol(self) -> ProtocolPanelRole {
        match self {
            Self::Bar => ProtocolPanelRole::Bar,
            Self::Launcher => ProtocolPanelRole::Launcher,
            Self::Panel => ProtocolPanelRole::Panel,
            Self::Modal => ProtocolPanelRole::Modal,
            Self::Hud => ProtocolPanelRole::Hud,
            Self::Notification => ProtocolPanelRole::Notification,
        }
    }

    /// Returns the canonical lowercase string label matching `PanelSummary::role`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Launcher => "launcher",
            Self::Panel => "panel",
            Self::Modal => "modal",
            Self::Hud => "hud",
            Self::Notification => "notification",
        }
    }
}

/// Keyboard focus policy for a `kylver_shell_panel_v1` surface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyboardMode {
    /// Panel never takes keyboard focus (e.g. status bar, passive HUD).
    #[default]
    None,
    /// Panel takes keyboard focus when clicked or activated.
    OnDemand,
    /// Panel holds an exclusive keyboard grab while visible (e.g. Start Menu launcher).
    Exclusive,
}

impl KeyboardMode {
    /// Converts this mode into its `kylver_shell_manager_v1::KeyboardInteractivity` wire value.
    #[must_use]
    pub const fn to_protocol(self) -> ProtocolKeyboardInteractivity {
        match self {
            Self::None => ProtocolKeyboardInteractivity::None,
            Self::OnDemand => ProtocolKeyboardInteractivity::OnDemand,
            Self::Exclusive => ProtocolKeyboardInteractivity::Exclusive,
        }
    }

    /// Returns `true` when this mode accepts compositor keyboard focus.
    #[must_use]
    pub const fn takes_keys(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Requested display output DPMS power management state (`kylver_shell_manager_v1` v4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DpmsMode {
    /// Power display outputs off.
    Off,
    /// Power display outputs on.
    On,
    /// Toggle display output DPMS state.
    Toggle,
}

impl DpmsMode {
    /// Converts this mode into its `kylver_shell_manager_v1::DpmsMode` wire value.
    #[must_use]
    pub const fn to_protocol(self) -> ProtocolDpmsMode {
        match self {
            Self::Off => ProtocolDpmsMode::Off,
            Self::On => ProtocolDpmsMode::On,
            Self::Toggle => ProtocolDpmsMode::Toggle,
        }
    }
}
