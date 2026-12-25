// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::NotificationAnchor;
use kylver_services::notifications::{
    MAX_NOTIFICATION_WIDTH, MIN_NOTIFICATION_WIDTH, TEST_NOTIFICATION_ACTION_LABEL,
    TEST_NOTIFICATION_APP_NAME, TEST_NOTIFICATION_BODY_PLAIN, TEST_NOTIFICATION_SUMMARY,
};
use rune::{El, TextStyle, col, el, row, spacer, text};

use crate::controls::{
    BadgeTone, badge_pill, panel_border, row_desc_font, row_title_font, scaled_font,
    small_medium_font,
};
use crate::state::SettingsState;

use super::anchor_label;

const STAGE_HEIGHT: f32 = 172.0;
const STAGE_PADDING: f32 = 12.0;
pub(super) const PREVIEW_WIDTH_SCALE: f32 = 0.62;

pub(super) fn preview_card_width(width_px: u32) -> f32 {
    let clamped = width_px.clamp(MIN_NOTIFICATION_WIDTH, MAX_NOTIFICATION_WIDTH);
    (clamped as f32 * PREVIEW_WIDTH_SCALE).round()
}

pub(super) fn toast_preview_row(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let c = &look.kit.c;
    let badge_text = format!("{} \u{00B7} {} px", anchor_label(cfg.anchor), cfg.width);

    col()
        .key("notifications-toast-preview")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .gap(12.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(12.0)
                .items_center()
                .child(
                    col()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("Toast preview")
                                .font(row_title_font(look))
                                .color(c.text_strong),
                        )
                        .child(
                            text("Local appearance preview \u{2014} unaffected by DND, fullscreen quiet, or mute rules.")
                                .font(row_desc_font(look))
                                .color(c.text_muted)
                                .wrap(),
                        ),
                )
                .child(badge_pill(look, badge_text, BadgeTone::Muted)),
        )
        .child(preview_stage(look, cfg.anchor, cfg.width))
}

fn preview_stage(look: &KylverLook, anchor: NotificationAnchor, width_px: u32) -> El {
    let stage = col()
        .key("notifications-toast-preview-stage")
        .label("Notification toast preview stage")
        .w_full()
        .min_w(0.0)
        .h(STAGE_HEIGHT)
        .padding(STAGE_PADDING)
        .radius(look.round(8.0))
        .fill(look.kit.c.bg_base)
        .border(1.0, panel_border(look))
        .child(preview_card(look, width_px));

    match anchor {
        NotificationAnchor::TopLeft => stage.items_start().justify_start(),
        NotificationAnchor::TopCenter => stage.items_center().justify_start(),
        NotificationAnchor::TopRight => stage.items_end().justify_start(),
        NotificationAnchor::BottomLeft => stage.items_start().justify_end(),
        NotificationAnchor::BottomCenter => stage.items_center().justify_end(),
        NotificationAnchor::BottomRight => stage.items_end().justify_end(),
    }
}

fn preview_card(look: &KylverLook, width_px: u32) -> El {
    let width = preview_card_width(width_px);
    let card_fill = look.transparency.panel_fill(look.bg_overlay);
    let border_color = look
        .transparency
        .frosted_border(look.kit.alpha(look.border_base, 0.75));
    let radius = look.panel_corner_radius(look.round(10.0));
    let active_decoration = look.active_panel_decoration();

    let mut card = row()
        .key("notifications-toast-preview-card")
        .label(TEST_NOTIFICATION_SUMMARY)
        .w(width)
        .padding(10.0)
        .gap(8.0)
        .items_start()
        .radius(radius)
        .fill(card_fill)
        .child(el().w(3.0).h(26.0).radius(1.5).fill(look.accent))
        .child(
            el().size(26.0, 26.0)
                .radius(look.round(7.0))
                .fill(look.fill.muted)
                .center()
                .child(look.icon_el(IconName::Bell, 13.0, look.accent)),
        )
        .child(preview_content(look));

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

fn preview_content(look: &KylverLook) -> El {
    let headline_font = scaled_font(look, TextStyle::new(11.5, 600.0));
    let small_font = scaled_font(look, look.kit.ty.small);
    let meta_font = small_medium_font(look);

    col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .child(
                    text(TEST_NOTIFICATION_APP_NAME)
                        .font(meta_font)
                        .color(look.text_muted)
                        .truncate(),
                )
                .child(spacer())
                .child(look.icon_el(IconName::Close, 10.0, look.text_muted)),
        )
        .child(
            text(TEST_NOTIFICATION_SUMMARY)
                .font(headline_font)
                .color(look.text_strong)
                .wrap()
                .max_lines(2),
        )
        .child(
            text(TEST_NOTIFICATION_BODY_PLAIN)
                .font(small_font)
                .color(look.text_base)
                .wrap()
                .max_lines(2),
        )
        .child(
            row().pt(2.0).child(
                el().px(8.0)
                    .py(2.0)
                    .radius(look.panel_corner_radius(look.round(6.0)))
                    .fill(look.fill.muted)
                    .border(1.0, look.border_subtle)
                    .child(
                        text(TEST_NOTIFICATION_ACTION_LABEL)
                            .font(meta_font)
                            .color(look.text_strong),
                    ),
            ),
        )
}
