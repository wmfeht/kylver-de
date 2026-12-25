// SPDX-License-Identifier: MIT

//! Panel records, stacking order and focus queries.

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

/// Panel-local logical frosted-glass blur and card-shadow bounds (`kylver_shell_panel_v1` v7
/// `set_blur_rect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PanelBlurRect {
    /// Left offset from the panel origin in logical pixels.
    pub x: i32,
    /// Top offset from the panel origin in logical pixels.
    pub y: i32,
    /// Rectangle width in logical pixels (`0` clears the custom blur rect).
    pub width: u32,
    /// Rectangle height in logical pixels (`0` clears the custom blur rect).
    pub height: u32,
    /// Rounded corner radius in logical pixels.
    pub corner_radius_px: u32,
}

/// Logical output-local bounding rectangle of an out-of-process `kylver-shell` panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PanelGeometry {
    /// Logical X offset relative to the output origin.
    pub x: i32,
    /// Logical Y offset relative to the output origin.
    pub y: i32,
    /// Logical panel width in pixels.
    pub width: u32,
    /// Logical panel height in pixels.
    pub height: u32,
}

impl PanelGeometry {
    /// Returns `true` if logical point `(px, py)` falls inside this panel's non-empty bounds.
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

/// Server-side state tracked for a single `kylver_shell_panel_v1` surface.
pub struct ShellPanelRecord {
    /// Compositor-assigned numeric panel identifier (also used as `MemfdPanelHost` key).
    pub id: PanelId,
    /// Stable symbolic panel identifier declared by `kylver-shell` (e.g. `"bar:DP-1"`).
    pub panel_key: String,
    /// Wayland surface receiving native seat pointer/keyboard/touch events.
    pub surface: WlSurface,
    /// Protocol resource handle for emitting `configure`, `frame_done`, and `closed`.
    pub resource: KylverShellPanelV1,
    /// Owning trusted Wayland client ID.
    pub client_id: ClientId,
    /// Semantic desktop chrome role (`Bar`, `Launcher`, `Panel`, `Modal`, `Hud`, `Notification`).
    pub role: PanelRole,
    /// Compositor Z-order layer (`Background`..`Overlay`).
    pub layer: PanelLayer,
    /// Pinned compositor output identifier (`None` for unpinned panels such as launchers/modals
    /// that track the focused output).
    pub output_id: Option<OutputId>,
    /// Transient output override pinning an otherwise unpinned overlay (such as `hdr-popover`)
    /// to its target window's output while open.
    pub pinned_output_override: Option<OutputId>,
    /// Deadline protecting an in-flight hidden transient pin from premature `reanchor_panels`
    /// expiry before the client acknowledges with `set_visible(true)`.
    pub pinned_open_deadline: Option<Instant>,
    /// Optional panel-local frosted-glass blur and shadow rectangle (`set_blur_rect`, v7).
    pub custom_blur_rect: Option<PanelBlurRect>,
    /// Target output connector name, if known.
    pub output_name: Option<String>,
    /// Logical output-local geometry set via `set_geometry`.
    pub geometry: PanelGeometry,
    /// Fractional scale (in 1/120ths) last sent to the panel in `configure`. The shell renders
    /// Rune instances in physical pixels at this scale, so the panel's render target is sized
    /// `geometry * scale_120 / 120` (see [`Self::physical_size`]).
    pub scale_120: u32,
    /// Reserved output edge set via `set_exclusive_zone`.
    pub exclusive_edge: Edge,
    /// Reserved edge thickness in logical pixels.
    pub exclusive_size: i32,
    /// Keyboard focus policy (`None`, `OnDemand`, `Exclusive`).
    pub keyboard_interactivity: KeyboardInteractivity,
    /// Whether the panel is currently visible and eligible for compositing & input.
    pub visible: bool,
    pub(crate) freshness: CommitFreshness,
    #[cfg(debug_assertions)]
    pub(crate) inspection_epoch: u64,
    pub(crate) protection: Protection,
    /// Validated ring layout of the currently attached `memfd` ring, if any.
    pub ring_layout: Option<RingLayout>,
    /// Duplicated `memfd` handle + byte length retained so `MemfdPanelHost` can cleanly fall back
    /// from DMA-BUF to `Offscreen` pixel rendering and re-attach rings at runtime.
    pub ring_fd: Option<(OwnedFd, usize)>,
    /// Newly attached `ShmRingReader` awaiting handoff to `MemfdPanelHost`.
    pub pending_ring: Option<ShmRingReader>,
    /// Latest `commit_frame` awaiting consumption by `MemfdPanelHost` in GPU-backed backends.
    pub pending_commit: Option<FrameCommitMeta>,
    /// Superseded unconsumed commits whose incremental dirty `R8` glyph atlas rows still reside in
    /// untouched ring slots and must be synced into `MemfdPanelHost`'s `MirrorAtlas` ahead of
    /// [`Self::pending_commit`].
    pub superseded_atlas_commits: Vec<FrameCommitMeta>,
    /// Frosted-glass backdrop blur and opacity metadata from the latest commit.
    pub last_glass: PanelGlassSpec,
    /// Whether the panel requested another animation frame on its latest commit.
    pub wants_next_frame: bool,
    /// Sequence number of the last acknowledged frame.
    pub last_frame_seq: Option<u32>,
}

/// Physical render-target size for a panel of `logical` size at `scale_120` (1/120ths, clamped to
/// at least 0.5x), rounded up and at least `1x1`.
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

    /// Returns the panel's render-target size in physical pixels: its logical geometry at the
    /// scale last configured, rounded up so no rendered row or column is cut off.
    #[must_use]
    pub fn physical_size(&self) -> (u32, u32) {
        physical_panel_size((self.geometry.width, self.geometry.height), self.scale_120)
    }

    /// Returns the panel's permanent output pin, falling back to any active transient override
    /// (such as `hdr-popover` pinned to its target window's output while open).
    #[must_use]
    pub const fn effective_output_id(&self) -> Option<OutputId> {
        match self.output_id {
            Some(id) => Some(id),
            None => self.pinned_output_override,
        }
    }

    /// Keep overlay visibility over fullscreen clients, but paint the recording
    /// boundary in the first pass above windows, behind interactive chrome.
    pub(crate) fn paint_layer(&self) -> PanelLayer {
        if self.panel_key == crate::capture::CAPTURE_HUD_PANEL_KEY {
            PanelLayer::Bar
        } else {
            self.layer
        }
    }

    /// Builds a serializable [`PanelSummary`] for `CompositorSnapshot` and `kylverctl shell list`.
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

    /// Re-opens a fresh [`ShmRingReader`] from the retained `memfd` descriptor (used when
    /// `MemfdPanelHost` switches to `Offscreen` RGBA8 fallback after a runtime DMA-BUF import
    /// failure).
    #[must_use]
    pub fn reopen_ring_reader(&self) -> Option<ShmRingReader> {
        let (fd, byte_size) = self.ring_fd.as_ref()?;
        let cloned = fd.try_clone().ok()?;
        ShmRingReader::from_fd(cloned, *byte_size).ok()
    }
}

/// Stable panel identifier for the live HDR controls overlay (`HdrPopoverSurface`).
pub const HDR_POPOVER_PANEL_KEY: &str = "hdr-popover";

pub const LUAU_PANEL_KEY: &str = "luau-panel";

impl ShellProtocolState {
    /// Returns `true` if any visible panel has role [`PanelRole::Launcher`] or holds exclusive
    /// keyboard interactivity (used to keep the software pointer cursor visible on TTY DRM).
    #[must_use]
    pub fn has_visible_overlay_or_launcher(&self) -> bool {
        self.panels.values().any(|panel| {
            panel.visible
                && (panel.role == PanelRole::Launcher
                    || panel.keyboard_interactivity == KeyboardInteractivity::Exclusive)
        })
    }

    /// Returns `true` if the interactive screen/video capture overlay (`capture-overlay`) is
    /// currently visible.
    #[must_use]
    pub fn is_capture_overlay_visible(&self) -> bool {
        self.panels.values().any(|panel| {
            panel.visible && panel.panel_key == crate::capture::CAPTURE_OVERLAY_PANEL_KEY
        })
    }

    /// Returns the registered `hdr-popover` panel record, if mounted.
    #[must_use]
    pub fn hdr_popover_panel(&self) -> Option<&ShellPanelRecord> {
        self.panels
            .values()
            .find(|panel| panel.panel_key == HDR_POPOVER_PANEL_KEY)
    }

    /// Returns a mutable reference to the registered `hdr-popover` panel record, if mounted.
    #[must_use]
    pub fn hdr_popover_panel_mut(&mut self) -> Option<&mut ShellPanelRecord> {
        self.panels
            .values_mut()
            .find(|panel| panel.panel_key == HDR_POPOVER_PANEL_KEY)
    }

    /// Returns `true` if `hdr-popover` is currently visible.
    #[must_use]
    pub fn is_hdr_popover_visible(&self) -> bool {
        self.hdr_popover_panel().is_some_and(|panel| panel.visible)
    }

    /// Returns the `hdr-popover` surface when it is the topmost visible panel holding exclusive
    /// keyboard focus (so outside-dismiss never hijacks `capture-overlay` or security modals).
    #[must_use]
    pub fn topmost_exclusive_hdr_popover_surface(&self) -> Option<WlSurface> {
        let exclusive = self.exclusive_keyboard_surface()?;
        self.hdr_popover_panel()
            .filter(|panel| panel.visible && panel.surface == exclusive)
            .map(|panel| panel.surface.clone())
    }

    /// Returns the topmost visible panel requesting [`KeyboardInteractivity::Exclusive`], if any.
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

    /// Returns visible panels ordered front-to-back by paint layer, tier and newest [`PanelId`].
    #[must_use]
    pub fn visible_panels_front_to_back(&self) -> Vec<&ShellPanelRecord> {
        let mut list: Vec<&ShellPanelRecord> =
            self.panels.values().filter(|panel| panel.visible).collect();
        list.sort_by_key(|panel| panel_stacking_key(panel));
        list.reverse();
        list
    }

    /// Finds the panel owning `surface`, if any.
    #[must_use]
    pub fn panel_for_surface(&self, surface: &WlSurface) -> Option<&ShellPanelRecord> {
        self.panels.values().find(|panel| panel.surface == *surface)
    }
}

/// Numeric Z-order rank for [`PanelLayer`] (higher renders and hit-tests in front).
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

/// Deterministic Z-order and exclusive keyboard focus key for a shell panel (higher sorts in
/// front).
///
/// `capture-overlay` takes precedence over `luau-modal`, which sorts above `launcher` and
/// `hdr-popover`. The passive recording border trails even the bar regardless of mount order.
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

/// Wire string name for [`PanelRole`] used in [`PanelSummary`].
#[must_use]
pub const fn panel_role_name(role: PanelRole) -> &'static str {
    match role {
        PanelRole::Bar => "bar",
        PanelRole::Launcher => "launcher",
        PanelRole::Panel => "panel",
        PanelRole::Modal => "modal",
        PanelRole::Hud => "hud",
        PanelRole::Notification => "notification",
        _ => "panel",
    }
}

/// Wire string name for [`PanelLayer`] used in [`PanelSummary`].
#[must_use]
pub const fn panel_layer_name(layer: PanelLayer) -> &'static str {
    layer_metadata(layer).1
}
