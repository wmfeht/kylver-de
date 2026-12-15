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
    match_notification_window_id,
};
use kylver_shell_core::{ComponentHost, ShellAction};
use rune::{Color, Cursor, El, Pixels, SurfaceFit, TextStyle, Tx, col, el, row, spacer, text};

fn thumbnail(px: &Pixels, look: &KylverLook) -> El {
    el().size(34.0, 34.0)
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

pub(super) struct ToastRenderer<'a> {
    pub(super) surface: &'a NotificationToastSurface,
    pub(super) look: &'a KylverLook,
    pub(super) panel_style: PanelStyle,
}

impl ToastRenderer<'_> {
    pub(super) fn render_card(&self, toast: &ActiveToast, width: f32, pause_on_hover: bool) -> El {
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
        let leading_icon = self.surface.render_toast_icon(toast, look, accent_color);

        let accent_rail = el().w(3.0).h(32.0).radius(1.5).fill(accent_color);

        let hub_invoke = self.surface.hub.clone();
        let active_decoration = look.active_panel_decoration();
        let toast_radius = look.panel_corner_radius(self.panel_style.corner_radius);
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
                let target = hub_invoke.notifications().invoke(Some(toast_id), None);
                finish_invocation(host, &hub_invoke, target);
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
        let (look, panel_style) = (self.look, self.panel_style);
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
                    .font(scale_text_style(
                        look.kit.ty.small_medium,
                        panel_style.font_scale,
                    ))
                    .color(look.text_muted)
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
            .child(icon_el(IconName::Close, 12.0, look.text_muted))
    }

    fn content(&self, toast: &ActiveToast, accent_color: Color) -> El {
        let (look, panel_style) = (self.look, self.panel_style);
        let rec = &toast.record;
        let header_row = self.header(toast);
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
            content_col =
                content_col.child(plain_body(&rec.body_plain, look, panel_style.font_scale));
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
        el().key(format!("toast-progress-{toast_id}"))
            .w_full()
            .h(5.0)
            .mt(2.0)
            .radius(bar_r)
            .fill(look.fill.muted)
            .child(fill_row)
    }

    fn actions(&self, toast: &ActiveToast) -> Option<El> {
        let rec = &toast.record;
        let toast_id = rec.id;
        let visible_actions: Vec<_> = rec
            .actions
            .iter()
            .filter(|a| a.key != "default" && !a.label.trim().is_empty())
            .take(3)
            .collect();
        if visible_actions.is_empty() {
            return None;
        }
        let mut actions_row = row().w_full().gap(6.0).mt(4.0);
        for act in visible_actions {
            actions_row = actions_row.child(self.action_pill(toast_id, act));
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
                let target = hub_act
                    .notifications()
                    .invoke_action(toast_id, &key_owned, None);
                finish_invocation(host, &hub_act, target);
            })
            .child(
                text(&act.label)
                    .font(scale_text_style(
                        look.kit.ty.small_medium,
                        panel_style.font_scale,
                    ))
                    .color(look.text_strong),
            )
    }
}

fn finish_invocation(host: &mut ComponentHost, hub: &ServiceHub, target: Option<InvokeTarget>) {
    if let Some(target) = target {
        let snap = hub.snapshot();
        if let Some(win_id) = match_notification_window_id(
            snap.compositor.open_windows(),
            target.desktop_entry.as_deref(),
            &target.app_name,
        ) {
            host.dispatch(ShellAction::FocusWindow(win_id));
        }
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

fn plain_body(body: &str, look: &KylverLook, font_scale: f32) -> El {
    text(body)
        .font(scale_text_style(look.kit.ty.small, font_scale))
        .color(look.text_base)
        .wrap()
}

fn render_markup_body(
    spans: &[MarkupSpan],
    plain_fallback: &str,
    look: &KylverLook,
    font_scale: f32,
) -> El {
    let has_rich = spans.iter().any(has_markup);
    if !has_rich {
        return plain_body(plain_fallback, look, font_scale);
    }

    let mut line = row().w_full().gap(2.0);
    for span in spans {
        if span.text.is_empty() {
            continue;
        }
        line = line.child(render_span(span, look, font_scale));
    }
    line
}

fn render_span(span: &MarkupSpan, look: &KylverLook, font_scale: f32) -> El {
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
    text(&span.text).font(style).color(color)
}
