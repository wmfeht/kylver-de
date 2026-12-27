// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, col, row, text};

use super::search::MUTED_APPS_META;
use crate::controls::{
    action_button, card_surface, group_card, readable_accent_ink, readable_body_ink, row_desc_font,
    row_title_font, small_medium_font,
};
use crate::search::SearchQuery;
use crate::state::SettingsState;

pub(super) fn muted_apps_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let cfg = &state.shell_config.notifications;
    let static_match = MUTED_APPS_META.matches(query);
    let mut seen_lower = HashSet::new();
    let deduped_apps: Vec<String> = cfg
        .muted_apps
        .iter()
        .map(|app| app.trim())
        .filter(|app| !app.is_empty())
        .filter(|app| seen_lower.insert(app.to_ascii_lowercase()))
        .map(str::to_owned)
        .collect();
    let matching_apps: Vec<&String> = deduped_apps
        .iter()
        .filter(|app| static_match || query.matches_text(app))
        .collect();

    if !static_match && matching_apps.is_empty() {
        return None;
    }

    if deduped_apps.is_empty() {
        return group_card(look, vec![Some(muted_empty_row(look))]);
    }

    let rows = matching_apps
        .into_iter()
        .map(|app| Some(muted_app_row(look, app)))
        .collect();
    group_card(look, rows)
}

fn muted_empty_row(look: &KylverLook) -> El {
    let c = &look.kit.c;
    let surface = card_surface(look);
    let icon_ink = readable_accent_ink(look, surface, Color::TRANSPARENT, c.text_muted);
    let title_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_strong);
    let desc_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_muted);

    let leading = row()
        .grow(1.0)
        .shrink()
        .min_w(220.0)
        .gap(12.0)
        .items_center()
        .child(look.icon_el(IconName::BellOff, 16.0, icon_ink))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("No muted apps")
                        .font(row_title_font(look))
                        .color(title_ink),
                )
                .child(
                    text("Mute an app from its notification or in Notification Center.")
                        .font(row_desc_font(look))
                        .color(desc_ink)
                        .wrap(),
                ),
        );

    row()
        .key("notifications-muted-empty")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .flex_wrap()
        .gaps(10.0, look.space.lg)
        .items_center()
        .child(leading)
        .child(open_center_button(look, surface))
}

fn open_center_button(look: &KylverLook, surface: Color) -> El {
    let c = &look.kit.c;
    let ink = readable_body_ink(look, surface, look.fill.muted, c.text_base);
    let icon_ink = readable_accent_ink(look, surface, look.fill.muted, c.text_muted);
    row()
        .key("notifications-open-center")
        .role("button")
        .label("Notification Center")
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, c.border_base)
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(|s: &mut SettingsState| s.open_extension_settings("kylver.notifications"))
        .child(
            text("Notification Center")
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
        .child(look.icon_el(IconName::ArrowRight, 13.0, icon_ink))
}

fn muted_app_row(look: &KylverLook, app: &str) -> El {
    let c = &look.kit.c;
    let surface = card_surface(look);
    let icon_ink = readable_accent_ink(look, surface, Color::TRANSPARENT, c.text_muted);
    let title_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_strong);
    let desc_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_muted);
    let app_lower = app.to_ascii_lowercase();
    let app_name = app.to_owned();

    let leading = row()
        .grow(1.0)
        .shrink()
        .min_w(200.0)
        .gap(12.0)
        .items_center()
        .child(look.icon_el(IconName::BellOff, 16.0, icon_ink))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(app_name.clone())
                        .font(row_title_font(look))
                        .color(title_ink)
                        .truncate(),
                )
                .child(
                    text("App notifications are muted.")
                        .font(row_desc_font(look))
                        .color(desc_ink)
                        .wrap(),
                ),
        );

    let unmute_label = format!("Unmute {app_name}");
    let btn = action_button(
        look,
        format!("notifications-unmute-{app_lower}"),
        unmute_label,
        Some(IconName::Bell),
        false,
        false,
        move |s, _| s.remove_muted_notification_app(&app_name),
    );

    row()
        .key(format!("notifications-muted-row-{app_lower}"))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .flex_wrap()
        .gaps(10.0, look.space.lg)
        .items_center()
        .child(leading)
        .child(btn)
}
