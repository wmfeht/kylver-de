// SPDX-License-Identifier: MIT

//! Kylver-native 5-zone [`StatusBar`] shell component and stateful [`StatusBarState`] runtime.
//!
//! Renders an edge-docked or floating 5-zone status bar over `kylver_shell_v1`:
//! - **Left zone:** Kylver brand/launcher button (`ToggleLauncher(None)`) + interactive workspace
//!   strip (`1..=5` + any higher active/occupied workspace) showing the active workspace's layout
//!   vector icon via [`kylver_kit::icons::resolve_layout_icon`]. Clicking an inactive workspace
//!   dispatches [`ShellAction::SwitchWorkspace`]; clicking the already-active workspace dispatches
//!   [`ShellAction::CycleLayout`].
//! - **Center zone:** Optional truncated active window title chip (`center_begin`) + live wall
//!   clock (`center`) from [`kylver_services::ClockSnapshot`].
//! - **Right zone:** System indicators supplied by an extension hook, or built-in capture
//!   controls when no hook is installed.

mod anchors;
mod commands;
mod component;
mod controls;
mod driver;
mod layout;
mod render;
mod state;
mod style;
mod workspaces;

use std::sync::Arc;

use kylver_kit::fonts::{
    DEFAULT_MONO_FONT_FAMILY, DEFAULT_NERD_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY, ShellFonts,
};
use kylver_kit::look::KylverLook;
use kylver_services::{ServiceHub, ServiceSlice, ShellSnapshot};
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, ComponentHost, DisplayCutouts, LogicalRect, NotchSpec, OutputInfo,
    PanelDriver, PanelRuntimeError, ShellAction, ShellDispatcher, SurfaceContext,
};
use rune::El;

use crate::bar::chrome::{BarBackgroundMode, BarMetrics, FiveZoneSlots};
use driver::Indicators;

pub use component::StatusBar;
pub use controls::focused_window_title;
pub use state::{StatusBarState, status_bar_view};
pub use workspaces::{WorkspacePillItem, build_workspace_slots, format_layout_label};

/// Canonical fallback surface and IPC identifier for the status bar.
pub const STATUS_BAR_ID: &str = "status-bar";

/// Default logical height of a horizontal top/bottom bar at `base_size = 12.0`.
pub const BAR_HEIGHT: f32 = 30.0;

/// Default minimum number of workspace pills (`1..=5`) always displayed in the workspace strip.
pub const DEFAULT_MIN_WORKSPACES: u32 = kylver_services::DEFAULT_WORKSPACE_COUNT;

/// Reactive [`ServiceSlice`] domains subscribed to by [`StatusBar`] and [`StatusBarState`].
pub const STATUS_BAR_SLICES: [ServiceSlice; 5] = [
    ServiceSlice::Compositor,
    ServiceSlice::Clock,
    ServiceSlice::Theme,
    ServiceSlice::Config,
    ServiceSlice::Capture,
];

/// Extension hook producing additional right-zone system indicator elements (e.g. Slice 2 audio,
/// network, battery, DND, or system tray widgets).
pub type RightIndicatorsHook =
    Arc<dyn Fn(&SurfaceContext, &KylverLook, BarEdge, BarMetrics) -> Vec<El> + Send + Sync>;

#[derive(Default)]
pub struct ZoneIndicatorsBatch {
    pub slots: FiveZoneSlots,
    pub hide_active_window: bool,
}

/// Extension hook producing zone-scoped bar widget elements for all 5 bar zones
/// (`Left`, `CenterBegin`, `Center`, `CenterEnd`, `Right`) in one layout-planned pass.
pub type ZoneIndicatorsHook = Arc<
    dyn Fn(&SurfaceContext, &KylverLook, BarEdge, BarMetrics, f32) -> ZoneIndicatorsBatch
        + Send
        + Sync,
>;

/// Returns the canonical per-output status bar panel identifier (`format!("bar:{connector}")`),
/// falling back to [`STATUS_BAR_ID`] when `connector_name` is empty.
#[must_use]
pub fn bar_panel_id(connector_name: &str) -> String {
    let trimmed = connector_name.trim();
    if trimmed.is_empty() {
        STATUS_BAR_ID.to_owned()
    } else {
        format!("bar:{trimmed}")
    }
}

/// Returns a deterministic embedded [`ShellFonts`] configuration that configures Rune's bundled
/// font families without invoking host `fc-match` / `fc-list` subprocesses (ideal for isolated
/// headless tests).
#[must_use]
pub const fn embedded_shell_fonts() -> ShellFonts {
    ShellFonts {
        nerd_family: DEFAULT_NERD_FONT_FAMILY,
        nerd_font_path: None,
        sans: DEFAULT_UI_FONT_FAMILY,
        mono: DEFAULT_MONO_FONT_FAMILY,
    }
}

/// Adapter trait allowing status bar widgets to emit [`ShellAction`]s and report layout anchors
/// identically when hosted inside either [`ComponentHost`] or [`StatusBarState`].
pub trait StatusBarActionSink: 'static {
    /// Queues or immediately dispatches a [`ShellAction`].
    fn emit_action(&mut self, action: ShellAction);

    /// Records the laid-out panel-local rectangle `[x, y, width, height]` of a keyed widget.
    fn record_layout(&mut self, _key: &str, _rect: [f32; 4]) {}

    /// Returns the last translated output-local anchor rectangle for `key`, if recorded.
    fn translated_layout_rect(&self, _key: &str) -> Option<LogicalRect> {
        None
    }

    /// Returns `true` when [`Self::record_layout`] already records translated rectangles into any
    /// attached [`BarAnchorRegistry`].
    fn handles_bar_anchor_registry(&self) -> bool {
        false
    }
}

impl StatusBarActionSink for ComponentHost {
    fn emit_action(&mut self, action: ShellAction) {
        self.dispatch(action);
    }
}

/// Creates a per-output status bar [`PanelDriver`] for `output`, resolving any matching hardware
/// [`NotchSpec`] from `cutouts` and initial theme/config from `initial_snapshot`.
///
/// # Errors
/// Returns [`PanelRuntimeError`] if creating the panel's `memfd` ring fails.
pub fn status_bar_driver(
    output: &OutputInfo,
    dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    status_bar_driver_with_indicators(output, dispatcher, initial_snapshot, cutouts, None)
}

/// Builds a [`PanelDriver`] for a per-output status bar with an optional right-zone indicators
/// hook (e.g. [`crate::LuauBarExtensions::right_indicators_hook`]).
///
/// # Errors
/// Returns [`PanelRuntimeError`] if creating the panel's `memfd` ring fails.
pub fn status_bar_driver_with_indicators(
    output: &OutputInfo,
    _dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
    right_indicators: Option<RightIndicatorsHook>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    Indicators::Right(right_indicators).build(output, initial_snapshot, cutouts)
}

/// Builds a [`PanelDriver`] for a per-output status bar with an optional 5-zone indicators hook
/// (e.g. [`crate::LuauBarExtensions::zone_indicators_hook`]).
///
/// # Errors
/// Returns [`PanelRuntimeError`] if creating the panel's `memfd` ring fails.
pub fn status_bar_driver_with_zone_indicators(
    output: &OutputInfo,
    dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
    zone_indicators: Option<ZoneIndicatorsHook>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    status_bar_driver_with_zone_indicators_and_anchors(
        output,
        dispatcher,
        initial_snapshot,
        cutouts,
        zone_indicators,
        None,
    )
}

/// Builds a [`PanelDriver`] for a per-output status bar with an optional 5-zone indicators hook
/// and shared [`BarAnchorRegistry`] for real built-in bar widget anchor capture.
///
/// # Errors
/// Returns [`PanelRuntimeError`] if creating the panel's `memfd` ring fails.
pub fn status_bar_driver_with_zone_indicators_and_anchors(
    output: &OutputInfo,
    _dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
    zone_indicators: Option<ZoneIndicatorsHook>,
    bar_anchors: Option<Arc<BarAnchorRegistry>>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    Indicators::Zones {
        hook: zone_indicators,
        anchors: bar_anchors,
    }
    .build(output, initial_snapshot, cutouts)
}

/// Builds a [`kylver_shell_core::BarDriverFactory`]-compatible closure wired to `hub` and
/// `cutouts` for [`kylver_shell_core::ShellHost::with_bar_factory`].
pub fn status_bar_factory(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    status_bar_factory_with_indicators(hub, cutouts, None)
}

/// Builds a [`kylver_shell_core::BarDriverFactory`]-compatible closure wired to `hub`, `cutouts`,
/// and an optional [`RightIndicatorsHook`] (such as [`crate::LuauBarExtensions::right_indicators_hook`]).
pub fn status_bar_factory_with_indicators(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
    right_indicators: Option<RightIndicatorsHook>,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    Indicators::Right(right_indicators).factory(hub, cutouts)
}

/// Builds a [`kylver_shell_core::BarDriverFactory`]-compatible closure wired to `hub`, `cutouts`,
/// and an optional 5-zone [`ZoneIndicatorsHook`] (such as
/// [`crate::LuauBarExtensions::zone_indicators_hook`]).
pub fn status_bar_factory_with_zone_indicators(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
    zone_indicators: Option<ZoneIndicatorsHook>,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    status_bar_factory_with_zone_indicators_and_anchors(hub, cutouts, zone_indicators, None)
}

/// Builds a [`kylver_shell_core::BarDriverFactory`]-compatible closure wired to `hub`, `cutouts`,
/// an optional 5-zone [`ZoneIndicatorsHook`], and a shared [`BarAnchorRegistry`] capturing
/// built-in status bar widget anchors.
pub fn status_bar_factory_with_zone_indicators_and_anchors(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
    zone_indicators: Option<ZoneIndicatorsHook>,
    bar_anchors: Option<Arc<BarAnchorRegistry>>,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    Indicators::Zones {
        hook: zone_indicators,
        anchors: bar_anchors,
    }
    .factory(hub, cutouts)
}

struct RenderBarParams<'a> {
    edge: BarEdge,
    background: BarBackgroundMode,
    metrics: BarMetrics,
    notch: Option<&'a NotchSpec>,
    min_workspaces: u32,
    right_indicators: Option<&'a RightIndicatorsHook>,
    zone_indicators: Option<&'a ZoneIndicatorsHook>,
    bar_anchors: Option<&'a Arc<BarAnchorRegistry>>,
    local_rects: Option<&'a anchors::LocalRects>,
    output_local_layout: bool,
}

impl RenderBarParams<'_> {
    // Extension hooks receive these same metrics for widget and tooltip transforms.
    fn with_cutout(mut self, ctx: &SurfaceContext) -> Self {
        self.notch = self
            .notch
            .filter(|_| ctx.snapshot.config.bar.display_cutouts_enabled);
        if let Some(notch) = self.notch {
            let thickness = if self.edge.is_horizontal() {
                &mut self.metrics.size_horizontal
            } else {
                &mut self.metrics.size_vertical
            };
            *thickness = notch.effective_bar_size(self.edge, *thickness);
        }
        self
    }
}

fn view_metrics(ctx: &SurfaceContext, look: &KylverLook) -> BarMetrics {
    let mut metrics =
        BarMetrics::from_look(look).with_height_scale(ctx.snapshot.config.bar.bar_height_scale);
    metrics.corner_radius = look.round(4.0).min(8.0);
    metrics
}

#[cfg(test)]
mod tests;
