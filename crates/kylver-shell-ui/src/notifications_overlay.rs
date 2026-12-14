//! Live desktop notification toast overlay surface ([`NotificationToastSurface`]) driven by
//! [`kylver_services::notifications::NotificationService`] and [`ShellSnapshot::notifications`].
//!
//! Renders stacked notification toast cards in any of the six [`NotificationAnchor`] screen
//! positions with:
//! - Urgency accent rails (`Low`, `Normal`, `Critical`)
//! - Bounded raster/inline thumbnail decoding via [`ScaledImagePool`] with Lucide icon fallbacks
//! - Rich sanitized [`MarkupSpan`] body text rendering (bold, italic, links)
//! - Inline progress/OSD bars when `overlay.value` is present
//! - Interactive action pills, default-action card click (focusing sender window), dismiss button,
//!   and pointer-hover timer pause/resume

use std::collections::BTreeMap;
use std::sync::Arc;

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelStyle, resolve_panel_radius, resolve_pill_radius, scale_text_style,
};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::notifications::{
    ActiveToast, MarkupSpan, NotificationAnchor, NotificationUrgency, match_notification_window_id,
};
use kylver_services::{ServiceHub, ServiceSlice, ShellSnapshot};
use kylver_shell_core::{
    ComponentHost, KeyboardMode, LogicalRect, NOTIFICATION_TOAST_SURFACE_ID, PanelRole,
    ShellAction, ShellComponent, SurfaceContext, SurfaceLayer, SurfacePlacement, SurfaceSpec,
};
use rune::{Color, Cursor, Cx, El, Pixels, SurfaceFit, TextStyle, Tx, col, el, row, spacer, text};

use crate::luau_renderer::{ScaledImagePool, ScaledImageStatus, create_image_cache};

/// Slices subscribed to by [`NotificationToastSurface`].
pub const NOTIFICATION_TOAST_SLICES: [ServiceSlice; 3] = [
    ServiceSlice::Notifications,
    ServiceSlice::Theme,
    ServiceSlice::Config,
];

/// Default inset from monitor edges in logical pixels.
const TOAST_EDGE_MARGIN: f32 = 14.0;
/// Extra vertical offset clearing a docked status bar.
const TOAST_BAR_CLEARANCE: f32 = 38.0;
/// Vertical gap between stacked toast cards.
const TOAST_STACK_GAP: f32 = 10.0;
/// Capacity of the bounded notification icon/thumbnail image cache.
const NOTIFICATION_IMAGE_POOL_CAPACITY: usize = 32;

/// Returns `true` when [`NotificationToastSurface`] should be visible for `snapshot`.
#[must_use]
pub fn notification_toasts_should_be_visible(snapshot: &ShellSnapshot) -> bool {
    !snapshot.notifications.active_toasts.is_empty()
}

/// Live desktop notification toast overlay (`panel_id = "notifications-toast"`,
/// [`PanelRole::Notification`], [`SurfaceLayer::Overlay`], [`KeyboardMode::None`]).
pub struct NotificationToastSurface {
    hub: ServiceHub,
    image_pool: Arc<ScaledImagePool>,
}

impl std::fmt::Debug for NotificationToastSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotificationToastSurface")
            .finish_non_exhaustive()
    }
}

impl NotificationToastSurface {
    /// Creates a new [`NotificationToastSurface`] connected to `hub`.
    #[must_use]
    pub fn new(hub: ServiceHub) -> Self {
        Self {
            hub,
            image_pool: create_image_cache(NOTIFICATION_IMAGE_POOL_CAPACITY),
        }
    }

    fn render_toast_card(
        &self,
        toast: &ActiveToast,
        width: f32,
        look: &KylverLook,
        panel_style: PanelStyle,
        pause_on_hover: bool,
    ) -> El {
        let rec = &toast.record;
        let toast_id = rec.id;
        let accent_color = urgency_accent(rec.urgency, look);
        let card_fill = look.transparency.panel_fill(look.bg_overlay);
        let border_color = match rec.urgency {
            NotificationUrgency::Critical => look.border_danger,
            _ => look
                .transparency
                .frosted_border(look.kit.alpha(look.border_base, 0.75)),
        };

        let header_source = rec.display_source();
        let hub_dismiss = self.hub.clone();
        let close_btn = el()
            .key(format!("toast-close-{toast_id}"))
            .role("button")
            .label("Dismiss notification")
            .size(22.0, 22.0)
            .items_center()
            .justify_center()
            .radius(resolve_pill_radius(11.0, panel_style.corner_radius))
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(move |host: &mut ComponentHost| {
                let _ = hub_dismiss.notifications().dismiss(toast_id);
                host.dispatch(ShellAction::RequestRedraw);
            })
            .child(icon_el(IconName::Close, 12.0, look.text_muted));

        let header_row = row()
            .w_full()
            .items_center()
            .gap(6.0)
            .child(
                text(header_source)
                    .font(scale_text_style(
                        look.kit.ty.small_medium,
                        panel_style.font_scale,
                    ))
                    .color(look.text_muted)
                    .truncate(),
            )
            .child(spacer())
            .child(close_btn);

        let mut content_col = col().grow(1.0).min_w(0.0).gap(4.0).child(header_row);

        if !rec.summary.is_empty() {
            content_col = content_col.child(
                text(&rec.summary)
                    .font(scale_text_style(
                        TextStyle::new(12.5, 600.0),
                        panel_style.font_scale,
                    ))
                    .color(look.text_strong)
                    .wrap(),
            );
        }

        if !rec.body_spans.is_empty() {
            content_col = content_col.child(render_markup_body(
                &rec.body_spans,
                &rec.body_plain,
                look,
                panel_style.font_scale,
            ));
        } else if !rec.body_plain.is_empty() {
            content_col = content_col.child(
                text(&rec.body_plain)
                    .font(scale_text_style(look.kit.ty.small, panel_style.font_scale))
                    .color(look.text_base)
                    .wrap(),
            );
        }

        if let Some(progress_val) = rec.overlay.value {
            let frac = (progress_val.clamp(0, 100) as f32) / 100.0;
            let bar_r = resolve_pill_radius(3.0, panel_style.corner_radius);
            let mut fill_row = row().w_full().min_w(0.0).h(5.0).clip_rounded(bar_r);
            if frac > 0.0 {
                fill_row = fill_row.child(
                    el().grow(frac)
                        .min_w(0.0)
                        .h(5.0)
                        .radius(bar_r)
                        .fill(accent_color),
                );
            }
            if frac < 1.0 {
                fill_row = fill_row.child(el().grow(1.0 - frac).min_w(0.0).h(5.0));
            }
            content_col = content_col.child(
                el().key(format!("toast-progress-{toast_id}"))
                    .w_full()
                    .h(5.0)
                    .mt(2.0)
                    .radius(bar_r)
                    .fill(look.fill.muted)
                    .child(fill_row),
            );
        }

        let visible_actions: Vec<_> = rec
            .actions
            .iter()
            .filter(|a| a.key != "default" && !a.label.trim().is_empty())
            .take(3)
            .collect();
        if !visible_actions.is_empty() {
            let mut actions_row = row().w_full().gap(6.0).mt(4.0);
            for act in visible_actions {
                let hub_act = self.hub.clone();
                let key_owned = act.key.clone();
                let pill = el()
                    .key(format!("toast-act-{toast_id}-{}", act.key))
                    .role("button")
                    .label(&act.label)
                    .px(10.0)
                    .py(4.0)
                    .radius(resolve_panel_radius(
                        look.round(6.0),
                        panel_style.corner_radius,
                    ))
                    .fill(look.fill.muted)
                    .hover_fill(look.kit.c.hover)
                    .press_fill(look.kit.c.pressed)
                    .border(1.0, look.border_subtle)
                    .cursor(Cursor::Pointer)
                    .on_press(move |host: &mut ComponentHost| {
                        if let Some(target) = hub_act
                            .notifications()
                            .invoke_action(toast_id, &key_owned, None)
                        {
                            let snap = hub_act.snapshot();
                            if let Some(win_id) = match_notification_window_id(
                                snap.compositor.open_windows(),
                                target.desktop_entry.as_deref(),
                                &target.app_name,
                            ) {
                                host.dispatch(ShellAction::FocusWindow(win_id));
                            }
                        }
                        host.dispatch(ShellAction::RequestRedraw);
                    })
                    .child(
                        text(&act.label)
                            .font(scale_text_style(
                                look.kit.ty.small_medium,
                                panel_style.font_scale,
                            ))
                            .color(look.text_strong),
                    );
                actions_row = actions_row.child(pill);
            }
            content_col = content_col.child(actions_row);
        }

        let leading_icon = self.render_toast_icon(toast, look, accent_color);

        let accent_rail = el().w(3.0).h(32.0).radius(1.5).fill(accent_color);

        let hub_invoke = self.hub.clone();
        let active_decoration = look.active_panel_decoration();
        let toast_radius = look.panel_corner_radius(panel_style.corner_radius);
        let mut card = row()
            .key(format!("toast-card-{toast_id}"))
            .role("alert")
            .label(&rec.summary)
            .w(width)
            .padding(12.0)
            .gap(10.0)
            .items_start()
            .radius(toast_radius)
            .fill(card_fill)
            .cursor(Cursor::Pointer)
            .on_press(move |host: &mut ComponentHost| {
                if let Some(target) = hub_invoke.notifications().invoke(Some(toast_id), None) {
                    let snap = hub_invoke.snapshot();
                    if let Some(win_id) = match_notification_window_id(
                        snap.compositor.open_windows(),
                        target.desktop_entry.as_deref(),
                        &target.app_name,
                    ) {
                        host.dispatch(ShellAction::FocusWindow(win_id));
                    }
                }
                host.dispatch(ShellAction::RequestRedraw);
            })
            .child(accent_rail)
            .child(leading_icon)
            .child(content_col);

        if let Some(dec) = active_decoration {
            if look.effects.panel_border
                && let Some(border) = dec.border
            {
                if rec.urgency == NotificationUrgency::Critical {
                    card = card.border(border.max_width().max(1.0), look.border_danger);
                } else {
                    card = border.apply_to(card);
                }
            }
        } else {
            card = card.border(1.0, border_color);
        }

        if pause_on_hover {
            let hub_hover = self.hub.clone();
            card = card.on_hover_change(
                move |_host: &mut ComponentHost, hovered: bool, _tx: &mut Tx| {
                    if hovered {
                        hub_hover.notifications().pause_timers();
                    } else {
                        hub_hover.notifications().resume_timers();
                    }
                },
            );
        }

        // Compositor-side frosted glass is signaled via `PanelGlassSpec`; skip Rune's in-surface
        // `El::backdrop_blur` on isolated offscreen toast surfaces.
        look.apply_panel_effects(card)
    }

    fn render_toast_icon(&self, toast: &ActiveToast, look: &KylverLook, accent_color: Color) -> El {
        if let Some(raw_img) = toast.image_data.as_ref()
            && raw_img.width > 0
            && raw_img.height > 0
        {
            let px = Pixels::new();
            px.set(raw_img.width, raw_img.height, raw_img.rgba.to_vec());
            return el()
                .size(34.0, 34.0)
                .clip_rounded(look.round(8.0))
                .pixels_fit(&px, SurfaceFit::Fill);
        }

        if let Some(path) = toast
            .record
            .image_path
            .as_deref()
            .or(toast.record.app_icon_path.as_deref())
            && let ScaledImageStatus::Ready(cached) =
                self.image_pool.get_or_load(path, Some(68.0), Some(68.0))
        {
            let px = cached.to_rune_pixels();
            return el()
                .size(34.0, 34.0)
                .clip_rounded(look.round(8.0))
                .pixels_fit(&px, SurfaceFit::Fill);
        }

        let icon_name = match toast.record.urgency {
            NotificationUrgency::Critical => IconName::Warning,
            _ => IconName::Bell,
        };
        el().size(32.0, 32.0)
            .radius(look.round(8.0))
            .fill(look.fill.muted)
            .center()
            .child(icon_el(icon_name, 16.0, accent_color))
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
        self.hub.notifications().resume_timers();
        self.image_pool.clear();
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let notif = &ctx.snapshot.notifications;
        if notif.active_toasts.is_empty() {
            return el().key("notifications-toast-empty").w_full().h_full();
        }

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let panel_style = PanelStyle::from_look(&look);
        let cfg = &notif.config;
        let width = (cfg.width as f32).clamp(300.0, 440.0);
        let max_visible = cfg.max_visible.clamp(1, 8);

        let visible_toasts = group_visible_toasts(&notif.active_toasts, max_visible);
        let mut stack = col()
            .key("notifications-toast-stack")
            .w(width)
            .gap(TOAST_STACK_GAP);

        for (toast, extra_count) in visible_toasts {
            let mut card =
                self.render_toast_card(toast, width, &look, panel_style, cfg.pause_on_hover);
            if extra_count > 0 {
                card = col().w(width).gap(4.0).child(card).child(
                    row().w_full().px(10.0).child(spacer()).child(
                        text(format!("+{extra_count} more from {}", toast.app_name()))
                            .font(scale_text_style(look.kit.ty.small, panel_style.font_scale))
                            .color(look.text_muted),
                    ),
                );
            }
            stack = stack.child(card);
        }

        let output_size = ctx.output_size();
        let (x, y) = anchor_toast_stack(cfg.anchor, width, output_size, notif.active_toasts.len());

        el().key("notifications-toast-root")
            .w_full()
            .h_full()
            .child(
                el().key("notifications-toast-pos")
                    .absolute(x, y)
                    .child(stack),
            )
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
            .filter(|rect| {
                rect.x.is_finite()
                    && rect.y.is_finite()
                    && rect.width.is_finite()
                    && rect.height.is_finite()
                    && rect.width > 0.0
                    && rect.height > 0.0
            })
            .collect();
        Some(rects)
    }
}

impl Drop for NotificationToastSurface {
    fn drop(&mut self) {
        self.hub.notifications().resume_timers();
        self.image_pool.clear();
    }
}

/// Groups active toasts into per-app representatives (returning `(head_toast, extra_in_group)`)
/// capped at `max_visible`, preserving newest-first arrival order.
fn group_visible_toasts(toasts: &[ActiveToast], max_visible: usize) -> Vec<(&ActiveToast, usize)> {
    let mut order: Vec<String> = Vec::new();
    let mut groups: BTreeMap<String, Vec<&ActiveToast>> = BTreeMap::new();
    for toast in toasts {
        let key = toast.record.display_source().to_ascii_lowercase();
        if !groups.contains_key(&key) {
            order.push(key.clone());
        }
        groups.entry(key).or_default().push(toast);
    }

    let mut out = Vec::new();
    for key in order.into_iter().take(max_visible) {
        if let Some(items) = groups.get(&key)
            && let Some(head) = items.first()
        {
            out.push((*head, items.len().saturating_sub(1)));
        }
    }
    out
}

fn anchor_toast_stack(
    anchor: NotificationAnchor,
    width: f32,
    output_size: (f32, f32),
    toast_count: usize,
) -> (f32, f32) {
    let mon_w = output_size.0.max(width + TOAST_EDGE_MARGIN * 2.0);
    let mon_h = output_size.1.max(240.0);
    let est_stack_h = (toast_count.clamp(1, 5) as f32) * 96.0;

    let x = match anchor {
        NotificationAnchor::TopLeft | NotificationAnchor::BottomLeft => TOAST_EDGE_MARGIN,
        NotificationAnchor::TopCenter | NotificationAnchor::BottomCenter => {
            ((mon_w - width) * 0.5).max(TOAST_EDGE_MARGIN)
        }
        NotificationAnchor::TopRight | NotificationAnchor::BottomRight => {
            (mon_w - width - TOAST_EDGE_MARGIN).max(TOAST_EDGE_MARGIN)
        }
    };
    let y = match anchor {
        NotificationAnchor::TopLeft
        | NotificationAnchor::TopCenter
        | NotificationAnchor::TopRight => TOAST_BAR_CLEARANCE + TOAST_EDGE_MARGIN,
        NotificationAnchor::BottomLeft
        | NotificationAnchor::BottomCenter
        | NotificationAnchor::BottomRight => {
            (mon_h - est_stack_h - TOAST_EDGE_MARGIN).max(TOAST_BAR_CLEARANCE)
        }
    };
    (x, y)
}

fn urgency_accent(urgency: NotificationUrgency, look: &KylverLook) -> Color {
    match urgency {
        NotificationUrgency::Low => look.text_muted,
        NotificationUrgency::Normal => look.accent,
        NotificationUrgency::Critical => look.text_danger,
    }
}

fn render_markup_body(
    spans: &[MarkupSpan],
    plain_fallback: &str,
    look: &KylverLook,
    font_scale: f32,
) -> El {
    let has_rich = spans
        .iter()
        .any(|s| s.bold || s.italic || s.underline || s.link.is_some());
    if !has_rich {
        return text(plain_fallback)
            .font(scale_text_style(look.kit.ty.small, font_scale))
            .color(look.text_base)
            .wrap();
    }

    let mut line = row().w_full().gap(2.0);
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        let mut style = scale_text_style(look.kit.ty.small, font_scale);
        if span.bold {
            style.weight = 700.0;
        }
        if span.italic {
            style.italic = true;
        }
        let color = if span.link.is_some() {
            look.text_accent
        } else {
            look.text_base
        };
        line = line.child(text(&span.text).font(style).color(color));
    }
    line
}

#[cfg(test)]
mod tests {
    use kylver_services::notifications::IncomingNotification;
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
