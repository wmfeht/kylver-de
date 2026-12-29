// SPDX-License-Identifier: MIT

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_shell_core::{ComponentHost, ShellAction, SurfaceContext};
use rune::{El, col, el, row};
use serde_json::json;

use crate::clipboard_modal::CLIPBOARD_MODAL_ID;

#[must_use]
pub fn clipboard_bar_widget(
    _ctx: &SurfaceContext,
    look: &KylverLook,
    vertical: bool,
    modal_open: bool,
) -> El {
    let icon_color = if modal_open {
        look.text_accent
    } else {
        look.text_base
    };
    let icon = el().key("clipboard-bar-icon").center().child(icon_el(
        IconName::Clipboard,
        14.0,
        icon_color,
    ));

    let base = if vertical {
        col().px(4.0).py(6.0)
    } else {
        row().px(6.0).py(3.0)
    };
    let mut widget = base
        .key("clipboard-bar-widget")
        .role("button")
        .label("Clipboard History")
        .items_center()
        .justify_center()
        .radius(look.round(6.0))
        .hover_fill(look.kit.c.hover)
        .on_press(|host: &mut ComponentHost| {
            host.dispatch(ShellAction::open_modal_with_args(
                CLIPBOARD_MODAL_ID,
                json!({}),
            ));
        })
        .child(icon);
    if modal_open {
        widget = widget.fill(look.kit.alpha(look.accent, 0.16));
    }
    widget
}
