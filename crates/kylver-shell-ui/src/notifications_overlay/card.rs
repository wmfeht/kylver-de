// SPDX-License-Identifier: MIT

use super::NotificationToastSurface;
use super::hover_pin::ToastHoverPin;
use crate::luau_renderer::ScaledImageStatus;
use crate::{composite_srgb_over, linear_contrast_ratio};
use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelStyle, resolve_panel_radius, resolve_pill_radius, scale_text_style,
};
use kylver_services::ServiceHub;
use kylver_services::notifications::{
    ActiveToast, InvokeTarget, MarkupSpan, NotificationAction, NotificationRecord,
    NotificationUrgency,
};
use kylver_shell_core::{ComponentHost, ShellAction, dispatch_notification_invocation};
use rune::{
    Color, Cursor, El, Key, KeyEvent, Pixels, Span, SurfaceFit, TextStyle, Tx, col, el, row, text,
};

const PADDING: f32 = 12.0;
const GAP: f32 = 6.0;
const HEADER_GAP: f32 = 2.0;
const CLOSE_SIZE: f32 = 32.0;
const CLOSE_ICON_SIZE: f32 = 16.0;
const SUMMARY_LINES: usize = 2;
const BODY_LINES: usize = 3;
const ACTION_MIN_HEIGHT: f32 = 32.0;
const ACTION_PAD_X: f32 = 12.0;
const ACTION_PAD_Y: f32 = 6.0;
const ACTION_ICON_SIZE: f32 = 16.0;
const ACTION_ICON_GAP: f32 = 6.0;
const PROGRESS_HEIGHT: f32 = 4.0;
const BADGE_SIZE: f32 = 36.0;
const BADGE_ICON_SIZE: f32 = 18.0;
const CARD_GAP: f32 = 12.0;
const ACTION_GAP: f32 = 6.0;
const ACTION_MIN_WIDTH: f32 = 44.0;
const MIN_TEXT_CONTRAST: f32 = 4.5;
const MIN_NON_TEXT_CONTRAST: f32 = 3.0;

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

fn is_mark_read(act: &NotificationAction) -> bool {
    let key = act.key.trim();
    let label = act.label.trim();
    key.eq_ignore_ascii_case("mark-read")
        || key.eq_ignore_ascii_case("mark_read")
        || label.eq_ignore_ascii_case("mark read")
}

fn action_icon(act: &NotificationAction) -> Option<IconName> {
    if is_mark_read(act) {
        return Some(IconName::CheckCheck);
    }
    act.icon_name.as_deref().and_then(IconName::from_id)
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

const TOAST_ICON_RULES: &[(IconName, &[&str], &[&str])] = &[
    (
        IconName::Video,
        &["recording"],
        &["recording", "video", "camera-video"],
    ),
    (IconName::Image, &["screenshot"], &["screenshot", "image"]),
    (
        IconName::Terminal,
        &[],
        &["terminal", "cargo", "foot", "kitty", "alacritty", "ghostty"],
    ),
    (
        IconName::MessageSquare,
        &["im"],
        &[
            "signal", "chat", "message", "mail", "discord", "slack", "telegram", "element",
        ],
    ),
    (IconName::Battery, &[], &["battery", "upower"]),
];

fn toast_icon_name(rec: &NotificationRecord) -> IconName {
    if rec.urgency == NotificationUrgency::Critical {
        return IconName::Warning;
    }
    let category = rec.category.as_deref().unwrap_or("").to_ascii_lowercase();
    let combined = format!(
        "{} {} {} {}",
        rec.app_name,
        rec.app_icon,
        rec.desktop_entry.as_deref().unwrap_or(""),
        rec.summary,
    )
    .to_ascii_lowercase();

    TOAST_ICON_RULES
        .iter()
        .find_map(|(icon, cat_prefixes, keywords)| {
            let cat_match = cat_prefixes.iter().any(|p| category.starts_with(p));
            (cat_match || contains_any(&combined, keywords)).then_some(*icon)
        })
        .unwrap_or(IconName::Bell)
}

fn blend_linear(a: Color, b: Color, t: f32) -> Color {
    let inv = 1.0 - t;
    Color {
        r: a.r * inv + b.r * t,
        g: a.g * inv + b.g * t,
        b: a.b * inv + b.b * t,
        a: 1.0,
    }
}

fn min_contrast_over(color: Color, backgrounds: &[Color]) -> f32 {
    backgrounds
        .iter()
        .map(|bg| linear_contrast_ratio(color, *bg))
        .fold(f32::INFINITY, f32::min)
}

fn blend_toward_target(
    preferred: Color,
    anchor: Color,
    backgrounds: &[Color],
    target: f32,
) -> Option<Color> {
    if min_contrast_over(anchor, backgrounds) < target {
        return None;
    }
    for step in 1..=32 {
        let candidate = blend_linear(preferred, anchor, step as f32 / 32.0);
        if min_contrast_over(candidate, backgrounds) >= target {
            return Some(candidate);
        }
    }
    Some(anchor)
}

pub(super) fn ensure_contrast(
    preferred: Color,
    backgrounds: &[Color],
    target: f32,
    look: &KylverLook,
) -> Color {
    let opaque_pref = Color {
        a: 1.0,
        ..preferred
    };
    if min_contrast_over(opaque_pref, backgrounds) >= target {
        return opaque_pref;
    }
    if let Some(color) = blend_toward_target(opaque_pref, look.text_strong, backgrounds, target) {
        return color;
    }
    let fallback = if look.is_light {
        Color::BLACK
    } else {
        Color::WHITE
    };
    let opposite = if look.is_light {
        Color::WHITE
    } else {
        Color::BLACK
    };
    blend_toward_target(opaque_pref, fallback, backgrounds, target)
        .or_else(|| blend_toward_target(opaque_pref, opposite, backgrounds, target))
        .unwrap_or(fallback)
}

fn thumbnail(px: &Pixels, look: &KylverLook) -> El {
    el().size(BADGE_SIZE, BADGE_SIZE)
        .clip_rounded(look.round(8.0))
        .pixels_fit(px, SurfaceFit::Fill)
}

#[derive(Clone, Copy)]
struct CardColors {
    card_fill: Color,
    card_bg: Color,
    border: Color,
    accent: Color,
    source: Color,
    caption: Color,
    close_fill: Color,
    close_border: Color,
    close_icon: Color,
    focus_ring: Color,
    badge_fill: Color,
    badge_icon: Color,
}

impl CardColors {
    fn resolve(urgency: NotificationUrgency, look: &KylverLook) -> Self {
        let card_fill = look.transparency.panel_fill(look.bg_overlay);
        let card_bg = composite_srgb_over(card_fill, look.bg_base);
        let accent = urgency_accent(urgency, look);
        let border = match urgency {
            NotificationUrgency::Critical => {
                ensure_contrast(look.border_danger, &[card_bg], MIN_NON_TEXT_CONTRAST, look)
            }
            _ => look
                .transparency
                .frosted_border(look.kit.alpha(look.border_base, 0.75)),
        };
        let close_fill = look.fill.muted;
        let close_bg = composite_srgb_over(close_fill, card_bg);
        let badge_fill = look.kit.alpha(accent, 0.16);
        let badge_bg = composite_srgb_over(badge_fill, card_bg);

        Self {
            card_fill,
            card_bg,
            border,
            accent,
            source: ensure_contrast(look.text_muted, &[card_bg], MIN_TEXT_CONTRAST, look),
            caption: ensure_contrast(look.text_accent, &[card_bg], MIN_TEXT_CONTRAST, look),
            close_fill,
            close_border: ensure_contrast(
                look.border_base,
                &[card_bg, close_bg],
                MIN_NON_TEXT_CONTRAST,
                look,
            ),
            close_icon: ensure_contrast(look.text_base, &[close_bg], MIN_NON_TEXT_CONTRAST, look),
            focus_ring: ensure_contrast(
                look.kit.c.border_focus,
                &[card_bg, close_bg],
                MIN_NON_TEXT_CONTRAST,
                look,
            ),
            badge_fill,
            badge_icon: ensure_contrast(accent, &[badge_bg], MIN_NON_TEXT_CONTRAST, look),
        }
    }
}

impl NotificationToastSurface {
    fn render_toast_icon(&self, toast: &ActiveToast, look: &KylverLook, colors: CardColors) -> El {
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
                self.image_pool.get_or_load(path, Some(72.0), Some(72.0))
        {
            let px = cached.to_rune_pixels();
            return thumbnail(&px, look);
        }

        let icon_name = toast_icon_name(&toast.record);
        el().size(BADGE_SIZE, BADGE_SIZE)
            .min_w(BADGE_SIZE)
            .mt(2.0)
            .radius(look.round(8.0))
            .fill(colors.badge_fill)
            .center()
            .child(icon_el(icon_name, BADGE_ICON_SIZE, colors.badge_icon))
    }
}

#[derive(Clone, Copy)]
struct ActionColors {
    fill: Color,
    border: Color,
    ink: Color,
    focus_ring: Color,
}

impl ActionColors {
    fn resolve(act: &NotificationAction, card: CardColors, look: &KylverLook) -> Self {
        let accent = is_mark_read(act);
        let fill = if accent {
            look.kit.alpha(look.accent, 0.16)
        } else {
            look.fill.muted
        };
        let bg = composite_srgb_over(fill, card.card_bg);
        let (pref_border, pref_ink) = if accent {
            (look.border_accent, look.text_accent)
        } else {
            (look.border_base, look.text_strong)
        };
        Self {
            fill,
            border: ensure_contrast(
                pref_border,
                &[card.card_bg, bg],
                MIN_NON_TEXT_CONTRAST,
                look,
            ),
            ink: ensure_contrast(pref_ink, &[bg], MIN_TEXT_CONTRAST, look),
            focus_ring: ensure_contrast(
                look.kit.c.border_focus,
                &[card.card_bg, bg],
                MIN_NON_TEXT_CONTRAST,
                look,
            ),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ToastRenderer<'a> {
    pub(super) surface: &'a NotificationToastSurface,
    pub(super) look: &'a KylverLook,
    pub(super) panel_style: PanelStyle,
    pub(super) pause_on_hover: bool,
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
        preview_style(TextStyle::new(13.0, 600.0), self.panel_style.font_scale)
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
            BADGE_SIZE + CARD_GAP
        };
        2.0 * PADDING + icon + action_width.max(CLOSE_SIZE + 64.0)
    }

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

    fn group_height(&self, group: &[&ActiveToast]) -> f32 {
        let toast = group[0];
        let rec = &toast.record;
        let mut head_height = self.medium().line_height;
        if !rec.summary.is_empty() {
            head_height +=
                HEADER_GAP + self.preview_lines(SUMMARY_LINES) as f32 * self.headline().line_height;
        }
        let mut height = (CLOSE_SIZE + 4.0).max(head_height);
        if !rec.body_spans.is_empty() || !rec.body_plain.is_empty() {
            height += GAP + self.preview_lines(BODY_LINES) as f32 * self.small().line_height;
        }
        if rec.overlay.value.is_some() {
            height += GAP + 2.0 + PROGRESS_HEIGHT;
        }
        if actions(toast).next().is_some() {
            let action_h =
                ACTION_MIN_HEIGHT.max(ACTION_PAD_Y * 2.0 + self.medium().line_height + 2.0);
            height += GAP + 2.0 + action_h;
        }
        height.max(BADGE_SIZE + 2.0) + PADDING * 2.0
    }

    pub(super) fn render_group(&self, group: &[&ActiveToast], width: f32) -> El {
        let toast = group[0];
        let extra = group.len() - 1;
        let look = self.look;
        let rec = &toast.record;
        let toast_id = rec.id;
        let colors = CardColors::resolve(rec.urgency, look);
        let content_col = self.content(toast, extra, colors);

        let press_ctx = self.dismiss_ctx(toast_id);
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
            .fill(colors.card_fill)
            .cursor(Cursor::Pointer)
            .on_press(move |host: &mut ComponentHost| {
                let target = press_ctx.hub.notifications().invoke(Some(toast_id), None);
                press_ctx.release_if_dismissed(target.as_ref());
                finish_invocation(host, &press_ctx.hub, target);
            });
        if !self.compact {
            card = card.child(self.surface.render_toast_icon(toast, look, colors));
        }
        card = card.child(content_col);
        card = apply_card_border(card, look, rec.urgency, colors.border);
        card = self.track_hover(card, toast_id);
        look.apply_panel_effects(card)
    }

    fn track_hover(&self, card: El, toast_id: u32) -> El {
        let hub_hover = self.surface.hub.clone();
        let hover_pin = self.surface.hover_pin.clone();
        let pause_on_hover = self.pause_on_hover;
        card.on_hover_change(
            move |_host: &mut ComponentHost, hovered: bool, tx: &mut Tx| {
                let changed = if hovered {
                    hover_pin.enter(toast_id)
                } else {
                    hover_pin.leave(toast_id)
                };
                if hovered || !changed {
                    tx.live_only();
                }
                if changed && pause_on_hover {
                    if hovered {
                        hub_hover.notifications().pause_timers();
                    } else {
                        hub_hover.notifications().resume_timers();
                    }
                }
            },
        )
    }

    fn top_row(&self, toast: &ActiveToast, extra: usize, colors: CardColors) -> El {
        let rec = &toast.record;
        let toast_id = rec.id;
        let mut source_row = row().w_full().min_w(0.0).items_center().gap(6.0).child(
            text(rec.display_source())
                .font(self.medium())
                .shrink()
                .min_w(0.0)
                .truncate()
                .color(colors.source),
        );
        if extra > 0 {
            let caption = format!("+{extra} more");
            source_row = source_row.child(
                text(&caption)
                    .key(format!("toast-caption-{toast_id}"))
                    .font(self.small())
                    .color(colors.caption),
            );
        }

        let mut head_col = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(HEADER_GAP)
            .child(source_row);
        if !rec.summary.is_empty() {
            head_col = head_col.child(
                text(&rec.summary)
                    .font(self.headline())
                    .color(self.look.text_strong)
                    .wrap()
                    .max_lines(self.preview_lines(SUMMARY_LINES)),
            );
        }

        row()
            .w_full()
            .min_w(0.0)
            .items_start()
            .gap(8.0)
            .child(head_col)
            .child(self.close_button(toast_id, colors))
    }

    fn dismiss_ctx(&self, toast_id: u32) -> DismissCtx {
        DismissCtx {
            hub: self.surface.hub.clone(),
            hover_pin: self.surface.hover_pin.clone(),
            toast_id,
            pause_on_hover: self.pause_on_hover,
        }
    }

    fn close_button(&self, toast_id: u32, colors: CardColors) -> El {
        let (look, panel_style) = (self.look, self.panel_style);
        let press_ctx = self.dismiss_ctx(toast_id);
        let key_ctx = press_ctx.clone();
        el().key(format!("toast-close-{toast_id}"))
            .role("button")
            .label("Dismiss notification")
            .focusable(true)
            .focus_ring(2.0, -2.0, colors.focus_ring)
            .size(CLOSE_SIZE, CLOSE_SIZE)
            .min_w(CLOSE_SIZE)
            .min_h(CLOSE_SIZE)
            .mt(4.0)
            .items_center()
            .justify_center()
            .radius(resolve_panel_radius(
                look.round(6.0),
                panel_style.corner_radius,
            ))
            .fill(colors.close_fill)
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed)
            .border(1.0, colors.close_border)
            .cursor(Cursor::Pointer)
            .on_press(move |host: &mut ComponentHost| {
                press_ctx.dismiss(host);
            })
            .on_key(
                move |host: &mut ComponentHost, ev: &KeyEvent, _tx: &mut Tx| {
                    key_ctx.handle_escape(host, ev)
                },
            )
            .child(icon_el(IconName::Close, CLOSE_ICON_SIZE, colors.close_icon))
    }

    fn content(&self, toast: &ActiveToast, extra: usize, colors: CardColors) -> El {
        let rec = &toast.record;
        let mut content_col = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(GAP)
            .child(self.top_row(toast, extra, colors));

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
            content_col = content_col.child(self.progress(rec.id, progress_val, colors.accent));
        }
        if let Some(actions) = self.actions(toast, colors) {
            content_col = content_col.child(actions);
        }
        content_col
    }

    fn progress(&self, toast_id: u32, progress_val: u8, accent_color: Color) -> El {
        let (look, panel_style) = (self.look, self.panel_style);
        let frac = (progress_val.clamp(0, 100) as f32) / 100.0;
        let bar_r = resolve_pill_radius(2.0, panel_style.corner_radius);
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

    fn actions(&self, toast: &ActiveToast, colors: CardColors) -> Option<El> {
        let mut visible = actions(toast).peekable();
        visible.peek()?;
        let mut actions_row = row().w_full().min_w(0.0).gap(ACTION_GAP).mt(2.0);
        for act in visible {
            actions_row = actions_row.child(self.action_button(toast.id(), act, colors));
        }
        Some(actions_row)
    }

    fn action_button(&self, toast_id: u32, act: &NotificationAction, colors: CardColors) -> El {
        let (look, panel_style) = (self.look, self.panel_style);
        let style = ActionColors::resolve(act, colors, look);
        let mut btn = row()
            .key(format!("toast-act-{toast_id}-{}", act.key))
            .role("button")
            .label(&act.label)
            .focusable(true)
            .focus_ring(2.0, -2.0, style.focus_ring)
            .px(ACTION_PAD_X)
            .py(ACTION_PAD_Y)
            .shrink()
            .min_w(ACTION_MIN_WIDTH)
            .min_h(ACTION_MIN_HEIGHT)
            .items_center()
            .justify_center()
            .gap(ACTION_ICON_GAP)
            .radius(resolve_panel_radius(
                look.round(6.0),
                panel_style.corner_radius,
            ))
            .fill(style.fill)
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed)
            .border(1.0, style.border)
            .cursor(Cursor::Pointer);
        if let Some(icon) = action_icon(act) {
            btn = btn.child(icon_el(icon, ACTION_ICON_SIZE, style.ink));
        }

        let press_ctx = self.dismiss_ctx(toast_id);
        let key_ctx = press_ctx.clone();
        let key_owned = act.key.clone();
        btn.on_press(move |host: &mut ComponentHost| {
            let target = press_ctx
                .hub
                .notifications()
                .invoke_action(toast_id, &key_owned, None);
            press_ctx.release_if_dismissed(target.as_ref());
            finish_invocation(host, &press_ctx.hub, target);
        })
        .on_key(
            move |host: &mut ComponentHost, ev: &KeyEvent, _tx: &mut Tx| {
                key_ctx.handle_escape(host, ev)
            },
        )
        .child(
            text(&act.label)
                .font(self.medium())
                .shrink()
                .min_w(0.0)
                .truncate()
                .color(style.ink),
        )
    }
}

#[derive(Clone)]
struct DismissCtx {
    hub: ServiceHub,
    hover_pin: ToastHoverPin,
    toast_id: u32,
    pause_on_hover: bool,
}

impl DismissCtx {
    fn release(&self) {
        if self.hover_pin.release(self.toast_id) && self.pause_on_hover {
            self.hub.notifications().resume_timers();
        }
    }

    fn release_if_dismissed(&self, target: Option<&InvokeTarget>) {
        if target.is_some_and(|t| t.dismissed_toast) {
            self.release();
        }
    }

    fn dismiss(&self, host: &mut ComponentHost) {
        let _ = self.hub.notifications().dismiss(self.toast_id);
        self.release();
        host.dispatch(ShellAction::RequestRedraw);
    }

    fn handle_escape(&self, host: &mut ComponentHost, ev: &KeyEvent) -> bool {
        if ev.key == Key::Escape {
            self.dismiss(host);
            return true;
        }
        false
    }
}

fn apply_card_border(
    card: El,
    look: &KylverLook,
    urgency: NotificationUrgency,
    border: Color,
) -> El {
    if let Some(dec) = look.active_panel_decoration() {
        if look.effects.panel_border
            && let Some(dec_border) = dec.border
        {
            return if urgency == NotificationUrgency::Critical {
                card.border(dec_border.max_width().max(1.0), border)
            } else {
                dec_border.apply_to(card)
            };
        }
        return card;
    }
    card.border(1.0, border)
}

fn finish_invocation(host: &mut ComponentHost, hub: &ServiceHub, target: Option<InvokeTarget>) {
    if let Some(target) = target {
        dispatch_notification_invocation(hub, &target, |action| host.dispatch(action));
    }
    host.dispatch(ShellAction::RequestRedraw);
}

fn urgency_accent(urgency: NotificationUrgency, look: &KylverLook) -> Color {
    match urgency {
        NotificationUrgency::Critical => look.text_danger,
        NotificationUrgency::Normal | NotificationUrgency::Low => look.accent,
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

    #[test]
    fn toast_controls_meet_wcag_contrast_on_dark_and_light_themes() {
        for preset in ["kylver", "kylver-light"] {
            let tokens = kylver_tokens::preset_by_name(preset).expect("preset");
            let look = KylverLook::from_tokens(&tokens);
            for urgency in [
                NotificationUrgency::Low,
                NotificationUrgency::Normal,
                NotificationUrgency::Critical,
            ] {
                let colors = CardColors::resolve(urgency, &look);
                let close_bg = composite_srgb_over(colors.close_fill, colors.card_bg);
                let badge_bg = composite_srgb_over(colors.badge_fill, colors.card_bg);
                assert!(
                    linear_contrast_ratio(colors.source, colors.card_bg) >= MIN_TEXT_CONTRAST,
                    "{preset} {urgency:?} source contrast"
                );
                assert!(
                    linear_contrast_ratio(colors.caption, colors.card_bg) >= MIN_TEXT_CONTRAST,
                    "{preset} {urgency:?} caption contrast"
                );
                assert!(
                    linear_contrast_ratio(colors.close_border, colors.card_bg)
                        >= MIN_NON_TEXT_CONTRAST
                        && linear_contrast_ratio(colors.close_border, close_bg)
                            >= MIN_NON_TEXT_CONTRAST,
                    "{preset} {urgency:?} close border contrast"
                );
                assert!(
                    linear_contrast_ratio(colors.close_icon, close_bg) >= MIN_NON_TEXT_CONTRAST,
                    "{preset} {urgency:?} close icon contrast"
                );
                assert!(
                    linear_contrast_ratio(colors.badge_icon, badge_bg) >= MIN_NON_TEXT_CONTRAST,
                    "{preset} {urgency:?} badge icon contrast"
                );
                if urgency == NotificationUrgency::Critical {
                    assert!(
                        linear_contrast_ratio(colors.border, colors.card_bg)
                            >= MIN_NON_TEXT_CONTRAST,
                        "{preset} critical card border contrast"
                    );
                }

                let act_fill = look.kit.alpha(look.accent, 0.16);
                let act_bg = composite_srgb_over(act_fill, colors.card_bg);
                let act_border = ensure_contrast(
                    look.border_accent,
                    &[colors.card_bg, act_bg],
                    MIN_NON_TEXT_CONTRAST,
                    &look,
                );
                let act_ink =
                    ensure_contrast(look.text_accent, &[act_bg], MIN_TEXT_CONTRAST, &look);
                assert!(
                    linear_contrast_ratio(act_border, colors.card_bg) >= MIN_NON_TEXT_CONTRAST
                        && linear_contrast_ratio(act_border, act_bg) >= MIN_NON_TEXT_CONTRAST,
                    "{preset} {urgency:?} mark read border contrast"
                );
                assert!(
                    linear_contrast_ratio(act_ink, act_bg) >= MIN_TEXT_CONTRAST,
                    "{preset} {urgency:?} mark read ink contrast"
                );
            }
        }
    }
}
