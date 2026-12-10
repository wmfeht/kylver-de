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
use kylver_services::notifications::{
    ActiveToast, MarkupSpan, NotificationAnchor, NotificationUrgency, match_notification_window_id,
};
use kylver_services::{ServiceHub, ServiceSlice, ShellSnapshot};
use kylver_shell_core::{
    ComponentHost, KeyboardMode, NOTIFICATION_TOAST_SURFACE_ID, PanelRole, ShellAction,
    ShellComponent, SurfaceContext, SurfaceLayer, SurfacePlacement, SurfaceSpec,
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
                        TextStyle::new(look.base_font_size + 0.5, 600.0),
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
        let mut card = row()
            .key(format!("toast-card-{toast_id}"))
            .role("alert")
            .label(&rec.summary)
            .w(width)
            .padding(12.0)
            .gap(10.0)
            .items_start()
            .radius(panel_style.corner_radius)
            .fill(card_fill)
            .border(1.0, border_color)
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
        look.effects.apply_to(card)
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

    fn on_hide(&mut self) {
        self.hub.notifications().resume_timers();
        self.image_pool.clear();
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let notif = &ctx.snapshot.notifications;
        if notif.active_toasts.is_empty() {
            return el().key("notifications-toast-empty").w_full().h_full();
        }

        let look = KylverLook::from_tokens(&ctx.snapshot.theme.tokens);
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
}
