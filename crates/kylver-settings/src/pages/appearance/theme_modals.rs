// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{
    Color, Cursor, El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, row, text, text_input,
};

use crate::controls::{
    action_button, body_font, control_border, mix_srgb, page_title_font, panel_border,
    readable_body_ink, row_desc_font, row_title_font, scaled_font,
};
use crate::state::{CloneThemeModalState, ResetStockModalState, SettingsState};

struct ModalShellSpec {
    overlay_key: &'static str,
    dialog_key: &'static str,
    role: &'static str,
    title: String,
    gap: f32,
}

fn opaque_modal_surface(look: &KylverLook) -> Color {
    Color {
        a: 1.0,
        ..look.transparency.opaque(look.bg_elevated)
    }
}

fn modal_inks(look: &KylverLook) -> (Color, Color, Color) {
    let c = &look.kit.c;
    let surface_bg = opaque_modal_surface(look);
    let body_ink = readable_body_ink(look, c.bg_base, surface_bg, c.text_strong);
    let secondary_ink = readable_body_ink(look, c.bg_base, surface_bg, c.text_base);
    (surface_bg, body_ink, secondary_ink)
}

fn modal_header(look: &KylverLook, title: String, ink: Color, close_btn: El) -> El {
    let title_font = scaled_font(
        look,
        TextStyle {
            size: 19.0,
            weight: 700.0,
            ..page_title_font(look)
        },
    );
    row()
        .w_full()
        .items_center()
        .gap(12.0)
        .child(text(title).font(title_font).color(ink).grow(1.0))
        .child(close_btn)
}

fn wrap_modal_overlay(
    look: &KylverLook,
    spec: ModalShellSpec,
    children: Vec<El>,
    on_dismiss: impl Fn(&mut SettingsState, &mut Tx) + Copy + 'static,
) -> El {
    let kit = &look.kit;
    let dialog = col()
        .key(spec.dialog_key)
        .role(spec.role)
        .label(spec.title)
        .w_full()
        .max_w(560.0)
        .padding(24.0)
        .gap(spec.gap)
        .radius(look.round(12.0))
        .fill(opaque_modal_surface(look))
        .border(1.0, control_border(look))
        .modal_tx(false, move |s: &mut SettingsState, tx: &mut Tx| {
            on_dismiss(s, tx)
        })
        .on_key(move |s: &mut SettingsState, ev, tx| {
            if ev.key == Key::Escape {
                on_dismiss(s, tx);
                return true;
            }
            false
        })
        .children(children);

    el().key(spec.overlay_key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .padding(24.0)
        .fill(look.fill.panel_scrim)
        .child(kit.elevate(dialog, &kit.elevation.overlay))
}

fn modal_actions_bar(look: &KylverLook, cancel_btn: El, primary_btn: El) -> El {
    row()
        .w_full()
        .pt(16.0)
        .gap(12.0)
        .justify_end()
        .items_center()
        .border_sides([1.0, 0.0, 0.0, 0.0], panel_border(look))
        .child(cancel_btn)
        .child(primary_btn)
}

#[must_use]
pub fn reset_stock_modal(look: &KylverLook, modal: &ResetStockModalState) -> El {
    let c = &look.kit.c;
    let (_, body_ink, secondary_ink) = modal_inks(look);
    let title = format!("Reset {} to stock?", modal.name);
    let header = modal_header(
        look,
        title.clone(),
        body_ink,
        modal_close_button(look, "theme-reset-close", "Close reset dialog", |s, tx| {
            s.cancel_reset_stock_modal(tx)
        }),
    );
    let body_primary = format!(
        "This will permanently delete your {} theme configuration, including your window styles, wallpaper settings and bundled wallpaper copies.",
        modal.name
    );
    let body_secondary = "The stock theme will take its place. Your original images, other themes and independent clones will stay intact.";
    let cancel_btn = action_button(
        look,
        "theme-reset-cancel".to_owned(),
        "Cancel",
        None,
        false,
        false,
        |s, tx| s.cancel_reset_stock_modal(tx),
    )
    .min_h(36.0)
    .focus_ring(2.0, 2.0, c.border_focus);

    let mut children = vec![
        header,
        text(body_primary)
            .font(body_font(look))
            .color(body_ink)
            .wrap(),
        text(body_secondary)
            .font(body_font(look))
            .color(secondary_ink)
            .wrap(),
    ];
    if let Some(ref err) = modal.error {
        children.push(
            text(err.clone())
                .font(row_desc_font(look))
                .color(look.text_danger)
                .wrap(),
        );
    }
    children.push(modal_actions_bar(
        look,
        cancel_btn,
        reset_destructive_button(look, modal.error.is_some()),
    ));

    wrap_modal_overlay(
        look,
        ModalShellSpec {
            overlay_key: "theme-reset-modal-overlay",
            dialog_key: "theme-reset-dialog",
            role: "alertdialog",
            title,
            gap: 14.0,
        },
        children,
        |s, tx| s.cancel_reset_stock_modal(tx),
    )
}

struct ModalConfirmBtnSpec {
    key: &'static str,
    label: &'static str,
    px: f32,
    border_width: f32,
    fill: Color,
    border: Color,
    ink: Color,
    hover: Color,
    press: Color,
    disabled: bool,
}

fn styled_modal_confirm_button(
    look: &KylverLook,
    spec: ModalConfirmBtnSpec,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let (fill, border, ink) = if spec.disabled {
        (c.surface_disabled, c.border_disabled, c.text_muted)
    } else {
        (spec.fill, spec.border, spec.ink)
    };
    let mut btn = el()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .min_h(36.0)
        .px(spec.px)
        .py(8.0)
        .center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(spec.border_width, border)
        .focusable(!spec.disabled)
        .disabled(spec.disabled)
        .focus_ring(2.0, 2.0, c.border_focus)
        .child(
            text(spec.label)
                .font(row_title_font(look))
                .color(ink)
                .a11y_hidden(),
        );
    if !spec.disabled {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover(spec.hover)
            .press(spec.press)
            .press_on_return()
            .on_press(on_press);
    }
    btn
}

fn reset_destructive_button(look: &KylverLook, disabled: bool) -> El {
    let c = &look.kit.c;
    let danger = look.text_danger;
    let base = opaque_modal_surface(look);
    let fill = mix_srgb(base, danger, 0.20);
    styled_modal_confirm_button(
        look,
        ModalConfirmBtnSpec {
            key: "theme-reset-confirm",
            label: "Delete changes and reset",
            px: 16.0,
            border_width: 1.5,
            fill,
            border: mix_srgb(base, danger, 0.72),
            ink: readable_body_ink(look, base, fill, c.text_strong),
            hover: mix_srgb(base, danger, 0.30),
            press: mix_srgb(base, danger, 0.38),
            disabled,
        },
        |s, tx| s.confirm_reset_stock_modal(tx),
    )
}

#[must_use]
pub fn clone_theme_modal(
    state: &SettingsState,
    look: &KylverLook,
    modal: &CloneThemeModalState,
) -> El {
    let (_, body_ink, secondary_ink) = modal_inks(look);
    let title = format!("Clone {}", modal.source_name);
    let header = modal_header(
        look,
        title.clone(),
        body_ink,
        modal_close_button(look, "theme-clone-close", "Close clone dialog", |s, tx| {
            s.cancel_clone_theme_modal(tx)
        }),
    );
    let desc = clone_modal_description(modal);
    let can_submit = modal.can_submit();
    let primary_label = if modal.is_retry() {
        "Retry"
    } else {
        "Clone and use"
    };
    let cancel_btn = action_button(
        look,
        "theme-clone-cancel".to_owned(),
        "Cancel",
        None,
        false,
        false,
        |s, tx| s.cancel_clone_theme_modal(tx),
    )
    .min_h(36.0);

    let children = vec![
        header,
        text(desc).font(body_font(look)).color(secondary_ink).wrap(),
        clone_name_field_section(state, look, modal),
        modal_actions_bar(
            look,
            cancel_btn,
            clone_primary_button(look, primary_label, !can_submit),
        ),
    ];

    wrap_modal_overlay(
        look,
        ModalShellSpec {
            overlay_key: "theme-clone-modal-overlay",
            dialog_key: "theme-clone-dialog",
            role: "dialog",
            title,
            gap: 16.0,
        },
        children,
        |s, tx| s.cancel_clone_theme_modal(tx),
    )
}

fn clone_modal_description(modal: &CloneThemeModalState) -> String {
    if modal.source_is_modified {
        format!(
            "Copy your modified settings, all bundled wallpapers and per-display choices. Resetting {} later won't affect this copy.",
            modal.source_name
        )
    } else {
        "Save an independent copy in your configuration, including all theme settings, bundled wallpapers and per-display choices."
            .to_owned()
    }
}

fn clone_name_field_section(
    state: &SettingsState,
    look: &KylverLook,
    modal: &CloneThemeModalState,
) -> El {
    let (_, body_ink, secondary_ink) = modal_inks(look);
    let c = &look.kit.c;
    let fallback_edit = TextEdit::new(&modal.name_draft);
    let name_edit = state
        .draft_edits
        .get("theme-clone-name")
        .unwrap_or(&fallback_edit);
    let name_field = clone_name_text_input(look, name_edit, body_ink);
    let input_bg = Color {
        a: 1.0,
        ..look.transparency.opaque(c.bg_base)
    };
    let err_msg = modal.display_error();
    let border_col = if err_msg.is_some() {
        look.text_danger
    } else if name_edit.focused {
        c.border_focus
    } else {
        control_border(look)
    };
    let input = row()
        .w_full()
        .min_h(44.0)
        .px(14.0)
        .py(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(input_bg)
        .border(2.0, border_col)
        .child(name_field);
    let helper_or_err = match err_msg {
        Some(err) => text(err.to_owned())
            .font(row_desc_font(look))
            .color(look.text_danger)
            .wrap(),
        None => text(format!(
            "The new theme will become active. {} will stay unchanged.",
            modal.source_name
        ))
        .font(row_desc_font(look))
        .color(secondary_ink)
        .wrap(),
    };

    col()
        .w_full()
        .gap(8.0)
        .child(
            text("New theme name")
                .font(row_title_font(look))
                .color(body_ink),
        )
        .child(input)
        .child(helper_or_err)
}

fn clone_name_text_input(look: &KylverLook, name_edit: &TextEdit, body_ink: Color) -> El {
    let c = &look.kit.c;
    text_input(name_edit, body_font(look))
        .single_line()
        .key("theme-clone-name")
        .label("New theme name")
        .placeholder("My Theme", c.text_weak)
        .color(body_ink)
        .caret(c.text_accent, look.kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut SettingsState| {
            s.draft_edits
                .entry("theme-clone-name".to_owned())
                .or_insert_with(|| TextEdit::new(""))
        })
        .on_input_change(|s: &mut SettingsState, _tx: &mut Tx| {
            if let Some(raw) = s
                .draft_edits
                .get("theme-clone-name")
                .map(|e| e.text.clone())
            {
                s.update_clone_theme_name(raw);
            }
        })
        .on_input_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Enter {
                s.confirm_clone_theme_modal(tx);
                return true;
            }
            if ev.key == Key::Escape {
                s.cancel_clone_theme_modal(tx);
                return true;
            }
            false
        })
}

fn clone_primary_button(look: &KylverLook, label: &'static str, disabled: bool) -> El {
    let c = &look.kit.c;
    let accent = Color {
        a: 1.0,
        ..c.bg_accent
    };
    styled_modal_confirm_button(
        look,
        ModalConfirmBtnSpec {
            key: "theme-clone-confirm",
            label,
            px: 18.0,
            border_width: 1.0,
            fill: accent,
            border: accent,
            ink: readable_body_ink(look, c.bg_base, accent, c.bg_base),
            hover: look.kit.alpha(c.bg_accent, 0.88),
            press: look.kit.alpha(c.bg_accent, 0.76),
            disabled,
        },
        |s, tx| s.confirm_clone_theme_modal(tx),
    )
}

fn modal_close_button(
    look: &KylverLook,
    key: &'static str,
    label: &'static str,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    el().key(key)
        .role("button")
        .label(label)
        .size(32.0, 32.0)
        .center()
        .radius(look.round(6.0))
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(on_press)
        .child(look.icon_el(IconName::Close, 16.0, c.text_muted))
}
