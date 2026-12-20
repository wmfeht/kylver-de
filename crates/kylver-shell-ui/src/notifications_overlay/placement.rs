// SPDX-License-Identifier: MIT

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
        // A newly reserved bar must be clear on the first frame after promotion.
        .motion(rune::Spring::NONE)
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
    use kylver_shell_core::{ComponentPanelDriver, OutputInfo, PanelDriver, ShellDispatcher};

    use super::*;

    fn displays(first_x: i32, second_x: i32) -> CompositorSnapshot {
        let output = |name: &str, x| OutputSummary {
            name: name.into(),
            enabled: true,
            x,
            ..OutputSummary::default()
        };
        CompositorSnapshot {
            outputs: vec![output("DP-1", first_x), output("DP-2", second_x)],
            ..CompositorSnapshot::default()
        }
    }

    fn second_display(hub: &ServiceHub) -> SurfaceContext {
        SurfaceContext::new(
            "toast",
            hub.snapshot().into(),
            Some(OutputInfo::new(2, "DP-2", 800.0, 600.0, 1.0, 60_000)),
            (800.0, 600.0),
            1.0,
            true,
        )
    }

    #[test]
    fn notification_toast_fallback_only_reserves_the_selected_output() {
        let hub = ServiceHub::offline();
        hub.update_compositor_snapshot(displays(0, 800));
        let surface = NotificationToastSurface::new(hub.clone());
        let span = |mode, connector: &str| {
            let mut config = hub.snapshot().config;
            config.bar.display_mode = mode;
            config.bar.display_output = Some(connector.into());
            hub.set_config(config);
            surface.bar_span(&second_display(&hub), BarMetrics::default())
        };
        assert_eq!(span(BarDisplayMode::Primary, ""), 0.0);
        assert_eq!(span(BarDisplayMode::Output, "missing"), 0.0);
        assert_eq!(span(BarDisplayMode::Output, "DP-1"), 0.0);
        assert!(span(BarDisplayMode::Output, "DP-2") > 0.0);
        assert!(span(BarDisplayMode::All, "") > 0.0);
    }

    #[test]
    fn visible_notification_toast_moves_when_its_display_becomes_primary() {
        let hub = ServiceHub::offline();
        let mut config = hub.snapshot().config;
        config.bar.display_mode = BarDisplayMode::Primary;
        config.bar.bar_height_scale = 2.0;
        hub.set_config(config);
        hub.update_compositor_snapshot(displays(0, 800));
        let id = hub.notifications().send_test();
        let ctx = second_display(&hub);
        let mut driver = ComponentPanelDriver::new(
            Box::new(NotificationToastSurface::new(hub.clone())),
            ctx.clone(),
            ShellDispatcher::noop(),
        )
        .expect("mount toast on secondary display");
        let card_top = |driver: &mut ComponentPanelDriver| {
            driver
                .step_frame(0.016, &ShellDispatcher::noop())
                .expect("draw visible toast");
            driver.input_region().expect("toast bounds")[0].y
        };
        assert_eq!(card_top(&mut driver), EDGE_MARGIN);

        hub.update_compositor_snapshot(displays(800, 0));
        let promoted = second_display(&hub);
        assert_eq!(promoted.snapshot.notifications.active_toasts[0].id(), id);
        // Use the same slice gate as the host, without a notification or config refresh.
        let slices = promoted.snapshot.slices;
        assert_eq!(
            slices.changed_slices(&ctx.snapshot.slices),
            [kylver_services::ServiceSlice::Compositor]
        );
        if slices.any_changed(&ctx.snapshot.slices, driver.interested_slices()) {
            driver.on_context(&promoted);
        }
        assert_eq!(card_top(&mut driver), 60.0 + EDGE_MARGIN);
    }
}
