// SPDX-License-Identifier: MIT

use std::{os::fd::OwnedFd, time::Instant};

use kylver_core::OutputId;
use kylver_gpu::PanelId;
use kylver_protocol::{
    ipc::PanelSummary,
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader},
    wayland::server::{
        kylver_shell_manager_v1::{Edge, KeyboardInteractivity, PanelLayer, PanelRole},
        kylver_shell_panel_v1::KylverShellPanelV1,
    },
};
use smithay::reexports::wayland_server::{backend::ClientId, protocol::wl_surface::WlSurface};

use super::ShellProtocolState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PanelBlurRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub corner_radius_px: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PanelGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl PanelGeometry {
    #[must_use]
    pub fn contains(&self, px: f64, py: f64) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let x0 = f64::from(self.x);
        let y0 = f64::from(self.y);
        let x1 = x0 + f64::from(self.width);
        let y1 = y0 + f64::from(self.height);
        px >= x0 && py >= y0 && px < x1 && py < y1
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Protection {
    Public,
    Protected,
    AwaitingCommit,
    Replacing,
    Encoded,
}

impl Protection {
    pub(super) fn initial(legacy_modal: bool) -> Self {
        if legacy_modal {
            Self::Protected
        } else {
            Self::Public
        }
    }

    pub(crate) fn blocked(&self) -> bool {
        *self != Self::Public
    }

    pub(super) fn request(&mut self, protected: bool) {
        if protected {
            *self = Self::Protected;
        } else if self.blocked() {
            *self = Self::AwaitingCommit;
        }
    }

    pub(super) fn commit(&mut self, headless: bool) {
        if *self == Self::AwaitingCommit {
            *self = if headless {
                Self::Public
            } else {
                Self::Replacing
            };
        }
    }

    pub(crate) fn encoded(&mut self) {
        if *self == Self::Replacing {
            *self = Self::Encoded;
        }
    }

    pub(crate) fn finish(&mut self, submitted: bool) {
        if *self == Self::Encoded {
            *self = if submitted {
                Self::Public
            } else {
                Self::Replacing
            };
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommitFreshness {
    Fresh,
    AwaitingNew,
    PendingFresh,
}

impl CommitFreshness {
    pub(crate) fn is_awaiting(self) -> bool {
        self != Self::Fresh
    }

    pub(crate) fn is_awaiting_new(self) -> bool {
        self == Self::AwaitingNew
    }

    pub(super) fn mark_hidden(&mut self) {
        *self = Self::AwaitingNew;
    }

    pub(super) fn mark_commit(&mut self, headless: bool) -> bool {
        if *self != Self::AwaitingNew {
            return false;
        }
        if headless {
            *self = Self::Fresh;
            true
        } else {
            *self = Self::PendingFresh;
            false
        }
    }

    pub(crate) fn discard_pending(&mut self) {
        if *self == Self::PendingFresh {
            *self = Self::AwaitingNew;
        }
    }

    pub(crate) fn mark_encoded(&mut self) -> bool {
        if *self == Self::PendingFresh {
            *self = Self::Fresh;
            true
        } else {
            false
        }
    }
}

pub struct ShellPanelRecord {
    pub id: PanelId,
    pub panel_key: String,
    pub surface: WlSurface,
    pub resource: KylverShellPanelV1,
    pub client_id: ClientId,
    pub role: PanelRole,
    pub layer: PanelLayer,
    pub output_id: Option<OutputId>,
    pub pinned_output_override: Option<OutputId>,
    pub pinned_open_deadline: Option<Instant>,
    pub custom_blur_rect: Option<PanelBlurRect>,
    pub output_name: Option<String>,
    pub geometry: PanelGeometry,
    pub scale_120: u32,
    pub exclusive_edge: Edge,
    pub exclusive_size: i32,
    pub keyboard_interactivity: KeyboardInteractivity,
    pub visible: bool,
    pub(crate) freshness: CommitFreshness,
    #[cfg(debug_assertions)]
    pub(crate) inspection_epoch: u64,
    pub(crate) protection: Protection,
    pub ring_layout: Option<RingLayout>,
    pub ring_fd: Option<(OwnedFd, usize)>,
    pub pending_ring: Option<ShmRingReader>,
    pub pending_commit: Option<FrameCommitMeta>,
    pub superseded_atlas_commits: Vec<FrameCommitMeta>,
    pub last_glass: PanelGlassSpec,
    pub wants_next_frame: bool,
    pub last_frame_seq: Option<u32>,
    pub desktop: Option<super::desktop::DesktopPanelState>,
}

#[must_use]
pub(crate) fn physical_panel_size(logical: (u32, u32), scale_120: u32) -> (u32, u32) {
    let scale = f64::from(scale_120.max(60)) / 120.0;
    let physical = |len: u32| {
        let scaled = (f64::from(len.max(1)) * scale).ceil();
        // Non-negative and finite; the clamp keeps it within u32.
        scaled.clamp(1.0, f64::from(u32::MAX)) as u32
    };
    (physical(logical.0), physical(logical.1))
}

impl ShellPanelRecord {
    pub(super) fn mark_hidden(&mut self) {
        // Always clear transient pins and A/B state on set_visible(false), even when already
        // hidden (Polkit/Portal rejection ACK bypasses client last_visible deduplication).
        self.pinned_output_override = None;
        self.pinned_open_deadline = None;
        if self.panel_key == LUAU_PANEL_KEY {
            self.custom_blur_rect = None;
            self.freshness.mark_hidden();
        }
        #[cfg(debug_assertions)]
        self.invalidate_inspection();
        self.visible = false;
    }

    #[cfg(debug_assertions)]
    pub(super) fn invalidate_inspection(&mut self) {
        // A panel can hide and reopen in a single Wayland dispatch.
        self.inspection_epoch = self.inspection_epoch.wrapping_add(1);
    }

    #[must_use]
    pub fn physical_size(&self) -> (u32, u32) {
        physical_panel_size((self.geometry.width, self.geometry.height), self.scale_120)
    }

    #[must_use]
    pub const fn effective_output_id(&self) -> Option<OutputId> {
        match self.output_id {
            Some(id) => Some(id),
            None => self.pinned_output_override,
        }
    }

    pub(crate) fn paint_layer(&self) -> PanelLayer {
        if self.panel_key == crate::capture::CAPTURE_HUD_PANEL_KEY {
            PanelLayer::Bar
        } else {
            self.layer
        }
    }

    #[must_use]
    pub fn to_summary(&self) -> PanelSummary {
        PanelSummary {
            panel_id: self.panel_key.clone(),
            role: panel_role_name(self.role).to_owned(),
            layer: panel_layer_name(self.layer).to_owned(),
            output_name: self.output_name.clone(),
            visible: self.visible,
            width: self.geometry.width,
            height: self.geometry.height,
        }
    }

    #[must_use]
    pub fn reopen_ring_reader(&self) -> Option<ShmRingReader> {
        let (fd, byte_size) = self.ring_fd.as_ref()?;
        let cloned = fd.try_clone().ok()?;
        ShmRingReader::from_fd(cloned, *byte_size).ok()
    }
}

pub const HDR_POPOVER_PANEL_KEY: &str = "hdr-popover";

pub const LUAU_PANEL_KEY: &str = "luau-panel";

impl ShellProtocolState {
    #[must_use]
    pub fn has_visible_overlay_or_launcher(&self) -> bool {
        self.panels.values().any(|panel| {
            panel.visible
                && (panel.role == PanelRole::Launcher
                    || panel.keyboard_interactivity == KeyboardInteractivity::Exclusive)
        })
    }

    #[must_use]
    pub fn is_capture_overlay_visible(&self) -> bool {
        self.panels.values().any(|panel| {
            panel.visible && panel.panel_key == crate::capture::CAPTURE_OVERLAY_PANEL_KEY
        })
    }

    #[must_use]
    pub fn hdr_popover_panel(&self) -> Option<&ShellPanelRecord> {
        self.panels
            .values()
            .find(|panel| panel.panel_key == HDR_POPOVER_PANEL_KEY)
    }

    #[must_use]
    pub fn hdr_popover_panel_mut(&mut self) -> Option<&mut ShellPanelRecord> {
        self.panels
            .values_mut()
            .find(|panel| panel.panel_key == HDR_POPOVER_PANEL_KEY)
    }

    #[must_use]
    pub fn is_hdr_popover_visible(&self) -> bool {
        self.hdr_popover_panel().is_some_and(|panel| panel.visible)
    }

    #[must_use]
    pub fn topmost_exclusive_hdr_popover_surface(&self) -> Option<WlSurface> {
        let exclusive = self.exclusive_keyboard_surface()?;
        self.hdr_popover_panel()
            .filter(|panel| panel.visible && panel.surface == exclusive)
            .map(|panel| panel.surface.clone())
    }

    #[must_use]
    pub fn exclusive_keyboard_surface(&self) -> Option<WlSurface> {
        self.panels
            .values()
            .filter(|panel| {
                panel.visible && panel.keyboard_interactivity == KeyboardInteractivity::Exclusive
            })
            .max_by_key(|panel| panel_stacking_key(panel))
            .map(|panel| panel.surface.clone())
    }

    #[must_use]
    pub fn visible_panels_front_to_back(&self) -> Vec<&ShellPanelRecord> {
        let mut list: Vec<&ShellPanelRecord> =
            self.panels.values().filter(|panel| panel.visible).collect();
        list.sort_by_key(|panel| panel_stacking_key(panel));
        list.reverse();
        list
    }

    #[must_use]
    pub fn panel_for_surface(&self, surface: &WlSurface) -> Option<&ShellPanelRecord> {
        self.panels.values().find(|panel| panel.surface == *surface)
    }
}

#[must_use]
pub const fn panel_layer_rank(layer: PanelLayer) -> u8 {
    layer_metadata(layer).0
}

const fn layer_metadata(layer: PanelLayer) -> (u8, &'static str) {
    match layer {
        PanelLayer::Background => (0, "background"),
        PanelLayer::Bottom => (1, "bottom"),
        PanelLayer::Bar => (2, "bar"),
        PanelLayer::Overlay => (4, "overlay"),
        _ => (3, "top"),
    }
}

#[must_use]
fn panel_stacking_key(panel: &ShellPanelRecord) -> (u8, u8, PanelId) {
    let tier = match panel.panel_key.as_str() {
        crate::capture::CAPTURE_OVERLAY_PANEL_KEY => 3,
        "luau-modal" => 2,
        "launcher" | HDR_POPOVER_PANEL_KEY => 1,
        crate::capture::CAPTURE_HUD_PANEL_KEY => 0,
        _ => 1,
    };
    (panel_layer_rank(panel.paint_layer()), tier, panel.id)
}

#[must_use]
pub const fn panel_role_name(role: PanelRole) -> &'static str {
    match role {
        PanelRole::Bar => "bar",
        PanelRole::Launcher => "launcher",
        PanelRole::Panel => "panel",
        PanelRole::Modal => "modal",
        PanelRole::Hud => "hud",
        PanelRole::Notification => "notification",
        PanelRole::Desktop => "desktop",
        _ => "panel",
    }
}

#[must_use]
pub const fn panel_layer_name(layer: PanelLayer) -> &'static str {
    layer_metadata(layer).1
}
