// SPDX-License-Identifier: MIT

//! Resolve per-output bar drivers from a snapshot or a live service hub.

use std::sync::Arc;

use kylver_services::{ServiceHub, ShellSnapshot};
use kylver_shell_core::{
    BarAnchorRegistry, DisplayCutouts, NotchSpec, OutputInfo, PanelDriver, PanelRuntimeError,
    ShellDispatcher, SurfaceContext,
};

use super::layout::BarLayout;
use super::{RightIndicatorsHook, StatusBar, ZoneIndicatorsHook, bar_panel_id};
use crate::bar::chrome::BarMetrics;

#[derive(Clone)]
pub(super) enum Indicators {
    Right(Option<RightIndicatorsHook>),
    Zones {
        hook: Option<ZoneIndicatorsHook>,
        anchors: Option<Arc<BarAnchorRegistry>>,
    },
}

impl Indicators {
    pub(super) fn factory(
        self,
        hub: ServiceHub,
        cutouts: DisplayCutouts,
    ) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError>
    {
        move |output, _dispatcher| {
            let snapshot = Arc::new(hub.snapshot());
            self.clone().build(output, Some(snapshot), Some(&cutouts))
        }
    }

    pub(super) fn build(
        self,
        output: &OutputInfo,
        initial_snapshot: Option<Arc<ShellSnapshot>>,
        cutouts: Option<&DisplayCutouts>,
    ) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
        let snapshot =
            initial_snapshot.unwrap_or_else(|| Arc::new(ServiceHub::offline().snapshot()));
        let notch = cutouts.and_then(|c| c.get(&output.connector_name)).cloned();
        let ctx = initial_context(output, snapshot, notch.as_ref());
        let bar = StatusBar::for_output(output).with_notch(notch);
        self.attach(bar).into_driver(ctx)
    }

    fn attach(self, mut bar: StatusBar) -> StatusBar {
        match self {
            Self::Right(Some(hook)) => bar.with_right_indicators(hook),
            Self::Right(None) => bar,
            Self::Zones { hook, anchors } => {
                if let Some(hook) = hook {
                    bar = bar.with_zone_indicators(hook);
                }
                if let Some(anchors) = anchors {
                    bar = bar.with_bar_anchors(anchors);
                }
                bar
            }
        }
    }
}

fn initial_context(
    output: &OutputInfo,
    snapshot: Arc<ShellSnapshot>,
    notch: Option<&NotchSpec>,
) -> SurfaceContext {
    let look = crate::look_from_snapshot(&snapshot);
    let config = &snapshot.config.bar;
    let metrics = BarMetrics::from_look(&look).with_height_scale(config.bar_height_scale);
    let layout = BarLayout::configured(config.position, metrics, notch, config);
    let thickness = layout.thickness.max(1.0);
    let logical_size = if layout.edge.is_horizontal() {
        (output.logical_width.max(1.0), thickness)
    } else {
        (thickness, output.logical_height.max(1.0))
    };
    SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        snapshot,
        Some(output.clone()),
        logical_size,
        output.scale,
        true,
    )
}
