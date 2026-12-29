// SPDX-License-Identifier: MIT

use kylver_kit::icons::IconName;
use kylver_kit::look::KylverLook;
use rune::{Color, Cursor, El, Tx, row};

use super::radius_px;
use crate::start_menu::state::{QUERY_FIELD_KEY, StartMenuState};

pub(super) struct PinActionButton<'a> {
    pub(super) key: String,
    pub(super) item_id: &'a str,
    pub(super) label: &'a str,
    pub(super) pinned: bool,
    pub(super) selected: bool,
}

pub(super) fn attach_pin_a11y_action(row_el: El, item_id: &str, label: &str, pinned: bool) -> El {
    let id = item_id.to_owned();
    let item_label = label.to_owned();
    if pinned {
        row_el.a11y_action(
            "unpin",
            format!("Unpin {item_label} from Start"),
            move |s: &mut StartMenuState, tx: &mut Tx| {
                s.unpin_item_with_feedback(&id, &item_label);
                tx.focus(QUERY_FIELD_KEY, true);
            },
        )
    } else {
        row_el.a11y_action(
            "pin",
            format!("Pin {item_label} to Start"),
            move |s: &mut StartMenuState, tx: &mut Tx| {
                s.pin_item_with_feedback(&id, &item_label);
                tx.focus(QUERY_FIELD_KEY, true);
            },
        )
    }
}

pub(super) fn attach_hide_a11y_action(row_el: El, item_id: &str, label: &str) -> El {
    let id = item_id.to_owned();
    let item_label = label.to_owned();
    row_el.a11y_action(
        "hide",
        format!("Hide {item_label} from launcher"),
        move |s: &mut StartMenuState, tx: &mut Tx| {
            s.hide_item_with_feedback(&id, Some(tx));
        },
    )
}

pub(super) fn inline_pin_button(look: &KylverLook, spec: PinActionButton<'_>) -> El {
    let kit = &look.kit;
    let id = spec.item_id.to_owned();
    let label = spec.label.to_owned();
    let pinned = spec.pinned;
    let (icon, a11y_label, hover_fill, icon_color) = if pinned {
        (
            IconName::PinOff,
            format!("Unpin {label} from Start"),
            kit.alpha(kit.c.danger.fg, if kit.dark { 0.22 } else { 0.16 }),
            kit.c.danger.icon,
        )
    } else {
        (
            IconName::Pin,
            format!("Pin {label} to Start"),
            kit.alpha(look.accent, 0.18),
            kit.c.icon_accent,
        )
    };
    let mut btn = row()
        .key(spec.key)
        .role("button")
        .label(a11y_label.clone())
        .help(a11y_label)
        .w(24.0)
        .h(24.0)
        .shrink()
        .center()
        .radius(radius_px(look, 4.0))
        .fill(Color::TRANSPARENT)
        .hover_fill(hover_fill)
        .press_fill(kit.c.pressed)
        .focus_fill(hover_fill)
        .focus_border(kit.c.border_focus)
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .child(look.icon_el(icon, 13.0, icon_color))
        .on_press(move |s: &mut StartMenuState, tx: &mut Tx| {
            if pinned {
                s.unpin_item_with_feedback(&id, &label);
            } else {
                s.pin_item_with_feedback(&id, &label);
            }
            tx.focus(QUERY_FIELD_KEY, true);
        });
    if !spec.selected {
        btn = btn.group_opacity(0.0, 1.0);
    }
    btn
}
