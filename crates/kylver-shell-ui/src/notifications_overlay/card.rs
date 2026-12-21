// SPDX-License-Identifier: MIT

use super::NotificationToastSurface;
use crate::luau_renderer::ScaledImageStatus;
use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelStyle, resolve_panel_radius, resolve_pill_radius, scale_text_style,
};
use kylver_services::ServiceHub;
use kylver_services::notifications::{
    ActiveToast, InvokeTarget, MarkupSpan, NotificationAction, NotificationUrgency,
};
use kylver_shell_core::{ComponentHost, ShellAction, dispatch_notification_invocation};
use rune::{
    Color, Cursor, El, Pixels, Span, SurfaceFit, TextStyle, Tx, col, el, row, spacer, text,
};

const PADDING: f32 = 12.0;
const GAP: f32 = 4.0;
const CLOSE_SIZE: f32 = 22.0;
const SUMMARY_LINES: usize = 2;
const BODY_LINES: usize = 3;
const ACTION_PADDING: f32 = 4.0;
const PROGRESS_HEIGHT: f32 = 5.0;
const THUMBNAIL: f32 = 34.0;
const CARD_GAP: f32 = 10.0;
const RAIL_WIDTH: f32 = 3.0;
const ACTION_GAP: f32 = 6.0;
const ACTION_MIN_WIDTH: f32 = 38.0;

fn preview_style(style: TextStyle, scale: f32) -> TextStyle {
    let style = scale_text_style(style, scale);
    style.lh((style.size * 1.25).max(style.line_height).ceil())
}

fn actions(toast: &ActiveToast) -> impl Iterator<Item = &NotificationAction> {
    toast
        .record
        .actions
        .iter()
        .filter(|a| a.key != "default" && !a.label.trim().is_empty())
        .take(3)
}

fn thumbnail(px: &Pixels, look: &KylverLook) -> El {
    el().size(THUMBNAIL, THUMBNAIL)
        .clip_rounded(look.round(8.0))
        .pixels_fit(px, SurfaceFit::Fill)
}

impl NotificationToastSurface {
    fn render_toast_icon(&self, toast: &ActiveToast, look: &KylverLook, accent_color: Color) -> El {
        if let Some(raw_img) = toast
            .image_data
            .as_ref()
            .filter(|img| img.width > 0 && img.height > 0)
        {
            let px = Pixels::new();
            px.set(raw_img.width, raw_img.height, raw_img.rgba.to_vec());
            return thumbnail(&px, look);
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
            return thumbnail(&px, look);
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

#[derive(Clone, Copy)]
pub(super) struct ToastRenderer<'a> {
    pub(super) surface: &'a NotificationToastSurface,
    pub(super) look: &'a KylverLook,
    pub(super) panel_style: PanelStyle,
    pub(super) compact: bool,
}

impl ToastRenderer<'_> {
    fn small(&self) -> TextStyle {
        preview_style(self.look.kit.ty.small, self.panel_style.font_scale)
    }

    fn medium(&self) -> TextStyle {
        preview_style(self.look.kit.ty.small_medium, self.panel_style.font_scale)
    }

    fn headline(&self) -> TextStyle {
        preview_style(TextStyle::new(12.5, 600.0), self.panel_style.font_scale)
    }

    fn preview_lines(&self, normal: usize) -> usize {
        if self.compact { 1 } else { normal }
    }

    fn group_min_width(&self, group: &[&ActiveToast]) -> f32 {
        let count = actions(group[0]).count();
        let action_width =
            count as f32 * ACTION_MIN_WIDTH + count.saturating_sub(1) as f32 * ACTION_GAP;
        let icon = if self.compact {
            0.0
        } else {
            THUMBNAIL + CARD_GAP
        };
        2.0 * PADDING + CARD_GAP + RAIL_WIDTH + icon + action_width.max(96.0)
    }

    // Only shorten previews for groups that cannot fit even an empty stack.
    pub(super) fn fit_group(
        self,
        group: &[&ActiveToast],
        width: f32,
        height: f32,
    ) -> Option<(Self, f32)> {
        let compact = Self {
            compact: true,
            ..self
        };
        [self, compact].into_iter().find_map(|layout| {
            let needed = layout.group_height(group);
            (width >= layout.group_min_width(group) && needed <= height).then_some((layout, needed))
        })
    }

    // Reserve the full wrapped preview before creating any interactive nodes.
    // Rune can use fewer lines, but never needs to squeeze out the action row.
    fn group_height(&self, group: &[&ActiveToast]) -> f32 {
        let toast = group[0];
        let rec = &toast.record;
        let mut height = CLOSE_SIZE.max(self.medium().line_height);
        if !rec.summary.is_empty() {
            height += GAP + self.preview_lines(SUMMARY_LINES) as f32 * self.headline().line_height;
        }
        if !rec.body_spans.is_empty() || !rec.body_plain.is_empty() {
            height += GAP + self.preview_lines(BODY_LINES) as f32 * self.small().line_height;
        }
        if rec.overlay.value.is_some() {
            height += GAP + 2.0 + PROGRESS_HEIGHT;
        }
        if actions(toast).next().is_some() {
            height += GAP * 2.0 + ACTION_PADDING * 2.0 + self.medium().line_height;
        }
        height = height.max(THUMBNAIL) + PADDING * 2.0;
        if group.len() > 1 {
            height += GAP + self.small().line_height;
        }
        height
    }

    pub(super) fn render_group(&self, group: &[&ActiveToast], width: f32, pause: bool) -> El {
        let toast = group[0];
        let extra = group.len() - 1;
        let card = self.render_card(toast, width, pause);
        if extra == 0 {
            return card;
        }
        let caption = format!("+{extra} more from {}", toast.record.display_source());
        col().w(width).gap(GAP).child(card).child(
            row().w_full().px(10.0).justify_end().child(
                text(&caption)
                    .key(format!("toast-caption-{}", toast.id()))
                    .font(self.small())
                    .shrink()
                    .min_w(0.0)
                    .truncate()
                    .color(self.look.text_muted),
            ),
        )
    }

    fn render_card(&self, toast: &ActiveToast, width: f32, pause_on_hover: bool) -> El {
        let look = self.look;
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

        let content_col = self.content(toast, accent_color);

        let accent_rail = el().w(RAIL_WIDTH).h(32.0).radius(1.5).fill(accent_color);

        let hub_invoke = self.surface.hub.clone();
        let active_decoration = look.active_panel_decoration();
        let toast_radius = look.panel_corner_radius(self.panel_style.corner_radius);
        let mut card = row()
            .key(format!("toast-card-{toast_id}"))
            .role("alert")
            .label(&rec.summary)
            .w(width)
            .padding(PADDING)
            .gap(CARD_GAP)
            .items_start()
            .radius(toast_radius)
            .fill(card_fill)
            .cursor(Cursor::Pointer)
            .on_press(move |host: &mut ComponentHost| {
                let target = hub_invoke.notifications().invoke(Some(toast_id), None);
                finish_invocation(host, &hub_invoke, target);
            })
            .child(accent_rail);
        if !self.compact {
            card = card.child(self.surface.render_toast_icon(toast, look, accent_color));
        }
        card = card.child(content_col);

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
            card = self.pause_on_hover(card);
        }

        // Compositor-side frosted glass is signaled via `PanelGlassSpec`; skip Rune's in-surface
        // `El::backdrop_blur` on isolated offscreen toast surfaces.
        look.apply_panel_effects(card)
    }

    fn pause_on_hover(&self, card: El) -> El {
        let hub_hover = self.surface.hub.clone();
        card.on_hover_change(
            move |_host: &mut ComponentHost, hovered: bool, _tx: &mut Tx| {
                if hovered {
                    hub_hover.notifications().pause_timers();
                } else {
                    hub_hover.notifications().resume_timers();
                }
            },
        )
    }

    fn header(&self, toast: &ActiveToast) -> El {
        let rec = &toast.record;
        let toast_id = rec.id;
        let header_source = rec.display_source();
        let close_btn = self.close_button(toast_id);

        row()
            .w_full()
            .items_center()
            .gap(6.0)
            .child(
                text(header_source)
                    .font(self.medium())
                    .shrink()
                    .min_w(0.0)
                    .color(self.look.text_muted)
                    .truncate(),
            )
            .child(spacer())
            .child(close_btn)
    }

    fn close_button(&self, toast_id: u32) -> El {
        let (look, panel_style) = (self.look, self.panel_style);
        let hub_dismiss = self.surface.hub.clone();
        el().key(format!("toast-close-{toast_id}"))
            .role("button")
            .label("Dismiss notification")
            .size(CLOSE_SIZE, CLOSE_SIZE)
            .min_w(CLOSE_SIZE)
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
            .child(icon_el(IconName::Close, 12.0, look.text_muted))
    }

    fn content(&self, toast: &ActiveToast, accent_color: Color) -> El {
        let rec = &toast.record;
        let header_row = self.header(toast);
        let mut content_col = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(GAP)
            .child(header_row);

        if !rec.summary.is_empty() {
            content_col = content_col.child(
                text(&rec.summary)
                    .font(self.headline())
                    .color(self.look.text_strong)
                    .wrap()
                    .max_lines(self.preview_lines(SUMMARY_LINES)),
            );
        }

        if !rec.body_spans.is_empty() || !rec.body_plain.is_empty() {
            content_col = content_col.child(
                render_markup_body(&rec.body_spans, &rec.body_plain, self.look)
                    .font(self.small())
                    .color(self.look.text_base)
                    .wrap()
                    .max_lines(self.preview_lines(BODY_LINES)),
            );
        }

        if let Some(progress_val) = rec.overlay.value {
            content_col = content_col.child(self.progress(rec.id, progress_val, accent_color));
        }
        if let Some(actions) = self.actions(toast) {
            content_col = content_col.child(actions);
        }
        content_col
    }

    fn progress(&self, toast_id: u32, progress_val: u8, accent_color: Color) -> El {
        let (look, panel_style) = (self.look, self.panel_style);
        let frac = (progress_val.clamp(0, 100) as f32) / 100.0;
        let bar_r = resolve_pill_radius(3.0, panel_style.corner_radius);
        let mut fill_row = row()
            .w_full()
            .min_w(0.0)
            .h(PROGRESS_HEIGHT)
            .clip_rounded(bar_r);
        if frac > 0.0 {
            fill_row = fill_row.child(
                el().grow(frac)
                    .min_w(0.0)
                    .h(PROGRESS_HEIGHT)
                    .radius(bar_r)
                    .fill(accent_color),
            );
        }
        if frac < 1.0 {
            fill_row = fill_row.child(el().grow(1.0 - frac).min_w(0.0).h(PROGRESS_HEIGHT));
        }
        el().key(format!("toast-progress-{toast_id}"))
            .w_full()
            .h(PROGRESS_HEIGHT)
            .mt(2.0)
            .radius(bar_r)
            .fill(look.fill.muted)
            .child(fill_row)
    }

    fn actions(&self, toast: &ActiveToast) -> Option<El> {
        let mut visible = actions(toast).peekable();
        visible.peek()?;
        let mut actions_row = row().w_full().gap(ACTION_GAP).mt(GAP);
        for act in visible {
            actions_row = actions_row.child(self.action_pill(toast.id(), act));
        }
        Some(actions_row)
    }

    fn action_pill(&self, toast_id: u32, act: &NotificationAction) -> El {
        let (look, panel_style) = (self.look, self.panel_style);
        let hub_act = self.surface.hub.clone();
        let key_owned = act.key.clone();
        el().key(format!("toast-act-{toast_id}-{}", act.key))
            .role("button")
            .label(&act.label)
            .px(10.0)
            .py(ACTION_PADDING)
            .shrink()
            .min_w(ACTION_MIN_WIDTH)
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
                let target = hub_act
                    .notifications()
                    .invoke_action(toast_id, &key_owned, None);
                finish_invocation(host, &hub_act, target);
            })
            .child(
                text(&act.label)
                    .font(self.medium())
                    .shrink()
                    .min_w(0.0)
                    .truncate()
                    .color(look.text_strong),
            )
    }
}

fn finish_invocation(host: &mut ComponentHost, hub: &ServiceHub, target: Option<InvokeTarget>) {
    if let Some(target) = target {
        dispatch_notification_invocation(hub, &target, |action| host.dispatch(action));
    }
    host.dispatch(ShellAction::RequestRedraw);
}

fn urgency_accent(urgency: NotificationUrgency, look: &KylverLook) -> Color {
    match urgency {
        NotificationUrgency::Low => look.text_muted,
        NotificationUrgency::Normal => look.accent,
        NotificationUrgency::Critical => look.text_danger,
    }
}

fn has_markup(s: &MarkupSpan) -> bool {
    s.bold || s.italic || s.underline || s.link.is_some()
}

fn render_markup_body(spans: &[MarkupSpan], plain_fallback: &str, look: &KylverLook) -> El {
    if !spans.iter().any(has_markup) {
        return text(plain_fallback);
    }
    // Wrap the whole message as one paragraph, not a row of unbounded fragments.
    let mut body = String::new();
    let mut styles = Vec::new();
    for span in spans {
        let start = body.len();
        body.push_str(&span.text);
        if has_markup(span) {
            let mut style = Span::new(start, body.len());
            style.weight = span.bold.then_some(700.0);
            style.italic = span.italic;
            style.color = span.link.as_ref().map(|_| look.text_accent);
            style.underline = span.underline.then_some(look.text_base);
            styles.push(style);
        }
    }
    text(body).spans(styles)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc};

    use kylver_protocol::ipc::CaptureEventPayload;
    use kylver_services::SCREENSHOT_ANNOTATE_ACTION_KEY;
    use kylver_shell_core::{ShellDispatcher, SurfaceContext};

    use super::*;

    #[test]
    fn annotate_action_button_dispatches_annotate_screenshot() {
        let hub = ServiceHub::offline();
        hub.record_capture_event(CaptureEventPayload::ScreenshotSaved {
            path: "/tmp/toast-shot.png".to_owned(),
            hdr_path: None,
            width: 1280,
            height: 720,
            copied_to_clipboard: true,
            annotate: false,
        });

        let toast = hub.snapshot().notifications.active_toasts[0].clone();
        assert_eq!(
            actions(&toast)
                .map(|a| (a.key.as_str(), a.label.as_str()))
                .collect::<Vec<_>>(),
            vec![("annotate", "Annotate")]
        );

        let target =
            hub.notifications()
                .invoke_action(toast.id(), SCREENSHOT_ANNOTATE_ACTION_KEY, None);
        assert!(target.is_some());

        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let ctx = SurfaceContext::new(
            "notifications-toast",
            Arc::new(hub.snapshot()),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let mut host = ComponentHost::new(
            Box::new(NotificationToastSurface::new(hub.clone())),
            ctx,
            dispatcher,
        );
        finish_invocation(&mut host, &hub, target);

        let emitted: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(
            emitted,
            vec![
                ShellAction::AnnotateScreenshot("/tmp/toast-shot.png".to_owned()),
                ShellAction::RequestRedraw,
            ]
        );
    }

    #[test]
    fn annotate_action_without_tracked_path_posts_capture_error_toast() {
        let hub = ServiceHub::offline();
        let outcome = hub
            .notifications()
            .ingest(kylver_services::IncomingNotification {
                app_name: "Kylver Capture".to_owned(),
                summary: "Screenshot Saved".to_owned(),
                body: "lost.png".to_owned(),
                actions: vec![
                    SCREENSHOT_ANNOTATE_ACTION_KEY.to_owned(),
                    "Annotate".to_owned(),
                ],
                ..kylver_services::IncomingNotification::default()
            });
        let target =
            hub.notifications()
                .invoke_action(outcome.id, SCREENSHOT_ANNOTATE_ACTION_KEY, None);
        assert!(target.is_some());

        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let ctx = SurfaceContext::new(
            "notifications-toast",
            Arc::new(hub.snapshot()),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let mut host = ComponentHost::new(
            Box::new(NotificationToastSurface::new(hub.clone())),
            ctx,
            dispatcher,
        );
        finish_invocation(&mut host, &hub, target);

        let emitted: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(emitted, vec![ShellAction::RequestRedraw]);
        assert!(
            hub.snapshot()
                .notifications
                .active_toasts
                .iter()
                .any(|t| t.summary() == "Capture Error")
        );
    }
}
