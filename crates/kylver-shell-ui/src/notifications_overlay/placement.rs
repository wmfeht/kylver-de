//! Anchor the measured stack inside the output's bar-free rectangle.

use kylver_services::{BarDisplayMode, notifications::NotificationAnchor};
use kylver_shell_core::{BarEdge, LogicalRect, SurfaceContext, surface::bar_edge_span};
use rune::{El, col};

use super::NotificationToastSurface;
use crate::BarMetrics;

const EDGE_MARGIN: f32 = 14.0;

fn expects_bar(ctx: &SurfaceContext) -> bool {
    let bar = &ctx.snapshot.config.bar;
    let comp = &ctx.snapshot.compositor;
    let Some(name) = ctx.output_name() else {
        return true;
    };
    let target = match bar.display_mode {
        BarDisplayMode::All => return true,
        BarDisplayMode::Primary => comp.primary_output(),
        BarDisplayMode::Output => {
            let connector = bar.display_output.as_deref().unwrap_or_default().trim();
            comp.outputs()
                .iter()
                .find(|out| out.name == connector && out.enabled && out.mirror_of.is_none())
                .or_else(|| comp.primary_output())
        }
    };
    target.is_none_or(|out| out.name == name)
}

impl NotificationToastSurface {
    fn bar_span(&self, ctx: &SurfaceContext, metrics: BarMetrics) -> f32 {
        let bar = &ctx.snapshot.config.bar;
        if let Some((_, span)) = self
            .bar_anchors
            .as_ref()
            .and_then(|anchors| anchors.bar_zone(ctx.output_name()?))
            .filter(|(edge, _)| *edge == bar.position)
        {
            return span as f32;
        }
        if !expects_bar(ctx) {
            return 0.0;
        }
        // Before the host has registered a reservation, use the bar's own metrics.
        let thickness = metrics
            .with_height_scale(bar.bar_height_scale)
            .bar_thickness(bar.position);
        let margins = bar
            .floating
            .then_some((bar.floating_margin_x, bar.floating_margin_y));
        bar_edge_span(bar.position, thickness, margins).ceil()
    }

    pub(super) fn work_area(&self, ctx: &SurfaceContext, metrics: BarMetrics) -> LogicalRect {
        let span = self.bar_span(ctx, metrics);
        let (w, h) = ctx.output_size();
        let (x, y, width, height) = match ctx.snapshot.config.bar.position {
            BarEdge::Top => (0.0, span, w, h - span),
            BarEdge::Bottom => (0.0, 0.0, w, h - span),
            BarEdge::Left => (span, 0.0, w - span, h),
            BarEdge::Right => (0.0, 0.0, w - span, h),
        };
        LogicalRect {
            x: x + EDGE_MARGIN,
            y: y + EDGE_MARGIN,
            width: (width - 2.0 * EDGE_MARGIN).max(0.0),
            height: (height - 2.0 * EDGE_MARGIN).max(0.0),
        }
    }
}

pub(super) fn anchor_stack(anchor: NotificationAnchor, width: f32, area: LogicalRect) -> El {
    let offset = match anchor {
        NotificationAnchor::TopLeft | NotificationAnchor::BottomLeft => 0.0,
        NotificationAnchor::TopCenter | NotificationAnchor::BottomCenter => {
            (area.width - width) * 0.5
        }
        NotificationAnchor::TopRight | NotificationAnchor::BottomRight => area.width - width,
    };
    let position = col()
        .key("notifications-toast-pos")
        .absolute(area.x + offset, area.y)
        .size(width, area.height);
    match anchor {
        NotificationAnchor::BottomLeft
        | NotificationAnchor::BottomCenter
        | NotificationAnchor::BottomRight => position.justify_end(),
        _ => position,
    }
}

#[cfg(test)]
mod tests {
    use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary};
    use kylver_services::ServiceHub;
    use kylver_shell_core::OutputInfo;

    use super::*;

    #[test]
    fn notification_toast_fallback_only_reserves_the_selected_output() {
        let hub = ServiceHub::offline();
        let output = |name: &str, x| OutputSummary {
            name: name.into(),
            enabled: true,
            x,
            ..OutputSummary::default()
        };
        hub.update_compositor_snapshot(CompositorSnapshot {
            outputs: vec![output("DP-1", 0), output("DP-2", 800)],
            ..CompositorSnapshot::default()
        });
        let surface = NotificationToastSurface::new(hub.clone());
        let span = |mode, connector: &str| {
            let mut snapshot = hub.snapshot();
            snapshot.config.bar.display_mode = mode;
            snapshot.config.bar.display_output = Some(connector.into());
            let ctx = SurfaceContext::new(
                "toast",
                snapshot.into(),
                Some(OutputInfo::new(2, "DP-2", 800.0, 600.0, 1.0, 60_000)),
                (800.0, 600.0),
                1.0,
                true,
            );
            surface.bar_span(&ctx, BarMetrics::default())
        };
        assert_eq!(span(BarDisplayMode::Primary, ""), 0.0);
        assert_eq!(span(BarDisplayMode::Output, "missing"), 0.0);
        assert_eq!(span(BarDisplayMode::Output, "DP-1"), 0.0);
        assert!(span(BarDisplayMode::Output, "DP-2") > 0.0);
        assert!(span(BarDisplayMode::All, "") > 0.0);
    }
}
