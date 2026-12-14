//! Declarative shell panel specs, reactive [`SurfaceContext`], [`ShellAction`] dispatch,
//! [`ShellComponent`], and [`PanelDriver`] abstractions for `kylver_shell_v1`.

use std::os::fd::BorrowedFd;
use std::sync::{Arc, mpsc};

use kylver_protocol::shm_ring::{FrameCommitMeta, PanelGlassSpec};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    DpmsMode as ProtocolDpmsMode, Edge as ProtocolEdge,
    KeyboardInteractivity as ProtocolKeyboardInteractivity, PanelLayer as ProtocolPanelLayer,
    PanelRole as ProtocolPanelRole,
};
pub use kylver_services::BarEdge;
use kylver_services::{ServiceSlice, SessionPowerAction, ShellSnapshot};
use rune::{Cx, El, KeyEvent, KeyModifierState, Mods, PointerButton, TouchPhase, Tx};
use serde::{Deserialize, Serialize};

use crate::overlay_host::LogicalRect;
use crate::panel_runtime::PanelRuntimeError;

/// Canonical `panel_id` used for the interactive full-screen capture selection overlay.
pub const CAPTURE_OVERLAY_SURFACE_ID: &str = "capture-overlay";
/// Canonical `panel_id` used for the click-through active-recording border HUD.
pub const CAPTURE_HUD_SURFACE_ID: &str = "capture-hud";
/// Canonical `panel_id` used for the click-through floating bar/panel tooltip surface.
pub const TOOLTIP_SURFACE_ID: &str = "bar-tooltip";

/// Default logical output width used before the first `wl_output` / `configure` event arrives.
pub const DEFAULT_OUTPUT_WIDTH: f32 = 1440.0;
/// Default logical output height used before the first `wl_output` / `configure` event arrives.
pub const DEFAULT_OUTPUT_HEIGHT: f32 = 900.0;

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

/// Live Wayland output descriptor tracked from `wl_output` globals and panel `configure` events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputInfo {
    /// Wayland registry global name for this `wl_output`.
    pub global_name: u32,
    /// Connector name reported by the compositor (e.g. `"DP-1"`, `"eDP-1"`).
    pub connector_name: String,
    /// Logical output width in Wayland points (accounting for scale and 90°/270° transforms).
    pub logical_width: f32,
    /// Logical output height in Wayland points (accounting for scale and 90°/270° transforms).
    pub logical_height: f32,
    /// Effective output scale factor (integer or fractional, always `> 0.0`).
    pub scale: f32,
    /// Refresh rate in millihertz (e.g. `120_000` for 120 Hz), or `0` if unknown.
    pub refresh_mhz: u32,
}

impl OutputInfo {
    /// Creates an [`OutputInfo`] with normalized finite dimensions and scale.
    #[must_use]
    pub fn new(
        global_name: u32,
        connector_name: impl Into<String>,
        logical_width: f32,
        logical_height: f32,
        scale: f32,
        refresh_mhz: u32,
    ) -> Self {
        let name = connector_name.into();
        let connector_name = if name.trim().is_empty() {
            format!("wl-output-{global_name}")
        } else {
            name
        };
        let eff_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let eff_w = if logical_width.is_finite() && logical_width > 0.0 {
            logical_width
        } else {
            DEFAULT_OUTPUT_WIDTH
        };
        let eff_h = if logical_height.is_finite() && logical_height > 0.0 {
            logical_height
        } else {
            DEFAULT_OUTPUT_HEIGHT
        };
        Self {
            global_name,
            connector_name,
            logical_width: eff_w,
            logical_height: eff_h,
            scale: eff_scale,
            refresh_mhz,
        }
    }

    /// Returns the output's logical `(width, height)` in points.
    #[must_use]
    pub const fn logical_size(&self) -> (f32, f32) {
        (self.logical_width, self.logical_height)
    }

    /// Returns the output's scale factor encoded in Wayland `1/120` fractional units.
    #[must_use]
    pub fn scale_120(&self) -> u32 {
        let scaled = (self.scale * 120.0).round();
        if scaled.is_finite() && scaled >= 1.0 {
            scaled as u32
        } else {
            120
        }
    }
}

/// Lifecycle notification emitted whenever the Wayland `wl_output` topology changes.
#[derive(Clone, Debug, PartialEq)]
pub enum OutputChangeEvent {
    /// A new Wayland output became available.
    Added(OutputInfo),
    /// An existing Wayland output changed geometry, scale, transform, or name.
    Updated(OutputInfo),
    /// A Wayland output was removed by the compositor.
    Removed {
        /// Registry global name of the removed output.
        global_name: u32,
        /// Connector name of the removed output.
        connector_name: String,
    },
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

/// Declarative screen placement for a `kylver_shell_panel_v1` surface.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum SurfacePlacement {
    /// Edge-anchored horizontal or vertical bar spanning the output edge.
    Bar {
        /// Screen edge where the bar is attached.
        edge: BarEdge,
        /// Bar thickness in logical pixels (height for top/bottom, width for left/right).
        thickness: f32,
        /// Horizontal inset applied on both ends when floating bar mode is active.
        floating_margin_x: f32,
        /// Vertical inset applied when floating bar mode is active.
        floating_margin_y: f32,
    },
    /// Explicitly positioned output-local logical rectangle.
    Rect(LogicalRect),
    /// Full-output overlay covering `(0, 0, output_width, output_height)`.
    FullScreen,
}

impl SurfacePlacement {
    /// Returns `true` if this placement describes a screen-edge bar.
    #[must_use]
    pub const fn is_bar(&self) -> bool {
        matches!(self, Self::Bar { .. })
    }

    /// Returns the anchored [`BarEdge`] for bar placements, or `None` otherwise.
    #[must_use]
    pub const fn bar_edge(&self) -> Option<BarEdge> {
        match *self {
            Self::Bar { edge, .. } => Some(edge),
            Self::Rect(_) | Self::FullScreen => None,
        }
    }

    /// Resolves this placement into an output-local [`LogicalRect`] for `output_size`.
    #[must_use]
    pub fn resolve_rect(&self, output_size: (f32, f32), floating: bool) -> LogicalRect {
        let mon_w = if output_size.0.is_finite() && output_size.0 >= 1.0 {
            output_size.0
        } else {
            DEFAULT_OUTPUT_WIDTH
        };
        let mon_h = if output_size.1.is_finite() && output_size.1 >= 1.0 {
            output_size.1
        } else {
            DEFAULT_OUTPUT_HEIGHT
        };

        match *self {
            Self::Bar {
                edge,
                thickness,
                floating_margin_x,
                floating_margin_y,
            } => {
                let t = if thickness.is_finite() && thickness > 0.0 {
                    thickness
                } else {
                    30.0
                };
                let fx = if floating && floating_margin_x.is_finite() && floating_margin_x > 0.0 {
                    floating_margin_x
                } else {
                    0.0
                };
                let fy = if floating && floating_margin_y.is_finite() && floating_margin_y > 0.0 {
                    floating_margin_y
                } else {
                    0.0
                };
                match edge {
                    BarEdge::Top => {
                        let w = (mon_w - 2.0 * fx).clamp(1.0, mon_w);
                        let h = t.min(mon_h);
                        let max_y = (mon_h - h).max(0.0);
                        LogicalRect {
                            x: ((mon_w - w) * 0.5).clamp(0.0, (mon_w - w).max(0.0)),
                            y: fy.min(max_y),
                            width: w,
                            height: h,
                        }
                    }
                    BarEdge::Bottom => {
                        let w = (mon_w - 2.0 * fx).clamp(1.0, mon_w);
                        let h = t.min(mon_h);
                        let max_y = (mon_h - h).max(0.0);
                        LogicalRect {
                            x: ((mon_w - w) * 0.5).clamp(0.0, (mon_w - w).max(0.0)),
                            y: (max_y - fy).max(0.0),
                            width: w,
                            height: h,
                        }
                    }
                    BarEdge::Left => {
                        let w = t.min(mon_w);
                        let h = (mon_h - 2.0 * fy).clamp(1.0, mon_h);
                        let max_x = (mon_w - w).max(0.0);
                        LogicalRect {
                            x: fx.min(max_x),
                            y: ((mon_h - h) * 0.5).clamp(0.0, (mon_h - h).max(0.0)),
                            width: w,
                            height: h,
                        }
                    }
                    BarEdge::Right => {
                        let w = t.min(mon_w);
                        let h = (mon_h - 2.0 * fy).clamp(1.0, mon_h);
                        let max_x = (mon_w - w).max(0.0);
                        LogicalRect {
                            x: (max_x - fx).max(0.0),
                            y: ((mon_h - h) * 0.5).clamp(0.0, (mon_h - h).max(0.0)),
                            width: w,
                            height: h,
                        }
                    }
                }
            }
            Self::Rect(rect) => LogicalRect {
                x: if rect.x.is_finite() { rect.x } else { 0.0 },
                y: if rect.y.is_finite() { rect.y } else { 0.0 },
                width: if rect.width.is_finite() && rect.width >= 1.0 {
                    rect.width
                } else {
                    1.0
                },
                height: if rect.height.is_finite() && rect.height >= 1.0 {
                    rect.height
                } else {
                    1.0
                },
            },
            Self::FullScreen => LogicalRect {
                x: 0.0,
                y: 0.0,
                width: mon_w,
                height: mon_h,
            },
        }
    }
}

/// Declarative metadata describing a managed `kylver_shell_panel_v1` surface.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurfaceSpec {
    /// Stable shell panel identifier (e.g. `"bar:DP-1"`, `"launcher"`).
    pub panel_id: String,
    /// Semantic role of the panel.
    pub role: PanelRole,
    /// Compositor Z-ordering layer.
    pub layer: SurfaceLayer,
    /// Edge or geometric placement strategy on its assigned output.
    pub placement: SurfacePlacement,
    /// Optional exclusive zone reservation `(edge, thickness_px)`.
    pub exclusive_zone: Option<(BarEdge, u32)>,
    /// Keyboard focus policy while the panel is visible.
    pub keyboard_mode: KeyboardMode,
    /// Whether the panel starts visible immediately upon mounting.
    pub initially_visible: bool,
    /// Frosted-glass backdrop blur radius in logical pixels (`0` disables blur).
    pub glass_blur_px: u32,
    /// Surface opacity in `0..=255` (`255` = fully opaque).
    pub glass_opacity_u8: u8,
}

impl SurfaceSpec {
    /// Builds a default docked status bar specification for `panel_id`, `edge`, and `thickness`.
    #[must_use]
    pub fn bar(panel_id: impl Into<String>, edge: BarEdge, thickness: f32) -> Self {
        let zone_px = if thickness.is_finite() && thickness > 0.0 {
            thickness.ceil() as u32
        } else {
            30
        };
        Self {
            panel_id: panel_id.into(),
            role: PanelRole::Bar,
            layer: SurfaceLayer::Bar,
            placement: SurfacePlacement::Bar {
                edge,
                thickness: thickness.max(1.0),
                floating_margin_x: 8.0,
                floating_margin_y: 6.0,
            },
            exclusive_zone: Some((edge, zone_px)),
            keyboard_mode: KeyboardMode::None,
            initially_visible: true,
            glass_blur_px: 0,
            glass_opacity_u8: u8::MAX,
        }
    }

    /// Builds a default fullscreen interactive launcher specification (hidden on start,
    /// `Overlay` layer, `Exclusive` keyboard grab while visible).
    #[must_use]
    pub fn launcher(panel_id: impl Into<String>) -> Self {
        Self {
            panel_id: panel_id.into(),
            role: PanelRole::Launcher,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::Exclusive,
            initially_visible: false,
            glass_blur_px: 18,
            glass_opacity_u8: 235,
        }
    }

    /// Builds a fullscreen interactive screen/video capture overlay specification (hidden on start,
    /// `Overlay` layer, `Exclusive` keyboard grab while visible).
    #[must_use]
    pub fn capture_overlay() -> Self {
        Self {
            panel_id: CAPTURE_OVERLAY_SURFACE_ID.to_owned(),
            role: PanelRole::Modal,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::Exclusive,
            initially_visible: false,
            glass_blur_px: 0,
            glass_opacity_u8: u8::MAX,
        }
    }

    /// Builds a click-through fullscreen recording border HUD specification (hidden when idle,
    /// `PanelRole::Hud`, `Overlay` layer, zero keyboard focus).
    #[must_use]
    pub fn capture_hud() -> Self {
        Self {
            panel_id: CAPTURE_HUD_SURFACE_ID.to_owned(),
            role: PanelRole::Hud,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::None,
            initially_visible: false,
            glass_blur_px: 0,
            glass_opacity_u8: u8::MAX,
        }
    }

    /// Builds a click-through floating bar/panel tooltip surface specification (hidden when idle,
    /// [`PanelRole::Hud`], [`SurfaceLayer::Overlay`], [`KeyboardMode::None`], zero backdrop blur).
    #[must_use]
    pub fn tooltip() -> Self {
        Self {
            panel_id: TOOLTIP_SURFACE_ID.to_owned(),
            role: PanelRole::Hud,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::Rect(LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            }),
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::None,
            initially_visible: false,
            glass_blur_px: 0,
            glass_opacity_u8: u8::MAX,
        }
    }

    /// Builds a fixed-rectangle panel specification.
    #[must_use]
    pub fn rect(
        panel_id: impl Into<String>,
        role: PanelRole,
        layer: SurfaceLayer,
        rect: LogicalRect,
    ) -> Self {
        Self {
            panel_id: panel_id.into(),
            role,
            layer,
            placement: SurfacePlacement::Rect(rect),
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::OnDemand,
            initially_visible: false,
            glass_blur_px: 14,
            glass_opacity_u8: 240,
        }
    }

    /// Returns the default [`PanelGlassSpec`] declared by this surface spec.
    #[must_use]
    pub const fn glass_spec(&self) -> PanelGlassSpec {
        PanelGlassSpec {
            blur_px: self.glass_blur_px,
            opacity_u8: self.glass_opacity_u8,
        }
    }

    /// Resolves this panel's output-local logical rectangle for `output_size` and floating mode.
    #[must_use]
    pub fn resolve_geometry(&self, output_size: (f32, f32), floating: bool) -> LogicalRect {
        self.placement.resolve_rect(output_size, floating)
    }
}

/// Immutable reactive state snapshot and geometry context delivered to a shell panel.
#[derive(Clone, Debug)]
pub struct SurfaceContext {
    /// Stable panel identifier.
    pub panel_id: String,
    /// Shared immutable snapshot of all reactive shell services.
    pub snapshot: Arc<ShellSnapshot>,
    /// Assigned Wayland output info, if bound to a specific output.
    pub output: Option<OutputInfo>,
    /// Current logical panel viewport `(width, height)` in points.
    pub logical_size: (f32, f32),
    /// Active fractional or integer output scale factor.
    pub scale: f32,
    /// Whether this panel is currently visible.
    pub visible: bool,
    /// Identifier of the bar widget currently owning an active popup/panel, if any.
    pub active_popout_owner: Option<String>,
}

impl SurfaceContext {
    /// Creates a new [`SurfaceContext`] for `panel_id`.
    #[must_use]
    pub fn new(
        panel_id: impl Into<String>,
        snapshot: Arc<ShellSnapshot>,
        output: Option<OutputInfo>,
        logical_size: (f32, f32),
        scale: f32,
        visible: bool,
    ) -> Self {
        Self {
            panel_id: panel_id.into(),
            snapshot,
            output,
            logical_size,
            scale: if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            },
            visible,
            active_popout_owner: None,
        }
    }

    /// Returns `true` if `owner_id` currently owns an open popup or panel.
    #[must_use]
    pub fn is_popout_owner(&self, owner_id: &str) -> bool {
        self.active_popout_owner.as_deref() == Some(owner_id)
    }

    /// Returns the connector name of this panel's assigned output, if known.
    #[must_use]
    pub fn output_name(&self) -> Option<&str> {
        self.output.as_ref().map(|o| o.connector_name.as_str())
    }

    /// Returns the assigned output's logical `(width, height)`, falling back to the panel's own
    /// logical size or default monitor dimensions.
    #[must_use]
    pub fn output_size(&self) -> (f32, f32) {
        self.output.as_ref().map_or_else(
            || {
                let w = if self.logical_size.0.is_finite() && self.logical_size.0 >= 1.0 {
                    self.logical_size.0
                } else {
                    DEFAULT_OUTPUT_WIDTH
                };
                let h = if self.logical_size.1.is_finite() && self.logical_size.1 >= 1.0 {
                    self.logical_size.1
                } else {
                    DEFAULT_OUTPUT_HEIGHT
                };
                (w, h)
            },
            OutputInfo::logical_size,
        )
    }
}

/// Typed actions emitted by shell components to drive the compositor, services, or [`crate::ShellHost`].
#[derive(Clone, Debug, PartialEq)]
pub enum ShellAction {
    /// Activate a 1-based compositor workspace.
    SwitchWorkspace(u32),
    /// Cycle the active workspace to the next registered layout plugin.
    CycleLayout,
    /// Select a named layout plugin on the active workspace.
    SetLayout(String),
    /// Focus a compositor top-level window by 64-bit identifier.
    FocusWindow(u64),
    /// Request closure of a compositor top-level window by 64-bit identifier.
    CloseWindow(u64),
    /// Toggle floating mode on a compositor top-level window by 64-bit identifier.
    ToggleFloat(u64),
    /// Reload theme TOML files locally and notify the compositor.
    ReloadTheme,
    /// Reveal a mounted shell panel by `panel_id`.
    ShowPanel(String),
    /// Hide a mounted shell panel by `panel_id`.
    HidePanel(String),
    /// Toggle visibility of a mounted shell panel by `panel_id`.
    TogglePanel(String),
    /// Toggle the launcher panel, optionally navigating to `route`.
    ToggleLauncher(Option<String>),
    /// Reveal the launcher panel, optionally navigating to `route`.
    ShowLauncher(Option<String>),
    /// Hide the launcher panel and release its keyboard grab.
    HideLauncher,
    /// Explicitly set visibility on panel `id`.
    SetPanelVisibility {
        /// Stable panel identifier.
        id: String,
        /// Target visibility state.
        visible: bool,
    },
    /// Dynamically update keyboard interactivity on panel `id`.
    SetKeyboardMode {
        /// Stable panel identifier.
        id: String,
        /// New keyboard focus policy.
        mode: KeyboardMode,
    },
    /// Spawn a detached desktop application inheriting `WAYLAND_DISPLAY` / `DISPLAY`.
    LaunchApp {
        /// Executable name or path.
        program: String,
        /// Command-line arguments passed directly to `program`.
        args: Vec<String>,
        /// When `true`, wrap `program` inside the user's terminal emulator.
        terminal: bool,
    },
    /// Open a local file or directory path via `xdg-open`.
    OpenFile(String),
    /// Pin a launcher item identifier in `pins.toml`.
    PinItem(String),
    /// Unpin a launcher item identifier in `pins.toml`.
    UnpinItem(String),
    /// Apply a named bundled theme preset locally in `ServiceHub`.
    ApplyThemePreset(String),
    /// Open a standalone Luau modal extension by ID or command alias (e.g.
    /// `"kylver.wallpaper-picker"` or `"menu.confirm"`) with structured JSON arguments.
    OpenModal {
        /// Target modal extension ID or command alias.
        modal_id: String,
        /// Structured JSON arguments forwarded to the modal's `on_open` handler.
        args: serde_json::Value,
    },
    /// Open or focus the standalone Kylver Desktop Settings window, optionally navigating to a
    /// specific page slug (e.g. `"appearance"`, `"notifications"`).
    OpenSettings(Option<String>),
    /// Dismiss the currently active anchored popup/panel and clear its bar owner highlight.
    DismissPopout,
    /// Display a floating shell tooltip for `owner` anchored to its real output-local widget rect.
    ShowTooltip {
        /// Owning widget or extension identifier.
        owner: String,
        /// Tooltip text to display.
        text: String,
        /// Output-local logical anchor rect of the hovered widget, if captured directly.
        anchor_rect: Option<LogicalRect>,
        /// Optional connector name of the monitor hosting the hovered widget.
        monitor_name: Option<String>,
        /// Optional Wayland `wl_output` registry global ID of the monitor hosting the widget.
        monitor_global_id: Option<u32>,
        /// Whether this tooltip originated from an anchored popup/panel rather than the status bar.
        is_panel: bool,
    },
    /// Hide an active or pending shell tooltip (scoped to `owner` when `Some`, or unconditionally
    /// when `None`).
    HideTooltip {
        /// Optional owning widget identifier whose tooltip should be dismissed.
        owner: Option<String>,
    },
    /// Open the interactive Rune capture overlay (`mode`: `"screenshot"` or `"video"`).
    OpenCaptureOverlay(Option<String>),
    /// Close/hide the interactive Rune capture overlay.
    CloseCaptureOverlay,
    /// Send a `kylver_shell_manager_v1.capture_request` to the compositor.
    CaptureRequest {
        /// Capture action tag (e.g. `"screenshot"`, `"record-start"`, `"record-stop"`).
        action: String,
        /// JSON-encoded [`kylver_protocol::ipc::CaptureAction`] payload.
        args_json: String,
    },
    /// Request the compositor to update native Night Light settings via
    /// `kylver_shell_manager_v1.set_night_light` (protocol v3).
    SetNightLight {
        /// Whether Night Light should be enabled.
        enabled: bool,
        /// Target color temperature in Kelvin (`0` keeps the compositor's current target).
        temperature_k: u32,
        /// Mode string (`""` keeps current mode, or `"off"`, `"manual"`, `"schedule"`,
        /// `"auto-solar"`).
        mode: String,
    },
    /// Request the compositor to update display output DPMS power state via
    /// `kylver_shell_manager_v1.set_dpms` (protocol v4).
    SetDpms {
        /// Target DPMS power mode (`Off`, `On`, or `Toggle`).
        mode: DpmsMode,
        /// Optional connector name (`None` targets all connected outputs).
        output_name: Option<String>,
    },
    /// Request compositor-supervised session lock via `kylver_shell_manager_v1.request_lock`
    /// (protocol v4).
    RequestLock,
    /// Cycle the active XKB keyboard layout by a signed `delta` (`+1` next, `-1` previous) via
    /// `kylver_shell_manager_v1.switch_keyboard_layout` (protocol v5).
    SwitchKeyboardLayout(i32),
    /// Activate a specific zero-based XKB keyboard layout group via
    /// `kylver_shell_manager_v1.set_keyboard_layout_index` (protocol v5).
    SetKeyboardLayoutIndex(u32),
    /// Request a session or machine power transition, routing destructive actions through the
    /// unified confirmation modal unless `skip_confirm` is `true` or confirmation is disabled.
    RequestSessionAction {
        /// Target session or power transition action.
        action: SessionPowerAction,
        /// When `true`, bypass the confirmation modal and execute immediately.
        skip_confirm: bool,
    },
    /// Immediately execute a confirmed session or machine power transition via compositor Wayland
    /// transport (`Lock` / `Logout`) or native `systemd-logind` (`Suspend` / `Reboot` / `Shutdown`).
    ExecuteSessionAction(SessionPowerAction),
    /// Wake dimmed backlight and DPMS-off displays in response to
    /// `org.freedesktop.ScreenSaver.SimulateUserActivity()`.
    SimulateUserActivity,
    /// Request an immediate redraw of mounted visible surfaces (e.g. after Luau state or timer updates).
    RequestRedraw,
    /// Gracefully shut down only the `kylver-shell` daemon process.
    Quit,
    /// Copy text (e.g. an inline calculator result) to the Wayland clipboard.
    CopyToClipboard {
        /// Exact text payload placed on the clipboard.
        text: String,
        /// Short toast/footer confirmation label (e.g. `"Copied 42"`).
        feedback: String,
    },
    /// Execute an arbitrary desktop command from the `>` command runner and record history.
    RunCommand {
        /// Full command line string to tokenize & execute.
        command: String,
        /// When `true`, wrap inside the user's detected terminal emulator.
        terminal: bool,
    },
    /// Request the compositor to end the user desktop session cleanly (`kylver_shell_manager_v1`
    /// v2 `quit_session`), falling back to exiting `kylver-shell` when connected to a v1
    /// compositor.
    QuitSession,
}

impl ShellAction {
    /// Constructs [`ShellAction::OpenModal`] with an empty JSON object (`{}`) as arguments.
    #[must_use]
    pub fn open_modal(modal_id: impl Into<String>) -> Self {
        Self::OpenModal {
            modal_id: modal_id.into(),
            args: serde_json::json!({}),
        }
    }

    /// Constructs [`ShellAction::OpenModal`] with explicit structured JSON `args`.
    #[must_use]
    pub fn open_modal_with_args(modal_id: impl Into<String>, args: serde_json::Value) -> Self {
        Self::OpenModal {
            modal_id: modal_id.into(),
            args,
        }
    }
}

/// Thread-safe handle allowing any component event handler to queue [`ShellAction`]s back to
/// [`crate::ShellHost`].
#[derive(Clone)]
pub struct ShellDispatcher {
    handler: Arc<dyn Fn(ShellAction) + Send + Sync>,
}

impl std::fmt::Debug for ShellDispatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellDispatcher").finish_non_exhaustive()
    }
}

impl ShellDispatcher {
    /// Creates a new dispatcher backed by `handler`.
    #[must_use]
    pub fn new(handler: impl Fn(ShellAction) + Send + Sync + 'static) -> Self {
        Self {
            handler: Arc::new(handler),
        }
    }

    /// Creates a dispatcher that forwards [`ShellAction`]s into a `calloop` channel.
    #[must_use]
    pub fn from_calloop(sender: calloop::channel::Sender<ShellAction>) -> Self {
        Self::new(move |action| {
            if let Err(err) = sender.send(action) {
                tracing::debug!(error = %err, "shell action channel closed");
            }
        })
    }

    /// Creates a dispatcher that forwards [`ShellAction`]s into a standard `mpsc` channel.
    #[must_use]
    pub fn from_mpsc(sender: mpsc::Sender<ShellAction>) -> Self {
        Self::new(move |action| {
            let _ = sender.send(action);
        })
    }

    /// Creates a no-op dispatcher (useful for isolated unit tests and previews).
    #[must_use]
    pub fn noop() -> Self {
        Self::new(|_| {})
    }

    /// Dispatches a [`ShellAction`] to the shell host.
    pub fn dispatch(&self, action: ShellAction) {
        (self.handler)(action);
    }
}

/// Snapshot of a panel's active text-input (IME) eligibility, password security hint, and
/// surface-local caret rectangle.
///
/// Reported by [`PanelDriver::ime_state`] after each frame step so [`crate::ShellHost`] can
/// synchronize `zwp_text_input_v3` (`enable`/`disable`, `set_content_type`, and
/// `set_cursor_rectangle`) without sending redundant commits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelImeState {
    /// `true` when an editable text input (normal or secure) or `El::ime_cursor` holds focus.
    pub enabled: bool,
    /// `true` when the focused text input is a password or secret field
    /// (`ContentHint::SensitiveData` + `ContentPurpose::Password`).
    pub secure: bool,
    /// Surface-local logical caret rectangle `[x, y, width, height]` for candidate window
    /// placement, if known.
    pub cursor_rect: Option<[i32; 4]>,
}

/// Object-safe runtime driver hosted by [`crate::ShellHost`] for each mounted shell panel.
///
/// Implemented automatically by [`crate::RunePanelComponent`] (for stateful concrete Rune
/// state types `S`) and [`crate::ComponentPanelDriver`] (for [`ShellComponent`] trait objects).
pub trait PanelDriver: 'static {
    /// Returns this panel's declarative [`SurfaceSpec`].
    fn spec(&self) -> &SurfaceSpec;

    /// Returns the reactive [`ServiceSlice`] domains that wake this panel on update.
    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &ServiceSlice::ALL
    }

    /// Returns a borrowed `memfd` file descriptor for `kylver_shell_panel_v1.attach_ring`.
    fn ring_fd(&self) -> BorrowedFd<'_>;

    /// Returns the total byte length of the active `memfd` ring.
    fn ring_byte_size(&self) -> u32;

    /// Returns `true` (and resets the flag) if the backing `memfd` ring was recreated (e.g. grew
    /// to hold more instances) and must be re-attached via `attach_ring`.
    fn take_ring_reattach(&mut self) -> bool;

    /// Updates the panel's logical viewport `(width, height)` and fractional/integer scale.
    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32);

    /// Updates panel visibility and invokes component show/hide hooks when visibility changes.
    fn set_visible(&mut self, visible: bool);

    /// Returns `true` when this panel is currently visible.
    fn is_visible(&self) -> bool;

    /// Applies an updated reactive [`SurfaceContext`].
    fn on_context(&mut self, ctx: &SurfaceContext);

    /// Forwards a panel-local pointer motion event into the CPU-only Rune runtime.
    fn on_pointer_move(&mut self, x: f32, y: f32);

    /// Forwards a panel-local pointer button press/release into the CPU-only Rune runtime.
    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool);

    /// Forwards a panel-local scroll delta `(dx, dy)` (Rune sign convention) into the runtime.
    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32);

    /// Notifies the runtime that the pointer left this panel surface.
    fn on_pointer_leave(&mut self);

    /// Notifies the runtime that this panel gained Wayland keyboard focus.
    fn on_keyboard_enter(&mut self);

    /// Notifies the runtime that this panel lost Wayland keyboard focus.
    fn on_keyboard_leave(&mut self);

    /// Forwards a translated keyboard press, auto-repeat, or release event.
    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool;

    /// Updates active keyboard modifiers and lock state.
    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState);

    /// Notifies the runtime that Wayland `zwp_text_input_v3` IME focus entered (`true`) or left
    /// (`false`) this panel surface.
    fn on_ime_focus(&mut self, _entered: bool) {}

    /// Delivers a committed `zwp_text_input_v3` preedit composition string and byte cursor range
    /// (`cursor_begin`, `cursor_end`; negative hides the cursor).
    fn on_ime_preedit(&mut self, _text: Option<String>, _cursor_begin: i32, _cursor_end: i32) {}

    /// Delivers committed `zwp_text_input_v3` text into the focused text input.
    fn on_ime_commit(&mut self, _text: String) {}

    /// Requests deletion of `before_length` bytes before and `after_length` bytes after the caret
    /// during a `zwp_text_input_v3.done` transaction.
    fn on_ime_delete_surrounding(&mut self, _before_length: u32, _after_length: u32) {}

    /// Returns this panel's active [`PanelImeState`] for `zwp_text_input_v3` synchronization.
    fn ime_state(&self) -> PanelImeState {
        PanelImeState::default()
    }

    /// Forwards a panel-local `wl_touch` event (`id`, `phase`, `(x, y)`, `time_ms`) into the
    /// runtime.
    fn on_touch(&mut self, _id: i32, _phase: TouchPhase, _x: f32, _y: f32, _time_ms: u32) {}

    /// Handles a relayed `launcher_command`, `bar_command`, or `shell_command` IPC action.
    ///
    /// # Errors
    /// Returns a human-readable error message sent back via `shell_reply`.
    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String>;

    /// Invalidates cached atlas tracking after a compositor `gpu_reset` so the next commit uploads
    /// all live `R8` glyph atlas rows (`0..max_seen_row`).
    fn on_gpu_reset(&mut self);

    /// Acknowledges compositor completion of `(slot_idx, frame_seq)`.
    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32);

    /// Returns `true` when this panel is dirty, animating, or needs an atlas resync.
    fn needs_frame(&self) -> bool;

    /// Steps Rune by `dt` seconds when needed, writes 128-byte instances and dirty `R8` atlas rows
    /// into the alternating `memfd` ring slot, drains queued component actions, and returns
    /// `Ok(Some(meta))` when a new frame should be committed (or `Ok(None)` when idle).
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if `memfd` ring I/O or allocation fails.
    fn step_frame(
        &mut self,
        dt: f64,
        dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError>;

    /// Returns the panel's current [`PanelGlassSpec`] (may vary dynamically with theme/config).
    fn glass_spec(&self) -> PanelGlassSpec {
        self.spec().glass_spec()
    }

    /// Returns the panel's current [`KeyboardMode`].
    fn keyboard_mode(&self) -> KeyboardMode {
        self.spec().keyboard_mode
    }

    /// Computes this panel's desired output-local logical rectangle on `output_size`.
    fn desired_geometry(&self, output_size: (f32, f32), floating: bool) -> LogicalRect {
        self.spec().resolve_geometry(output_size, floating)
    }

    /// Returns the panel's desired exclusive zone reservation `(edge, size_px)`, or `None` when
    /// hidden, floating, or non-bar.
    fn desired_exclusive_zone(&self, floating: bool) -> Option<(BarEdge, u32)> {
        if !self.is_visible() || (self.spec().placement.is_bar() && floating) {
            None
        } else {
            self.spec().exclusive_zone
        }
    }

    /// Returns this panel's explicit `wl_surface` input region in surface-local logical
    /// coordinates (`None` = entire panel geometry accepts input; `Some(vec![])` = full
    /// click-through; `Some(rects)` = union of interactive rectangles).
    fn input_region(&self) -> Option<Vec<LogicalRect>> {
        None
    }
}

/// Rune state container hosted inside [`crate::ComponentPanelDriver`] for [`ShellComponent`]
/// implementations.
pub struct ComponentHost {
    /// Mounted shell component.
    pub component: Box<dyn ShellComponent>,
    /// Latest reactive surface context.
    pub ctx: SurfaceContext,
    /// Action dispatcher back to [`crate::ShellHost`].
    pub dispatcher: ShellDispatcher,
}

impl ComponentHost {
    /// Creates a new [`ComponentHost`].
    #[must_use]
    pub fn new(
        component: Box<dyn ShellComponent>,
        ctx: SurfaceContext,
        dispatcher: ShellDispatcher,
    ) -> Self {
        Self {
            component,
            ctx,
            dispatcher,
        }
    }

    /// Emits a [`ShellAction`] through the host dispatcher.
    pub fn dispatch(&self, action: ShellAction) {
        self.dispatcher.dispatch(action);
    }
}

/// Modular desktop shell component rendered through a shared [`ComponentHost`] Rune state.
///
/// For components that benefit from owning a dedicated concrete Rune state type `S` (such as a
/// text-input-heavy launcher or rich status bar), see [`crate::RunePanelComponent`].
pub trait ShellComponent: 'static {
    /// Declares this component's panel role, layer, placement, and glass defaults.
    fn spec(&self) -> SurfaceSpec;

    /// Renders this component's Rune element tree from the latest [`SurfaceContext`].
    fn view(&self, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El;

    /// Returns the reactive [`ServiceSlice`] domains this component subscribes to.
    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &ServiceSlice::ALL
    }

    /// Optional lifecycle hook invoked when this panel is shown.
    fn on_show(&mut self) {}

    /// Optional lifecycle hook invoked when this panel is hidden.
    fn on_hide(&mut self) {}

    /// Optional lifecycle hook invoked whenever the host pushes an initial or updated
    /// [`SurfaceContext`] to this component (even while hidden).
    fn on_context(&mut self, _ctx: &SurfaceContext) {}

    /// Optional lifecycle hook invoked with [`rune::Tx`] whenever the host pushes an updated
    /// [`SurfaceContext`] to this component. Defaults to calling [`Self::on_context`].
    fn on_context_with_tx(&mut self, ctx: &SurfaceContext, _tx: &mut Tx) {
        self.on_context(ctx);
    }

    /// Returns this component's dynamic [`PanelGlassSpec`] for `ctx`.
    ///
    /// Defaults to [`Self::spec`]'s static glass metadata; components inheriting theme
    /// transparency and frosted-glass tokens should override this method.
    fn glass_spec(&self, _ctx: &SurfaceContext) -> PanelGlassSpec {
        self.spec().glass_spec()
    }

    /// Optional `(sans, mono)` CSS font-family stack applied to the component's [`rune::Runtime`]
    /// on initialization and whenever theme typography updates.
    fn font_families(&self, _ctx: &SurfaceContext) -> Option<(String, String)> {
        None
    }

    /// Optional keyboard handler for focusable panels (`KeyboardMode::OnDemand` / `Exclusive`).
    fn on_key(
        &mut self,
        _ctx: &SurfaceContext,
        _key: &KeyEvent,
        _tx: &mut Tx,
        _dispatcher: &ShellDispatcher,
    ) -> bool {
        false
    }

    /// Optional IPC command handler (`kylverctl shell dispatch <panel_id> <action> [args...]`).
    ///
    /// # Errors
    /// Returns a human-readable error message when `action` is unsupported or invalid.
    fn on_command(
        &mut self,
        action: &str,
        _args: &[String],
        _dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        Err(format!(
            "panel `{}` does not handle command `{action}`",
            self.spec().panel_id
        ))
    }

    /// Returns `true` when this component supplies an explicit `wl_surface` input region via
    /// [`Self::input_region`]. Defaults to `false` so standard panels skip element-tree inspection
    /// on frame commits.
    fn has_custom_input_region(&self) -> bool {
        false
    }

    /// Computes an explicit `wl_surface` input region in surface-local logical coordinates from
    /// the latest laid-out Rune `elements`.
    ///
    /// Return `None` to accept input across the full panel geometry (Wayland default),
    /// `Some(vec![])` for complete pass-through, or `Some(rects)` for bounded interactive regions.
    fn input_region(
        &self,
        _ctx: &SurfaceContext,
        _elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        None
    }

    /// Computes live output-local surface geometry for `output_size` and `floating` mode.
    ///
    /// Defaults to `None` so standard components fall back to `self.spec().resolve_rect(...)`.
    fn desired_geometry(
        &self,
        _ctx: &SurfaceContext,
        _output_size: (f32, f32),
        _floating: bool,
    ) -> Option<LogicalRect> {
        None
    }

    /// Computes live exclusive zone reservation `(edge, thickness_px)`.
    ///
    /// Defaults to `None` so standard components fall back to `self.spec().exclusive_zone` when
    /// visible and not floating.
    fn desired_exclusive_zone(
        &self,
        _ctx: &SurfaceContext,
        _visible: bool,
        _floating: bool,
    ) -> Option<Option<(BarEdge, u32)>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    #[test]
    fn surface_enums_map_to_protocol_wire_values() {
        assert_eq!(SurfaceLayer::Background.to_protocol() as u32, 0);
        assert_eq!(SurfaceLayer::Bottom.to_protocol() as u32, 1);
        assert_eq!(SurfaceLayer::Bar.to_protocol() as u32, 2);
        assert_eq!(SurfaceLayer::Top.to_protocol() as u32, 3);
        assert_eq!(SurfaceLayer::Overlay.to_protocol() as u32, 4);

        assert_eq!(PanelRole::Bar.to_protocol() as u32, 0);
        assert_eq!(PanelRole::Launcher.to_protocol() as u32, 1);
        assert_eq!(PanelRole::Panel.to_protocol() as u32, 2);
        assert_eq!(PanelRole::Modal.to_protocol() as u32, 3);
        assert_eq!(PanelRole::Hud.to_protocol() as u32, 4);
        assert_eq!(PanelRole::Notification.to_protocol() as u32, 5);

        assert_eq!(KeyboardMode::None.to_protocol() as u32, 0);
        assert_eq!(KeyboardMode::OnDemand.to_protocol() as u32, 1);
        assert_eq!(KeyboardMode::Exclusive.to_protocol() as u32, 2);
        assert!(!KeyboardMode::None.takes_keys());
        assert!(KeyboardMode::OnDemand.takes_keys());
        assert!(KeyboardMode::Exclusive.takes_keys());

        assert_eq!(bar_edge_to_protocol(BarEdge::Top) as u32, 1);
        assert_eq!(bar_edge_to_protocol(BarEdge::Bottom) as u32, 2);
        assert_eq!(bar_edge_to_protocol(BarEdge::Left) as u32, 3);
        assert_eq!(bar_edge_to_protocol(BarEdge::Right) as u32, 4);
        assert_eq!(parse_bar_edge("TOP"), Some(BarEdge::Top));
        assert_eq!(parse_bar_edge("left"), Some(BarEdge::Left));
        assert_eq!(parse_bar_edge("invalid"), None);
    }

    #[test]
    fn bar_placement_resolves_docked_and_floating_geometry() {
        let top_bar = SurfaceSpec::bar("bar:DP-1", BarEdge::Top, 32.0);
        assert_eq!(
            top_bar.resolve_geometry((1920.0, 1080.0), false),
            LogicalRect {
                x: 0.0,
                y: 0.0,
                width: 1920.0,
                height: 32.0,
            }
        );
        assert_eq!(
            top_bar.resolve_geometry((1920.0, 1080.0), true),
            LogicalRect {
                x: 8.0,
                y: 6.0,
                width: 1904.0,
                height: 32.0,
            }
        );

        let right_bar = SurfaceSpec::bar("bar:DP-2", BarEdge::Right, 40.0);
        assert_eq!(
            right_bar.resolve_geometry((1920.0, 1080.0), false),
            LogicalRect {
                x: 1880.0,
                y: 0.0,
                width: 40.0,
                height: 1080.0,
            }
        );
    }

    fn assert_rect_within_output(rect: LogicalRect, mon_w: f32, mon_h: f32) {
        assert!(rect.x.is_finite(), "x must be finite: {rect:?}");
        assert!(rect.y.is_finite(), "y must be finite: {rect:?}");
        assert!(rect.width.is_finite(), "width must be finite: {rect:?}");
        assert!(rect.height.is_finite(), "height must be finite: {rect:?}");
        assert!(
            !rect.x.is_sign_negative(),
            "x must not be negative: {rect:?}"
        );
        assert!(
            !rect.y.is_sign_negative(),
            "y must not be negative: {rect:?}"
        );
        assert!(rect.width > 0.0, "width must be positive: {rect:?}");
        assert!(rect.height > 0.0, "height must be positive: {rect:?}");
        assert!(
            rect.x + rect.width <= mon_w,
            "rect overflows width {mon_w}: {rect:?}"
        );
        assert!(
            rect.y + rect.height <= mon_h,
            "rect overflows height {mon_h}: {rect:?}"
        );
    }

    #[test]
    fn bar_placement_clamps_excessive_floating_margins_across_all_edges() {
        let output = (200.0, 100.0);

        let top = SurfacePlacement::Bar {
            edge: BarEdge::Top,
            thickness: 30.0,
            floating_margin_x: 150.0,
            floating_margin_y: 90.0,
        }
        .resolve_rect(output, true);
        assert_eq!(
            top,
            LogicalRect {
                x: 99.5,
                y: 70.0,
                width: 1.0,
                height: 30.0,
            }
        );
        assert_rect_within_output(top, output.0, output.1);

        let bottom = SurfacePlacement::Bar {
            edge: BarEdge::Bottom,
            thickness: 30.0,
            floating_margin_x: 150.0,
            floating_margin_y: 90.0,
        }
        .resolve_rect(output, true);
        assert_eq!(
            bottom,
            LogicalRect {
                x: 99.5,
                y: 0.0,
                width: 1.0,
                height: 30.0,
            }
        );
        assert_rect_within_output(bottom, output.0, output.1);

        let left = SurfacePlacement::Bar {
            edge: BarEdge::Left,
            thickness: 40.0,
            floating_margin_x: 180.0,
            floating_margin_y: 80.0,
        }
        .resolve_rect(output, true);
        assert_eq!(
            left,
            LogicalRect {
                x: 160.0,
                y: 49.5,
                width: 40.0,
                height: 1.0,
            }
        );
        assert_rect_within_output(left, output.0, output.1);

        let right = SurfacePlacement::Bar {
            edge: BarEdge::Right,
            thickness: 40.0,
            floating_margin_x: 180.0,
            floating_margin_y: 80.0,
        }
        .resolve_rect(output, true);
        assert_eq!(
            right,
            LogicalRect {
                x: 0.0,
                y: 49.5,
                width: 40.0,
                height: 1.0,
            }
        );
        assert_rect_within_output(right, output.0, output.1);

        for edge in [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right] {
            let huge = SurfacePlacement::Bar {
                edge,
                thickness: 32.0,
                floating_margin_x: f32::MAX,
                floating_margin_y: f32::MAX,
            }
            .resolve_rect(output, true);
            assert_rect_within_output(huge, output.0, output.1);
        }
    }

    #[test]
    fn bar_placement_sanitizes_negative_and_non_finite_inputs_and_tiny_monitors() {
        let edges = [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right];

        for edge in edges {
            // Negative margins (including -0.0) are treated identically to 0.0.
            let docked = SurfacePlacement::Bar {
                edge,
                thickness: 32.0,
                floating_margin_x: 0.0,
                floating_margin_y: 0.0,
            }
            .resolve_rect((1280.0, 720.0), false);

            for (mx, my) in [(-12.0, -8.0), (-0.0, -0.0)] {
                let resolved = SurfacePlacement::Bar {
                    edge,
                    thickness: 32.0,
                    floating_margin_x: mx,
                    floating_margin_y: my,
                }
                .resolve_rect((1280.0, 720.0), true);
                assert_eq!(resolved, docked);
                assert_rect_within_output(resolved, 1280.0, 720.0);
            }

            // Non-finite margins, thickness, and output sizes stay bounded within fallback output.
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -5.0] {
                let resolved = SurfacePlacement::Bar {
                    edge,
                    thickness: bad,
                    floating_margin_x: bad,
                    floating_margin_y: bad,
                }
                .resolve_rect((bad, bad), true);
                assert_rect_within_output(resolved, DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT);
            }

            // Tiny monitors where thickness exceeds output dimensions.
            for tiny in [(20.0, 20.0), (1.0, 1.0)] {
                for floating in [false, true] {
                    let resolved = SurfacePlacement::Bar {
                        edge,
                        thickness: 48.0,
                        floating_margin_x: 12.0,
                        floating_margin_y: 12.0,
                    }
                    .resolve_rect(tiny, floating);
                    assert_rect_within_output(resolved, tiny.0, tiny.1);
                }
            }
        }
    }

    #[test]
    fn shell_dispatcher_forwards_actions_via_mpsc_and_calloop() {
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        dispatcher.dispatch(ShellAction::SwitchWorkspace(3));
        dispatcher.dispatch(ShellAction::CycleLayout);
        dispatcher.dispatch(ShellAction::LaunchApp {
            program: "foot".to_owned(),
            args: vec!["--title".to_owned(), "Shell".to_owned()],
            terminal: false,
        });
        dispatcher.dispatch(ShellAction::Quit);

        assert_eq!(
            rx.recv().expect("action 1"),
            ShellAction::SwitchWorkspace(3)
        );
        assert_eq!(rx.recv().expect("action 2"), ShellAction::CycleLayout);
        assert_eq!(
            rx.recv().expect("action 3"),
            ShellAction::LaunchApp {
                program: "foot".to_owned(),
                args: vec!["--title".to_owned(), "Shell".to_owned()],
                terminal: false,
            }
        );
        assert_eq!(rx.recv().expect("action 4"), ShellAction::Quit);

        let (calloop_tx, calloop_rx) = calloop::channel::channel();
        let calloop_disp = ShellDispatcher::from_calloop(calloop_tx);
        calloop_disp.dispatch(ShellAction::ToggleLauncher(Some("apps".to_owned())));
        assert_eq!(
            calloop_rx.try_recv().expect("calloop action"),
            ShellAction::ToggleLauncher(Some("apps".to_owned()))
        );
    }

    #[test]
    fn tooltip_surface_spec_and_shell_action_helpers_match_contract() {
        let spec = SurfaceSpec::tooltip();
        assert_eq!(spec.panel_id, TOOLTIP_SURFACE_ID);
        assert_eq!(spec.panel_id, "bar-tooltip");
        assert_eq!(spec.role, PanelRole::Hud);
        assert_eq!(spec.layer, SurfaceLayer::Overlay);
        assert_eq!(spec.keyboard_mode, KeyboardMode::None);
        assert!(!spec.initially_visible);
        assert_eq!(spec.glass_blur_px, 0);
        assert_eq!(spec.glass_opacity_u8, 255);
        assert!(spec.exclusive_zone.is_none());

        assert_eq!(
            ShellAction::open_modal("kylver.clipboard"),
            ShellAction::OpenModal {
                modal_id: "kylver.clipboard".to_owned(),
                args: serde_json::json!({}),
            }
        );
        assert_eq!(
            ShellAction::open_modal_with_args(
                "menu.confirm",
                serde_json::json!({"action": "reboot"})
            ),
            ShellAction::OpenModal {
                modal_id: "menu.confirm".to_owned(),
                args: serde_json::json!({"action": "reboot"}),
            }
        );
    }
}
