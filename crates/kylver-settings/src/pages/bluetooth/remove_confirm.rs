// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::BluetoothDevice;
use rune::{Color, Cursor, El, col, el, row, text};

use super::device_icon;
use crate::controls::{
    card_surface, composite_srgb_over, control_border, mono_font, readable_accent_ink,
    readable_body_ink, readable_danger_ink_for_fills, row_desc_font, scaled_font,
    small_medium_font,
};
use crate::state::SettingsState;

const CONFIRM_TINT_ALPHA: f32 = 0.16;
const DANGER_HOVER_ALPHA: f32 = 0.22;
const ACCENT_BAR_WIDTH: f32 = 3.0;
const BUTTON_HEIGHT: f32 = 32.0;

pub(super) struct ConfirmationPalette {
    pub(super) tint_fill: Color,
    pub(super) accent_bar: Color,
    pub(super) icon_ink: Color,
    pub(super) title_ink: Color,
    pub(super) body_ink: Color,
    pub(super) cancel_fill: Color,
    pub(super) cancel_border: Color,
    pub(super) cancel_ink: Color,
    pub(super) danger_fill: Color,
    pub(super) danger_hover: Color,
    pub(super) danger_border: Color,
    pub(super) danger_ink: Color,
}

pub(super) fn confirmation_palette(look: &KylverLook) -> ConfirmationPalette {
    let kit = &look.kit;
    let c = &kit.c;
    let base_bg = look.transparency.opaque(c.bg_base);
    let card_bg = card_surface(look);
    let tint_fill = kit.alpha(c.bg_accent, CONFIRM_TINT_ALPHA);
    let row_bg = composite_srgb_over(tint_fill, composite_srgb_over(card_bg, base_bg));

    let cancel_fill = base_bg;
    let cancel_bg = composite_srgb_over(cancel_fill, row_bg);
    let cancel_ink = readable_body_ink(look, cancel_bg, Color::TRANSPARENT, c.text_strong);

    let danger_fill = c.danger.bg;
    let danger_hover = kit.alpha(c.danger.border, DANGER_HOVER_ALPHA);
    let danger_bg = composite_srgb_over(danger_fill, row_bg);
    let danger_ink = readable_danger_ink_for_fills(
        look,
        danger_bg,
        &[Color::TRANSPARENT, danger_hover],
        c.danger.fg,
    );

    ConfirmationPalette {
        tint_fill,
        accent_bar: c.border_focus,
        icon_ink: readable_accent_ink(look, card_bg, tint_fill, c.icon_accent),
        title_ink: readable_body_ink(look, card_bg, tint_fill, c.text_strong),
        body_ink: readable_body_ink(look, card_bg, tint_fill, c.text_base),
        cancel_fill,
        cancel_border: control_border(look),
        cancel_ink,
        danger_fill,
        danger_hover,
        danger_border: c.danger.border,
        danger_ink,
    }
}

fn confirm_title_font(look: &KylverLook) -> rune::TextStyle {
    let base = look.kit.ty.ui;
    scaled_font(
        look,
        rune::TextStyle {
            size: base.size + 1.0,
            weight: 700.0,
            ..base
        },
    )
}

pub(super) fn repair_copy(icon: Option<&str>) -> &'static str {
    match icon.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("input-mouse") => "You\u{2019}ll need to pair this mouse again to use it.",
        Some("input-keyboard") => "You\u{2019}ll need to pair this keyboard again to use it.",
        Some("audio-headphones" | "audio-headset") => {
            "You\u{2019}ll need to pair these headphones again to use them."
        }
        _ => "You\u{2019}ll need to pair this device again to use it.",
    }
}

fn device_status_label(dev: &BluetoothDevice) -> &'static str {
    if dev.connected {
        "Connected"
    } else if dev.paired {
        "Paired"
    } else {
        "Trusted"
    }
}

#[derive(Clone, Copy)]
pub(super) struct ConfirmRowLayout {
    pub(super) compact: bool,
    pub(super) is_first: bool,
    pub(super) is_last: bool,
}

fn confirm_inner(key_suffix: &str, compact: bool, (icon_slot, copy, actions): (El, El, El)) -> El {
    let key = format!("bt-remove-confirm-inner-{key_suffix}");
    if compact {
        let content_row = row()
            .w_full()
            .min_w(0.0)
            .gap(14.0)
            .items_start()
            .child(icon_slot)
            .child(copy);
        col()
            .key(key)
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .child(content_row)
            .child(row().w_full().justify_end().child(actions))
    } else {
        row()
            .key(key)
            .w_full()
            .min_w(0.0)
            .flex_wrap()
            .gaps(12.0, 14.0)
            .items_center()
            .child(
                row()
                    .grow(1.0)
                    .shrink()
                    .min_w(220.0)
                    .gap(14.0)
                    .items_start()
                    .child(icon_slot)
                    .child(copy),
            )
            .child(actions)
    }
}

pub(super) fn remove_confirm_row(
    dev: &BluetoothDevice,
    look: &KylverLook,
    key_suffix: &str,
    layout: ConfirmRowLayout,
) -> El {
    let pal = confirmation_palette(look);
    let icon_slot = el()
        .key(format!("bt-paired-icon-{key_suffix}"))
        .size(24.0, 24.0)
        .center()
        .shrink()
        .child(look.icon_el(device_icon(dev.icon.as_deref()), 18.0, pal.icon_ink));
    let copy = confirm_copy(dev, look, &pal, key_suffix);
    let actions = confirm_actions(dev, look, &pal, key_suffix);
    let inner = confirm_inner(key_suffix, layout.compact, (icon_slot, copy, actions));
    let top_r = if layout.is_first {
        look.round(10.0)
    } else {
        0.0
    };
    let bot_r = if layout.is_last {
        look.round(10.0)
    } else {
        0.0
    };

    el().key(format!("bt-paired-row-{key_suffix}"))
        .w_full()
        .min_w(0.0)
        .pl(18.0)
        .pr(18.0)
        .py(14.0)
        .corners([top_r, top_r, bot_r, bot_r])
        .fill(pal.tint_fill)
        .border_sides([0.0, 0.0, 0.0, ACCENT_BAR_WIDTH], pal.accent_bar)
        .child(inner)
}

fn confirm_copy(
    dev: &BluetoothDevice,
    look: &KylverLook,
    pal: &ConfirmationPalette,
    key_suffix: &str,
) -> El {
    let mut meta_line = row()
        .key(format!("bt-remove-confirm-meta-{key_suffix}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .flex_wrap()
        .items_center()
        .child(
            text(dev.address.clone())
                .key(format!("bt-paired-mac-{key_suffix}"))
                .font(mono_font(look))
                .color(pal.body_ink),
        );
    if let Some(pct) = dev.battery_pct {
        meta_line = meta_line.child(
            text(format!("\u{00b7} {pct}%"))
                .font(mono_font(look))
                .color(pal.body_ink),
        );
    }
    meta_line = meta_line.child(
        text(format!("\u{00b7} {}", device_status_label(dev)))
            .font(mono_font(look))
            .color(pal.body_ink),
    );

    col()
        .key(format!("bt-remove-confirm-copy-{key_suffix}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(4.0)
        .child(
            text(format!("Remove {}?", dev.display_name()))
                .key(format!("bt-remove-confirm-title-{key_suffix}"))
                .font(confirm_title_font(look))
                .color(pal.title_ink)
                .wrap(),
        )
        .child(meta_line)
        .child(
            el().pt(6.0).child(
                text(repair_copy(dev.icon.as_deref()))
                    .key(format!("bt-remove-confirm-desc-{key_suffix}"))
                    .font(row_desc_font(look))
                    .color(pal.body_ink)
                    .wrap(),
            ),
        )
}

fn cancel_button(look: &KylverLook, pal: &ConfirmationPalette, key_suffix: &str) -> El {
    let c = &look.kit.c;
    row()
        .key(format!("bt-remove-cancel-{key_suffix}"))
        .role("button")
        .label("Cancel")
        .min_h(BUTTON_HEIGHT)
        .px(12.0)
        .py(6.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(pal.cancel_fill)
        .border(1.0, pal.cancel_border)
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(|s: &mut SettingsState, tx: &mut rune::Tx| {
            s.cancel_bluetooth_remove();
            s.flush_pending_focus(tx);
        })
        .child(
            text("Cancel")
                .font(small_medium_font(look))
                .color(pal.cancel_ink)
                .a11y_hidden(),
        )
}

fn remove_button(
    dev: &BluetoothDevice,
    look: &KylverLook,
    pal: &ConfirmationPalette,
    key_suffix: &str,
) -> El {
    let c = &look.kit.c;
    let path_remove = dev.path.clone();
    let addr_remove = dev.address.clone();
    row()
        .key(format!("bt-remove-confirm-{key_suffix}"))
        .role("button")
        .label(format!("Remove {} ({})", dev.display_name(), dev.address))
        .min_h(BUTTON_HEIGHT)
        .px(12.0)
        .py(6.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(pal.danger_fill)
        .border(1.0, pal.danger_border)
        .hover(pal.danger_hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            s.bluetooth_remove_device(&path_remove, &addr_remove);
        })
        .child(look.icon_el(IconName::Trash, 14.0, pal.danger_ink))
        .child(
            text("Remove")
                .font(small_medium_font(look))
                .color(pal.danger_ink)
                .a11y_hidden(),
        )
}

fn confirm_actions(
    dev: &BluetoothDevice,
    look: &KylverLook,
    pal: &ConfirmationPalette,
    key_suffix: &str,
) -> El {
    row()
        .key(format!("bt-remove-confirm-bar-{key_suffix}"))
        .role("group")
        .label(format!(
            "Confirm removal of {} ({})",
            dev.display_name(),
            dev.address
        ))
        .gap(8.0)
        .flex_wrap()
        .items_center()
        .child(cancel_button(look, pal, key_suffix))
        .child(remove_button(dev, look, pal, key_suffix))
}

#[cfg(test)]
mod tests;
