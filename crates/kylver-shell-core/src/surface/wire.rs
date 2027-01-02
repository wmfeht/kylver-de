// SPDX-License-Identifier: MIT

use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    DpmsMode as ProtocolDpmsMode, Edge as ProtocolEdge,
    KeyboardInteractivity as ProtocolKeyboardInteractivity, PanelLayer as ProtocolPanelLayer,
    PanelRole as ProtocolPanelRole,
};
pub use kylver_services::BarEdge;
use serde::{Deserialize, Serialize};

#[must_use]
pub const fn bar_edge_to_protocol(edge: BarEdge) -> ProtocolEdge {
    match edge {
        BarEdge::Top => ProtocolEdge::Top,
        BarEdge::Bottom => ProtocolEdge::Bottom,
        BarEdge::Left => ProtocolEdge::Left,
        BarEdge::Right => ProtocolEdge::Right,
    }
}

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SurfaceLayer {
    Background,
    Bottom,
    #[default]
    Bar,
    Top,
    Overlay,
}

impl SurfaceLayer {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PanelRole {
    #[default]
    Bar,
    Launcher,
    Panel,
    Modal,
    Hud,
    Notification,
    Desktop,
}

impl PanelRole {
    #[must_use]
    pub const fn to_protocol(self) -> ProtocolPanelRole {
        match self {
            Self::Bar => ProtocolPanelRole::Bar,
            Self::Launcher => ProtocolPanelRole::Launcher,
            Self::Panel => ProtocolPanelRole::Panel,
            Self::Modal => ProtocolPanelRole::Modal,
            Self::Hud => ProtocolPanelRole::Hud,
            Self::Notification => ProtocolPanelRole::Notification,
            Self::Desktop => ProtocolPanelRole::Desktop,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Launcher => "launcher",
            Self::Panel => "panel",
            Self::Modal => "modal",
            Self::Hud => "hud",
            Self::Notification => "notification",
            Self::Desktop => "desktop",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyboardMode {
    #[default]
    None,
    OnDemand,
    Exclusive,
}

impl KeyboardMode {
    #[must_use]
    pub const fn to_protocol(self) -> ProtocolKeyboardInteractivity {
        match self {
            Self::None => ProtocolKeyboardInteractivity::None,
            Self::OnDemand => ProtocolKeyboardInteractivity::OnDemand,
            Self::Exclusive => ProtocolKeyboardInteractivity::Exclusive,
        }
    }

    #[must_use]
    pub const fn takes_keys(self) -> bool {
        !matches!(self, Self::None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DpmsMode {
    Off,
    On,
    Toggle,
}

impl DpmsMode {
    #[must_use]
    pub const fn to_protocol(self) -> ProtocolDpmsMode {
        match self {
            Self::Off => ProtocolDpmsMode::Off,
            Self::On => ProtocolDpmsMode::On,
            Self::Toggle => ProtocolDpmsMode::Toggle,
        }
    }
}
