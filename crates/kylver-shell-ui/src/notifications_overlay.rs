// SPDX-License-Identifier: MIT

mod card;
mod hover_pin;
mod placement;

#[cfg(test)]
mod hit_and_pin_tests;

use std::collections::BTreeSet;
use std::sync::Arc;

use card::ToastRenderer;
use hover_pin::ToastHoverPin;
use kylver_kit::panel_ui::PanelStyle;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::notifications::NotificationAnchor;
use kylver_services::{ServiceHub, ServiceSlice, ShellSnapshot};
use kylver_shell_core::{
    BarAnchorRegistry, ComponentHost, KeyboardMode, LogicalRect, NOTIFICATION_TOAST_SURFACE_ID,
    PanelRole, ShellComponent, SurfaceContext, SurfaceLayer, SurfacePlacement, SurfaceSpec,
};
use rune::{Cx, El, col, el};

use crate::luau_renderer::{ScaledImagePool, create_image_cache};

pub const NOTIFICATION_TOAST_SLICES: [ServiceSlice; 4] = [
    ServiceSlice::Notifications,
    ServiceSlice::Compositor,
    ServiceSlice::Theme,
    ServiceSlice::Config,
];

const TOAST_STACK_GAP: f32 = 10.0;
const NOTIFICATION_IMAGE_POOL_CAPACITY: usize = 32;

#[must_use]
pub fn notification_toasts_should_be_visible(snapshot: &ShellSnapshot) -> bool {
    !snapshot.notifications.active_toasts.is_empty()
}

pub struct NotificationToastSurface {
    hub: ServiceHub,
    bar_anchors: Option<Arc<BarAnchorRegistry>>,
    image_pool: Arc<ScaledImagePool>,
    hover_pin: ToastHoverPin,
}

impl std::fmt::Debug for NotificationToastSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotificationToastSurface")
            .finish_non_exhaustive()
    }
}

impl NotificationToastSurface {
    #[must_use]
    pub fn new(hub: ServiceHub) -> Self {
        Self {
            hub,
            bar_anchors: None,
            image_pool: create_image_cache(NOTIFICATION_IMAGE_POOL_CAPACITY),
            hover_pin: ToastHoverPin::default(),
        }
    }

    #[must_use]
    pub fn with_bar_anchors(mut self, anchors: Arc<BarAnchorRegistry>) -> Self {
        self.bar_anchors = Some(anchors);
        self
    }
}

impl ShellComponent for NotificationToastSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            panel_id: NOTIFICATION_TOAST_SURFACE_ID.to_owned(),
            role: PanelRole::Notification,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::None,
            initially_visible: false,
            glass_blur_px: 14,
            glass_opacity_u8: 236,
        }
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &NOTIFICATION_TOAST_SLICES
    }

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        crate::panel_glass_spec_from_look(&look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(&look, None))
    }

    fn on_hide(&mut self) {
        self.hover_pin.clear();
        self.hub.notifications().defer_toasts(&[]);
        self.hub.notifications().resume_timers();
        self.image_pool.clear();
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let notif = &ctx.snapshot.notifications;
        if notif.active_toasts.is_empty() {
            self.hover_pin.clear();
            return el().key("notifications-toast-empty").w_full().h_full();
        }

        let live_ids: BTreeSet<u32> = notif.active_toasts.iter().map(|t| t.id()).collect();
        if self.hover_pin.prune_missing(&live_ids) {
            self.hub.notifications().resume_timers();
        }

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let panel_style = PanelStyle::from_look(&look);
        let cfg = &notif.config;
        let area = self.work_area(ctx, crate::BarMetrics::from_look(&look));
        let width = (cfg.width as f32).clamp(300.0, 440.0).min(area.width);
        let max_visible = cfg.max_visible.clamp(1, 8);

        let renderer = ToastRenderer {
            surface: self,
            look: &look,
            panel_style,
            pause_on_hover: cfg.pause_on_hover,
            compact: false,
        };
        let bounds = StackBounds {
            width,
            max_height: area.height,
            max_visible,
        };
        let stack = self.build_stack(&renderer, notif, bounds);

        el().key("notifications-toast-root")
            .w_full()
            .h_full()
            .child(placement::anchor_stack(cfg.anchor, width, area).child(stack))
    }

    fn has_custom_input_region(&self) -> bool {
        true
    }

    fn input_region(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        if !ctx.visible || ctx.snapshot.notifications.active_toasts.is_empty() {
            return Some(Vec::new());
        }
        let rects = elements
            .iter()
            .filter(|el| {
                !el.exiting
                    && el
                        .key
                        .as_deref()
                        .is_some_and(|key| key.starts_with("toast-card-"))
            })
            .map(|el| LogicalRect::from_array(el.rect))
            .filter(valid_input_rect)
            .collect();
        Some(rects)
    }
}

#[derive(Clone, Copy)]
struct StackBounds {
    width: f32,
    max_height: f32,
    max_visible: usize,
}

impl NotificationToastSurface {
    fn build_stack(
        &self,
        renderer: &ToastRenderer<'_>,
        notif: &kylver_services::notifications::NotificationSnapshot,
        bounds: StackBounds,
    ) -> El {
        let ordered = self.hover_pin.order_groups(&notif.active_toasts);
        let mut remaining = bounds.max_height;
        let mut shown = 0;
        let mut deferred = Vec::new();
        let mut pinned_els = Vec::new();
        let mut fresh_els = Vec::new();
        let mut shown_leaders = Vec::new();

        for (is_pinned, group) in ordered
            .pinned
            .into_iter()
            .map(|g| (true, g))
            .chain(ordered.fresh.into_iter().map(|g| (false, g)))
        {
            let fit = renderer
                .fit_group(&group, bounds.width, bounds.max_height)
                .filter(|(_, height)| shown < bounds.max_visible && *height <= remaining);
            if let Some((layout, height)) = fit {
                shown_leaders.push(group[0].id());
                let target = if is_pinned {
                    &mut pinned_els
                } else {
                    &mut fresh_els
                };
                target.push(layout.render_group(&group, bounds.width));
                remaining -= height + TOAST_STACK_GAP;
                shown += 1;
            } else {
                deferred.extend(group.iter().map(|toast| toast.id()));
            }
        }
        self.hover_pin.set_displayed(shown_leaders);
        self.hub.notifications().defer_toasts(&deferred);

        // Keep pinned cards anchored to the fixed screen edge by placing newly
        // arrived groups at the expanding end of the stack.
        let children: Vec<El> = if is_bottom_anchored(notif.config.anchor) {
            fresh_els.into_iter().chain(pinned_els).collect()
        } else {
            pinned_els.into_iter().chain(fresh_els).collect()
        };
        let mut stack = col()
            .key("notifications-toast-stack")
            .w(bounds.width)
            .gap(TOAST_STACK_GAP);
        for node in children {
            stack = stack.child(node);
        }
        stack
    }
}

fn is_bottom_anchored(anchor: NotificationAnchor) -> bool {
    matches!(
        anchor,
        NotificationAnchor::BottomLeft
            | NotificationAnchor::BottomCenter
            | NotificationAnchor::BottomRight
    )
}

impl Drop for NotificationToastSurface {
    fn drop(&mut self) {
        self.on_hide();
    }
}

fn valid_input_rect(rect: &LogicalRect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

#[cfg(test)]
mod tests {
    use kylver_services::notifications::{IncomingNotification, NotificationUrgency};
    use kylver_shell_core::{ComponentPanelDriver, PanelDriver, ShellDispatcher};

    use super::*;

    #[test]
    fn notification_toast_surface_renders_live_toasts_and_respects_visibility() {
        let hub = ServiceHub::offline();
        assert!(!notification_toasts_should_be_visible(&hub.snapshot()));

        let outcome = hub.notifications().ingest(IncomingNotification {
            app_name: "Kylver Mail".to_owned(),
            summary: "Build Complete".to_owned(),
            body: "<b>WP-15</b> tests passed".to_owned(),
            actions: vec!["open".to_owned(), "Open".to_owned()],
            urgency: NotificationUrgency::Normal,
            value: Some(80),
            expire_timeout: -1,
            ..IncomingNotification::default()
        });
        assert!(outcome.id > 0);

        let snap = Arc::new(hub.snapshot());
        assert!(notification_toasts_should_be_visible(&snap));

        let surface = NotificationToastSurface::new(hub.clone());
        assert_eq!(surface.spec().role, PanelRole::Notification);
        assert_eq!(surface.spec().keyboard_mode, KeyboardMode::None);

        let ctx = SurfaceContext::new(
            NOTIFICATION_TOAST_SURFACE_ID,
            snap,
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, ShellDispatcher::noop())
            .expect("create notification toast driver");
        let meta = driver
            .step_frame(0.0, &ShellDispatcher::noop())
            .expect("step toast frame")
            .expect("commit toast frame");
        assert!(meta.instance_count > 0);
        assert!(meta.atlas_dirty_y_end > meta.atlas_dirty_y_start);
    }

    #[test]
    fn notification_toast_surface_resumes_paused_timers_on_hide_and_drop() {
        let hub = ServiceHub::offline();
        assert!(hub.notifications().send_test() > 0);
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(
            NOTIFICATION_TOAST_SURFACE_ID,
            snap,
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let mut driver = ComponentPanelDriver::new(
            Box::new(NotificationToastSurface::new(hub.clone())),
            ctx,
            ShellDispatcher::noop(),
        )
        .expect("create driver");

        driver.set_visible(true);
        hub.notifications().pause_timers();
        assert!(hub.notifications().snapshot().timers_paused);

        driver.set_visible(false);
        assert!(
            !hub.notifications().snapshot().timers_paused,
            "on_hide must resume hover-paused notification timers"
        );

        driver.set_visible(true);
        hub.notifications().pause_timers();
        assert!(hub.notifications().snapshot().timers_paused);
        drop(driver);
        assert!(
            !hub.notifications().snapshot().timers_paused,
            "Drop must resume hover-paused notification timers"
        );
    }

    #[test]
    fn notification_toast_surface_computes_exact_card_input_region_and_preserves_interaction() {
        let hub = ServiceHub::offline();
        let initial_ctx = SurfaceContext::new(
            NOTIFICATION_TOAST_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1440.0, 900.0),
            1.0,
            false,
        );
        let mut driver = ComponentPanelDriver::new(
            Box::new(NotificationToastSurface::new(hub.clone())),
            initial_ctx,
            ShellDispatcher::noop(),
        )
        .expect("create notification toast driver");

        // 1. When hidden with 0 toasts, input region is explicitly empty (click-through).
        assert_eq!(
            driver.input_region(),
            Some(Vec::new()),
            "hidden/empty toast overlay must expose an empty click-through input region"
        );

        show_two_toasts(&hub, &mut driver);
        let top_card = assert_card_regions(&driver);
        assert_hover_timers(&hub, &mut driver, top_card);
        dismiss_top_card(&hub, &mut driver, top_card);
        // 5. Dismissing the remaining toast empties the input region back to click-through.
        let remaining_id = hub.notifications().snapshot().active_toasts[0].record.id;
        assert!(hub.notifications().dismiss(remaining_id));
        let empty_ctx = SurfaceContext::new(
            NOTIFICATION_TOAST_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1440.0, 900.0),
            1.0,
            false,
        );
        driver.set_visible(false);
        driver.on_context(&empty_ctx);
        assert_eq!(
            driver.input_region(),
            Some(Vec::new()),
            "input region must return to empty once all toasts are dismissed"
        );
    }

    fn show_two_toasts(hub: &ServiceHub, driver: &mut ComponentPanelDriver) {
        // 2. Ingest two toasts from distinct apps, show panel, and step layout.
        let first = hub.notifications().ingest(IncomingNotification {
            app_name: "Kylver Mail".to_owned(),
            summary: "First Toast".to_owned(),
            body: "Click outside should pass through".to_owned(),
            expire_timeout: -1,
            ..IncomingNotification::default()
        });
        let second = hub.notifications().ingest(IncomingNotification {
            app_name: "Kylver Chat".to_owned(),
            summary: "Second Toast".to_owned(),
            body: "Hover and dismiss must still work".to_owned(),
            expire_timeout: -1,
            ..IncomingNotification::default()
        });
        assert!(first.id > 0 && second.id > 0);

        driver.set_visible(true);
        let two_toast_ctx = SurfaceContext::new(
            NOTIFICATION_TOAST_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        driver.on_context(&two_toast_ctx);
        let _ = driver
            .step_frame(0.0, &ShellDispatcher::noop())
            .expect("step two-toast frame");
    }

    fn assert_card_regions(driver: &ComponentPanelDriver) -> LogicalRect {
        let rects = driver
            .input_region()
            .expect("notification toast surface must always supply an explicit input region");
        assert_eq!(
            rects.len(),
            2,
            "expected one exact input rect per visible toast card, got {rects:?}"
        );
        for rect in &rects {
            assert!(
                rect.width >= 300.0 && rect.width <= 440.0,
                "toast card input width must match card width (not full-screen 1440px): {rect:?}"
            );
            assert!(
                rect.height > 20.0 && rect.height < 300.0,
                "toast card input height must match card height (not full-screen 900px): {rect:?}"
            );
            assert!(
                !rect.contains(100.0, 450.0),
                "desktop center point outside toast cards must not be in input region: {rect:?}"
            );
        }
        // Cards are stacked vertically with a 10px gap that also passes input through.
        let (top_card, bottom_card) = if rects[0].y <= rects[1].y {
            (rects[0], rects[1])
        } else {
            (rects[1], rects[0])
        };
        let gap_y = top_card.y + top_card.height + (TOAST_STACK_GAP * 0.5);
        assert!(
            bottom_card.y >= top_card.y + top_card.height + 1.0,
            "expected positive gap between stacked cards: top={top_card:?}, bottom={bottom_card:?}"
        );
        assert!(
            !top_card.contains(top_card.x + 20.0, gap_y)
                && !bottom_card.contains(top_card.x + 20.0, gap_y),
            "inter-card gap must pass through"
        );
        top_card
    }

    fn assert_hover_timers(
        hub: &ServiceHub,
        driver: &mut ComponentPanelDriver,
        top_card: LogicalRect,
    ) {
        // 3. Hovering inside the top toast card pauses notification timers; leaving resumes them.
        let inside_x = top_card.x + top_card.width * 0.5;
        let inside_y = top_card.y + top_card.height * 0.5;
        driver.on_pointer_move(inside_x, inside_y);
        let _ = driver
            .step_frame(0.016, &ShellDispatcher::noop())
            .expect("step hover frame");
        assert!(
            hub.notifications().snapshot().timers_paused,
            "hovering inside toast card bounds must pause notification timers"
        );
        driver.on_pointer_leave();
        let _ = driver
            .step_frame(0.016, &ShellDispatcher::noop())
            .expect("step leave frame");
        assert!(
            !hub.notifications().snapshot().timers_paused,
            "leaving toast card bounds must resume notification timers"
        );
    }

    fn dismiss_top_card(
        hub: &ServiceHub,
        driver: &mut ComponentPanelDriver,
        top_card: LogicalRect,
    ) {
        // 4. Clicking the dismiss button inside the top toast card dismisses it and shrinks the
        //    input region from 2 rects to 1 rect.
        let dismiss_x = top_card.x + top_card.width - 23.0;
        let dismiss_y = top_card.y + 23.0;
        driver.on_pointer_move(dismiss_x, dismiss_y);
        driver.on_pointer_button(dismiss_x, dismiss_y, rune::PointerButton::Primary, true);
        driver.on_pointer_button(dismiss_x, dismiss_y, rune::PointerButton::Primary, false);
        let _ = driver
            .step_frame(0.016, &ShellDispatcher::noop())
            .expect("step click dismiss frame");

        let one_toast_snap = Arc::new(hub.snapshot());
        assert_eq!(
            one_toast_snap.notifications.active_toasts.len(),
            1,
            "clicking dismiss button inside top toast card must dismiss one toast"
        );
        let one_toast_ctx = SurfaceContext::new(
            NOTIFICATION_TOAST_SURFACE_ID,
            one_toast_snap,
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        driver.on_context(&one_toast_ctx);
        let _ = driver
            .step_frame(0.016, &ShellDispatcher::noop())
            .expect("step one-toast frame");
        let after_one = driver.input_region().expect("explicit input region");
        assert_eq!(
            after_one.len(),
            1,
            "input region must shrink to 1 rect after dismissing one toast: {after_one:?}"
        );
    }

    #[test]
    fn notification_toast_dynamically_inherits_transparency_glass_and_live_fonts() {
        let hub = ServiceHub::offline();
        let surface = NotificationToastSurface::new(hub.clone());
        let dispatcher = ShellDispatcher::noop();

        let mut disabled_snap = hub.snapshot();
        disabled_snap.theme.tokens.transparency.surface_opacity = 1.0;
        disabled_snap.theme.tokens.transparency.raised_opacity = 1.0;
        disabled_snap.theme.tokens.transparency.frosted_glass = false;
        disabled_snap.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
        disabled_snap.theme.tokens.typography.mono = "Fira Code".to_owned();
        disabled_snap.theme.revision = 1;
        let disabled_ctx = SurfaceContext::new(
            NOTIFICATION_TOAST_SURFACE_ID,
            Arc::new(disabled_snap.clone()),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let mut driver =
            ComponentPanelDriver::new(Box::new(surface), disabled_ctx, dispatcher.clone())
                .expect("mount NotificationToastSurface");
        let meta_disabled = driver
            .step_frame(0.0, &dispatcher)
            .expect("step toast disabled")
            .expect("commit toast disabled");
        assert_eq!(meta_disabled.glass, PanelGlassSpec::default());

        let mut glass_snap = disabled_snap;
        glass_snap.theme.tokens.transparency.enabled = Some(true);
        glass_snap.theme.tokens.transparency.surface_opacity = 0.65;
        glass_snap.theme.tokens.transparency.frosted_glass = true;
        glass_snap.theme.tokens.transparency.backdrop_blur = 16.0;
        glass_snap.theme.tokens.typography.sans = "Cantarell".to_owned();
        glass_snap.theme.tokens.typography.mono = "DejaVu Sans Mono".to_owned();
        glass_snap.theme.revision = 2;
        let glass_ctx = SurfaceContext::new(
            NOTIFICATION_TOAST_SURFACE_ID,
            Arc::new(glass_snap),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        driver.on_context(&glass_ctx);
        let meta_glass = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step toast glass")
            .expect("commit toast glass");
        assert_eq!(
            meta_glass.glass,
            PanelGlassSpec {
                blur_px: 16,
                opacity_u8: 166,
            }
        );
        let (sans, mono) = driver
            .cpu_runtime()
            .runtime()
            .state
            .component
            .font_families(&glass_ctx)
            .expect("NotificationToastSurface font_families");
        assert!(sans.contains("Cantarell"));
        assert!(mono.contains("DejaVu Sans Mono"));
    }
}
