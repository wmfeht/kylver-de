// SPDX-License-Identifier: MIT

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_shell_core::{ComponentHost, ShellAction, SurfaceContext};
use rune::{Color, El, col, el, row};
use serde_json::json;

use crate::picker_common::themed_color;
use crate::theme_picker::THEME_PICKER_MODAL_ID;

fn render_swatch_pill(bg_hex: &str, is_light: bool, look: &KylverLook) -> El {
    let bg_color = themed_color(Some(bg_hex), look.bg_base);
    let border_color = if is_light {
        Color::srgba_u8(0, 0, 0, 0x33)
    } else {
        Color::srgba_u8(0xff, 0xff, 0xff, 0x33)
    };
    row()
        .key("theme-picker-bar-swatch")
        .items_center()
        .justify_center()
        .gap(2.0)
        .px(3.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg_color)
        .border(1.0, border_color)
        .child(
            el().key("theme-picker-bar-swatch-accent")
                .size(6.0, 6.0)
                .radius(999.0)
                .fill(look.accent),
        )
        .child(
            el().key("theme-picker-bar-swatch-fg")
                .size(6.0, 6.0)
                .radius(999.0)
                .fill(look.text_strong),
        )
}

#[must_use]
pub fn theme_picker_bar_widget(
    ctx: &SurfaceContext,
    look: &KylverLook,
    vertical: bool,
    modal_open: bool,
) -> El {
    let tokens = &ctx.snapshot.theme.tokens;
    let icon_color = if modal_open {
        look.text_accent
    } else {
        look.text_base
    };
    let icon = el().key("theme-picker-bar-icon").center().child(icon_el(
        IconName::Palette,
        14.0,
        icon_color,
    ));
    let swatch_pill = render_swatch_pill(&tokens.surface.base.to_hex_rgb(), tokens.is_light, look);

    let base = if vertical {
        col().gap(3.0).px(4.0).py(4.0)
    } else {
        row().gap(5.0).px(7.0).py(3.0)
    };
    let mut widget = base
        .key("theme-picker-bar-widget")
        .label(format!("Theme Picker \u{2014} {}", tokens.name))
        .items_center()
        .justify_center()
        .radius(look.round(6.0))
        .hover_fill(look.kit.c.hover)
        .on_press(|host: &mut ComponentHost| {
            host.dispatch(ShellAction::open_modal_with_args(
                THEME_PICKER_MODAL_ID,
                json!({}),
            ));
        })
        .child(icon)
        .child(swatch_pill);
    if modal_open {
        widget = widget.fill(look.kit.alpha(look.accent, 0.16));
    }
    widget
}
