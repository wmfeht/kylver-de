// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::NotificationAnchor;
use kylver_services::notifications::{
    MAX_NOTIFICATION_WIDTH, MIN_NOTIFICATION_WIDTH, TEST_NOTIFICATION_ACTION_LABEL,
    TEST_NOTIFICATION_APP_NAME, TEST_NOTIFICATION_BODY_PLAIN, TEST_NOTIFICATION_SUMMARY,
};
use rune::{Color, El, TextStyle, col, el, row, spacer, text};

use crate::controls::{
    card_surface, panel_border, readable_accent_ink, readable_body_ink, scaled_font,
    small_medium_font,
};
use crate::state::SettingsState;

const STAGE_HEIGHT: f32 = 172.0;
const STAGE_PADDING: f32 = 12.0;
pub(super) const PREVIEW_WIDTH_SCALE: f32 = 0.74;

pub(super) fn preview_card_width(width_px: u32) -> f32 {
    let clamped = width_px.clamp(MIN_NOTIFICATION_WIDTH, MAX_NOTIFICATION_WIDTH);
    (clamped as f32 * PREVIEW_WIDTH_SCALE).round()
}

pub(super) fn toast_preview_card(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let stage = col()
        .key("notifications-toast-preview-stage")
        .label("Notification toast preview stage")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(STAGE_HEIGHT)
        .padding(STAGE_PADDING)
        .child(preview_card(look, cfg.width));

    let anchored = match cfg.anchor {
        NotificationAnchor::TopLeft => stage.items_start().justify_start(),
        NotificationAnchor::TopCenter => stage.items_center().justify_start(),
        NotificationAnchor::TopRight => stage.items_end().justify_start(),
        NotificationAnchor::BottomLeft => stage.items_start().justify_end(),
        NotificationAnchor::BottomCenter => stage.items_center().justify_end(),
        NotificationAnchor::BottomRight => stage.items_end().justify_end(),
    };

    col()
        .key("notifications-toast-preview")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .child(anchored)
}

fn preview_card(look: &KylverLook, width_px: u32) -> El {
    let width = preview_card_width(width_px);
    let card_fill = look.transparency.panel_fill(look.bg_overlay);
    let border_color = look
        .transparency
        .frosted_border(look.kit.alpha(look.border_base, 0.75));
    let radius = look.panel_corner_radius(look.round(10.0));
    let active_decoration = look.active_panel_decoration();

    let mut card = col()
        .key("notifications-toast-preview-card")
        .label(TEST_NOTIFICATION_SUMMARY)
        .w(width)
        .max_w_full()
        .padding(14.0)
        .gap(8.0)
        .radius(radius)
        .fill(card_fill)
        .child(preview_content(look, card_fill));

    if let Some(dec) = active_decoration {
        if look.effects.panel_border
            && let Some(border) = dec.border
        {
            card = border.apply_to(card);
        }
    } else {
        card = card.border(1.0, border_color);
    }

    look.apply_panel_effects(card)
}

fn preview_content(look: &KylverLook, card_fill: Color) -> El {
    let c = &look.kit.c;
    let headline_font = scaled_font(look, TextStyle::new(12.5, 600.0));
    let small_font = scaled_font(look, look.kit.ty.small);
    let meta_font = small_medium_font(look);
    let backdrop = card_surface(look);
    let strong_ink = readable_body_ink(look, backdrop, card_fill, c.text_strong);
    let body_ink = readable_body_ink(look, backdrop, card_fill, c.text_base);
    let meta_ink = readable_body_ink(look, backdrop, card_fill, c.text_muted);
    let icon_ink = readable_accent_ink(look, backdrop, card_fill, c.text_muted);

    col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .items_center()
                .child(look.icon_el(IconName::Bell, 13.0, icon_ink))
                .child(
                    text(TEST_NOTIFICATION_APP_NAME)
                        .font(meta_font)
                        .color(meta_ink)
                        .truncate(),
                )
                .child(spacer())
                .child(look.icon_el(IconName::Close, 12.0, icon_ink)),
        )
        .child(
            text(TEST_NOTIFICATION_SUMMARY)
                .font(headline_font)
                .color(strong_ink)
                .pt(4.0)
                .wrap()
                .max_lines(2),
        )
        .child(
            text(TEST_NOTIFICATION_BODY_PLAIN)
                .font(small_font)
                .color(body_ink)
                .wrap()
                .max_lines(2),
        )
        .child(
            row().pt(6.0).child(
                el().px(10.0)
                    .py(4.0)
                    .radius(look.panel_corner_radius(look.round(6.0)))
                    .fill(look.fill.muted)
                    .border(1.0, panel_border(look))
                    .child(text(TEST_NOTIFICATION_ACTION_LABEL).font(meta_font).color(
                        readable_body_ink(look, card_fill, look.fill.muted, c.text_strong),
                    )),
            ),
        )
}
