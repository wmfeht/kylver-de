// SPDX-License-Identifier: MIT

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

pub const STATUS_BAR_ID: &str = "status-bar";

pub const BAR_HEIGHT: f32 = 30.0;

pub const DEFAULT_MIN_WORKSPACES: u32 = kylver_services::DEFAULT_WORKSPACE_COUNT;

pub const STATUS_BAR_SLICES: [ServiceSlice; 5] = [
    ServiceSlice::Compositor,
    ServiceSlice::Clock,
    ServiceSlice::Theme,
    ServiceSlice::Config,
    ServiceSlice::Capture,
];

pub type RightIndicatorsHook =
    Arc<dyn Fn(&SurfaceContext, &KylverLook, BarEdge, BarMetrics) -> Vec<El> + Send + Sync>;

#[derive(Default)]
pub struct ZoneIndicatorsBatch {
    pub slots: FiveZoneSlots,
    pub hide_active_window: bool,
}

pub type ZoneIndicatorsHook = Arc<
    dyn Fn(&SurfaceContext, &KylverLook, BarEdge, BarMetrics, f32, f32) -> ZoneIndicatorsBatch
        + Send
        + Sync,
>;

#[must_use]
pub fn bar_panel_id(connector_name: &str) -> String {
    let trimmed = connector_name.trim();
    if trimmed.is_empty() {
        STATUS_BAR_ID.to_owned()
    } else {
        format!("bar:{trimmed}")
    }
}

#[must_use]
pub const fn embedded_shell_fonts() -> ShellFonts {
    ShellFonts {
        nerd_family: DEFAULT_NERD_FONT_FAMILY,
        nerd_font_path: None,
        sans: DEFAULT_UI_FONT_FAMILY,
        mono: DEFAULT_MONO_FONT_FAMILY,
    }
}

pub trait StatusBarActionSink: 'static {
    fn emit_action(&mut self, action: ShellAction);

    fn record_layout(&mut self, _key: &str, _rect: [f32; 4]) {}

    fn translated_layout_rect(&self, _key: &str) -> Option<LogicalRect> {
        None
    }

    fn handles_bar_anchor_registry(&self) -> bool {
        false
    }
}

impl StatusBarActionSink for ComponentHost {
    fn emit_action(&mut self, action: ShellAction) {
        self.dispatch(action);
    }
}

pub fn status_bar_driver(
    output: &OutputInfo,
    dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    status_bar_driver_with_indicators(output, dispatcher, initial_snapshot, cutouts, None)
}

pub fn status_bar_driver_with_indicators(
    output: &OutputInfo,
    _dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
    right_indicators: Option<RightIndicatorsHook>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    Indicators::Right(right_indicators).build(output, initial_snapshot, cutouts)
}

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

pub fn status_bar_factory(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    status_bar_factory_with_indicators(hub, cutouts, None)
}

pub fn status_bar_factory_with_indicators(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
    right_indicators: Option<RightIndicatorsHook>,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    Indicators::Right(right_indicators).factory(hub, cutouts)
}

pub fn status_bar_factory_with_zone_indicators(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
    zone_indicators: Option<ZoneIndicatorsHook>,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    status_bar_factory_with_zone_indicators_and_anchors(hub, cutouts, zone_indicators, None)
}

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
