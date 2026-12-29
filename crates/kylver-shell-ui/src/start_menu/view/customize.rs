// SPDX-License-Identifier: MIT

use kylver_kit::icons::{self, IconName};
use kylver_kit::look::KylverLook;
use kylver_services::launcher::{AppColorPreset, AppColorValue, AppIconOverride, MenuKind};
use rune::{
    Color, Cursor, El, KeyEvent, ScrollSpec, Shadow, TextStyle, Tx, col, el, row, spacer, text,
    text_input,
};

use super::{
    IconTileSpec, ItemIconQuery, control_surface_fill, muted_pill_fill, override_accent_color,
    radius_px, render_resolved_app_icon, scaled_font,
};
use crate::start_menu::state::{
    CUSTOMIZE_CANCEL_BUTTON_KEY, CUSTOMIZE_CLEAR_BUTTON_KEY, CUSTOMIZE_COLOR_APPLY_KEY,
    CUSTOMIZE_COLOR_CANCEL_KEY, CUSTOMIZE_COLOR_CUSTOM_KEY, CUSTOMIZE_COLOR_DEFAULT_KEY,
    CUSTOMIZE_COLOR_RESET_KEY, CUSTOMIZE_DIALOG_KEY, CUSTOMIZE_DONE_BUTTON_KEY,
    CUSTOMIZE_EMOJI_BUTTON_KEY, CUSTOMIZE_EMOJI_QUERY_KEY, CUSTOMIZE_HEX_FIELD_KEY,
    CUSTOMIZE_ICON_CHOICES, CUSTOMIZE_ICON_DEFAULT_KEY, CUSTOMIZE_NAME_FIELD_KEY,
    CUSTOMIZE_NAME_RESET_KEY, CustomizeDialogState, CustomizeInputField, CustomizeSaveState,
    GLYPH_GRID_COLUMNS, StartMenuState, customize_color_preset_key, customize_emoji_choice_key,
    customize_icon_choice_key,
};

const DIALOG_WIDTH: f32 = 468.0;
const PREVIEW_BOX_SIZE: f32 = 56.0;
const COLOR_DOT_SIZE: f32 = 26.0;
const GLYPH_TILE_SIZE: f32 = 44.0;

pub(super) fn customize_dialog(state: &StartMenuState, look: &KylverLook) -> Option<El> {
    let dialog = state.customize.as_ref()?;
    let kit = &look.kit;
    let backdrop = el()
        .key("startmenu-customize-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(kit.alpha(look.fill.panel_scrim, 0.55))
        .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
            s.close_customize_discard(Some(tx));
        });

    let card_max_h = (state.viewport_height() - 40.0).max(320.0);
    let body_max_h = (card_max_h - 112.0).max(160.0);

    let card = col()
        .key(CUSTOMIZE_DIALOG_KEY)
        .role("dialog")
        .label(format!("Customize {}", dialog.original_name))
        .w(DIALOG_WIDTH.min(state.viewport_width() - 24.0).max(320.0))
        .max_h(card_max_h)
        .radius(look.panel_corner_radius(radius_px(look, 12.0)))
        .fill(Color {
            a: 1.0,
            ..look.bg_overlay
        })
        .border(1.0, look.border_base)
        .box_shadow(Shadow {
            y: 12.0,
            blur: 32.0,
            color: kit.alpha(Color::BLACK, 0.35),
            ..Shadow::default()
        })
        .on_background_press(|_s: &mut StartMenuState, tx: &mut Tx| {
            tx.live_only();
        })
        .child(dialog_header(dialog, look))
        .child(hairline(look))
        .child(
            col()
                .key("startmenu-customize-body-scroll")
                .w_full()
                .max_h(body_max_h)
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(dialog_body(dialog, look)),
        )
        .child(hairline(look))
        .child(dialog_footer(dialog, look));

    Some(
        col()
            .key("startmenu-customize-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .center()
            .child(backdrop)
            .child(card),
    )
}

fn hairline(look: &KylverLook) -> El {
    el().w_full().h(1.0).fill(look.border_subtle)
}

fn dialog_header(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let identity = if dialog.generic_description.is_empty() {
        dialog.original_name.clone()
    } else {
        format!("{} · {}", dialog.original_name, dialog.generic_description)
    };
    let close_btn = row()
        .key("startmenu-customize-close")
        .role("button")
        .label("Close dialog")
        .w(28.0)
        .h(28.0)
        .center()
        .radius(radius_px(look, 5.0))
        .hover(kit.c.hover)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
            s.close_customize_discard(Some(tx));
        })
        .child(look.icon_el(IconName::Close, 14.0, kit.c.icon_muted));

    row()
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .items_center()
        .child(
            row()
                .w(28.0)
                .h(28.0)
                .center()
                .radius(radius_px(look, 6.0))
                .fill(kit.alpha(look.accent, 0.16))
                .a11y_hidden()
                .child(look.icon_el(IconName::Palette, 15.0, kit.c.icon_accent)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text("Customize Application")
                        .font(scaled_font(look, kit.ty.ui_medium))
                        .color(kit.c.text_strong),
                )
                .child(
                    text(identity.clone())
                        .key("startmenu-customize-original-identity")
                        .help(identity)
                        .font(scaled_font(look, kit.ty.small))
                        .color(kit.c.text_weak)
                        .truncate(),
                ),
        )
        .child(close_btn)
}

fn dialog_body(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let mut body = col()
        .w_full()
        .px(18.0)
        .py(14.0)
        .gap(12.0)
        .child(preview_section(dialog, look))
        .child(display_name_section(dialog, look))
        .child(color_section(dialog, look));
    if dialog.custom_color_open {
        body = body.child(custom_color_panel(dialog, look));
    }
    body = body.child(icon_section(dialog, look));
    if dialog.emoji_picker_open {
        body = body.child(emoji_picker_panel(dialog, look));
    }
    if let CustomizeSaveState::Failed(ref err) = dialog.save_state {
        body = body.child(save_error_banner(err, look));
    }
    body
}

fn preview_section(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let effective_name = dialog.effective_display_name();
    let color_str = dialog.color.as_ref().map(AppColorValue::to_stored_string);
    let badge = render_resolved_app_icon(
        look,
        ItemIconQuery {
            kind: MenuKind::App,
            icon_id: "app-window",
            item_id: &dialog.item_id,
            app_id: &dialog.desktop_id,
            label: &effective_name,
            is_container: false,
            badge: dialog.badge,
            icon_override: dialog.icon.as_deref(),
            color_override: color_str.as_deref(),
        },
        IconTileSpec::new(PREVIEW_BOX_SIZE, 28.0, false),
    );
    let mut preview = col()
        .key("startmenu-customize-preview")
        .w_full()
        .py(6.0)
        .gap(6.0)
        .items_center()
        .child(badge)
        .child(
            text(effective_name.clone())
                .key("startmenu-customize-preview-label")
                .label(effective_name.clone())
                .help(effective_name)
                .font(scaled_font(
                    look,
                    TextStyle {
                        size: 14.0,
                        weight: 700.0,
                        ..kit.ty.ui
                    },
                ))
                .color(kit.c.text_strong)
                .max_w(320.0)
                .truncate(),
        );
    if dialog.is_icon_unresolvable() {
        preview = preview.child(
            text("Selected icon is unavailable; showing application icon")
                .key("startmenu-customize-icon-fallback-note")
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_weak),
        );
    }
    preview
}

struct ResetAction {
    key: &'static str,
    label: &'static str,
    on_press: fn(&mut StartMenuState, &mut Tx),
}

fn section_header(label: &'static str, reset: Option<ResetAction>, look: &KylverLook) -> El {
    let kit = &look.kit;
    let mut header = row()
        .w_full()
        .items_center()
        .child(
            text(label)
                .font(scaled_font(look, look.ty.heading))
                .color(kit.c.text_weak),
        )
        .child(spacer());
    if let Some(action) = reset {
        header = header.child(reset_link(action, look));
    }
    header
}

fn reset_link(action: ResetAction, look: &KylverLook) -> El {
    let kit = &look.kit;
    row()
        .key(action.key)
        .role("button")
        .label(action.label)
        .px(6.0)
        .py(2.0)
        .radius(radius_px(look, 4.0))
        .hover(kit.c.hover)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(action.on_press)
        .child(
            text(action.label)
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.text_muted),
        )
}

fn reset_name_action(s: &mut StartMenuState, tx: &mut Tx) {
    if let Some(d) = s.customize.as_mut() {
        d.reset_name();
    }
    tx.focus(CUSTOMIZE_NAME_FIELD_KEY, true);
}

fn reset_color_action(s: &mut StartMenuState, tx: &mut Tx) {
    if let Some(d) = s.customize.as_mut() {
        d.reset_color();
    }
    tx.focus(CUSTOMIZE_COLOR_DEFAULT_KEY, true);
}

fn reset_icon_action(s: &mut StartMenuState, tx: &mut Tx) {
    let focus_key = s.customize.as_mut().map(|d| {
        let was_emoji = matches!(d.parsed_icon(), Some(AppIconOverride::Emoji(_)));
        d.reset_icon();
        if was_emoji || CUSTOMIZE_ICON_CHOICES.is_empty() {
            CUSTOMIZE_EMOJI_BUTTON_KEY.to_owned()
        } else {
            customize_icon_choice_key(d.glyph_selected.min(CUSTOMIZE_ICON_CHOICES.len() - 1))
        }
    });
    if let Some(key) = focus_key {
        tx.focus(key, true);
    }
}

fn display_name_input(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let placeholder = dialog
        .pin_label
        .as_deref()
        .unwrap_or(&dialog.original_name)
        .to_owned();
    let border_color = if dialog.name_error.is_some() {
        look.border_danger
    } else {
        kit.c.border_muted
    };
    text_input(&dialog.display_name, scaled_font(look, kit.ty.ui))
        .single_line()
        .key(CUSTOMIZE_NAME_FIELD_KEY)
        .label("Display name")
        .placeholder(placeholder, kit.c.text_weak)
        .color(kit.c.text_strong)
        .caret(kit.c.text_accent, kit.selection())
        .spellcheck(false)
        .w_full()
        .px(10.0)
        .py(7.0)
        .radius(radius_px(look, 6.0))
        .fill(control_surface_fill(look))
        .border(1.0, border_color)
        .focus_ring(2.0, -1.0, kit.c.border_focus)
        .on_edit(|s: &mut StartMenuState| {
            &mut s
                .customize
                .as_mut()
                .expect("customize dialog open")
                .display_name
        })
        .on_input_change(|s: &mut StartMenuState, _tx: &mut Tx| {
            if let Some(d) = s.customize.as_mut() {
                d.on_name_changed();
            }
        })
        .on_input_key(|s: &mut StartMenuState, ev: &KeyEvent, tx: &mut Tx| {
            s.handle_customize_input_key(CustomizeInputField::Name, ev, tx)
        })
}

fn display_name_section(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let reset = (!dialog.display_name.text.is_empty()).then_some(ResetAction {
        key: CUSTOMIZE_NAME_RESET_KEY,
        label: "Reset name",
        on_press: reset_name_action,
    });
    let mut section = col()
        .w_full()
        .gap(5.0)
        .child(section_header("DISPLAY NAME", reset, look))
        .child(display_name_input(dialog, look));
    if let Some(ref err) = dialog.name_error {
        section = section.child(field_error("startmenu-customize-name-error", err, look));
    }
    section
}

fn field_error(key: &'static str, msg: &str, look: &KylverLook) -> El {
    text(msg.to_owned())
        .key(key)
        .role("alert")
        .font(scaled_font(look, look.kit.ty.small))
        .color(look.kit.c.danger.fg)
}

fn theme_default_dot(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let is_default = dialog.color.is_none();
    let spec = ColorDotSpec {
        key: CUSTOMIZE_COLOR_DEFAULT_KEY.to_owned(),
        label: "Theme default".to_owned(),
        active: is_default,
        fill: kit.alpha(look.accent, if is_default { 0.28 } else { 0.12 }),
        border: if is_default {
            kit.c.border_focus
        } else {
            kit.c.border_muted
        },
        art: look.icon_el(IconName::Palette, 12.0, kit.c.icon_accent),
    };
    color_dot(look, spec, |s, _| {
        if let Some(d) = s.customize.as_mut() {
            d.select_preset_color(None);
        }
    })
}

pub(crate) fn swatch_check_ink(look: &KylverLook, fill: Color) -> Color {
    let white = look.kit.c.white;
    let dark = Color::BLACK;
    if crate::linear_contrast_ratio(white, fill) >= crate::linear_contrast_ratio(dark, fill) {
        white
    } else {
        dark
    }
}

fn preset_color_dot(
    dialog: &CustomizeDialogState,
    look: &KylverLook,
    preset: AppColorPreset,
) -> El {
    let kit = &look.kit;
    let active = dialog.color.as_ref() == Some(&AppColorValue::Preset(preset));
    let fill = override_accent_color(look, Some(preset.slug())).unwrap_or(look.accent);
    let art = if active {
        look.icon_el(IconName::Check, 11.0, swatch_check_ink(look, fill))
    } else {
        el().size(11.0, 11.0).a11y_hidden()
    };
    let spec = ColorDotSpec {
        key: customize_color_preset_key(preset.slug()),
        label: preset.name().to_owned(),
        active,
        fill,
        border: kit.alpha(kit.c.border_base, 0.6),
        art,
    };
    color_dot(look, spec, move |s, _| {
        if let Some(d) = s.customize.as_mut() {
            d.select_preset_color(Some(preset));
        }
    })
}

fn custom_color_dot(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let custom_value = dialog
        .color
        .as_ref()
        .filter(|v| matches!(v, AppColorValue::Custom(_)));
    let (label, fill, art) = match custom_value {
        Some(v) => {
            let fill = override_accent_color(look, Some(v.hex())).unwrap_or(look.accent);
            let ink = swatch_check_ink(look, fill);
            (
                format!("Custom ({})", v.hex()),
                fill,
                look.icon_el(IconName::Check, 11.0, ink),
            )
        }
        None => (
            "Custom color…".to_owned(),
            kit.alpha(look.accent, 0.12),
            look.icon_el(IconName::Plus, 11.0, kit.c.icon_accent),
        ),
    };
    let spec = ColorDotSpec {
        key: CUSTOMIZE_COLOR_CUSTOM_KEY.to_owned(),
        label,
        active: custom_value.is_some(),
        fill,
        border: kit.alpha(look.border_accent, 0.5),
        art,
    };
    color_dot(look, spec, |s, tx| {
        if let Some(d) = s.customize.as_mut() {
            d.open_custom_color();
        }
        tx.focus(CUSTOMIZE_HEX_FIELD_KEY, true);
    })
}

fn color_section(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let mut bar = row()
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .items_center()
        .child(theme_default_dot(dialog, look));
    for preset in AppColorPreset::ALL {
        bar = bar.child(preset_color_dot(dialog, look, preset));
    }
    bar = bar.child(custom_color_dot(dialog, look));
    let reset = dialog.color.is_some().then_some(ResetAction {
        key: CUSTOMIZE_COLOR_RESET_KEY,
        label: "Reset color",
        on_press: reset_color_action,
    });
    col()
        .w_full()
        .gap(6.0)
        .child(section_header("COLOR", reset, look))
        .child(bar)
}

struct ColorDotSpec {
    key: String,
    label: String,
    active: bool,
    fill: Color,
    border: Color,
    art: El,
}

fn color_dot(
    look: &KylverLook,
    spec: ColorDotSpec,
    on_press: impl Fn(&mut StartMenuState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let mut dot = row()
        .key(spec.key)
        .role("button")
        .label(spec.label.clone())
        .help(spec.label)
        .a11y_selected(spec.active)
        .size(COLOR_DOT_SIZE, COLOR_DOT_SIZE)
        .center()
        .radius(COLOR_DOT_SIZE / 2.0)
        .fill(spec.fill)
        .border(1.0, spec.border)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, 2.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(spec.art);
    if spec.active {
        dot = dot.outline(2.0, 2.0, kit.c.text_strong);
    }
    dot
}

fn hex_field(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let border = if dialog.hex_error.is_some() {
        look.border_danger
    } else {
        kit.c.border_muted
    };
    text_input(&dialog.hex_input, scaled_font(look, kit.ty.mono))
        .single_line()
        .key(CUSTOMIZE_HEX_FIELD_KEY)
        .label("Hex color")
        .placeholder("#e5a50a", kit.c.text_weak)
        .color(kit.c.text_strong)
        .caret(kit.c.text_accent, kit.selection())
        .spellcheck(false)
        .w(110.0)
        .px(8.0)
        .py(5.0)
        .radius(radius_px(look, 5.0))
        .fill(control_surface_fill(look))
        .border(1.0, border)
        .focus_ring(2.0, -1.0, kit.c.border_focus)
        .on_edit(|s: &mut StartMenuState| {
            &mut s
                .customize
                .as_mut()
                .expect("customize dialog open")
                .hex_input
        })
        .on_input_change(|s: &mut StartMenuState, _tx: &mut Tx| {
            if let Some(d) = s.customize.as_mut() {
                d.on_hex_changed();
            }
        })
        .on_input_key(|s: &mut StartMenuState, ev: &KeyEvent, tx: &mut Tx| {
            s.handle_customize_input_key(CustomizeInputField::Hex, ev, tx)
        })
}

fn custom_color_panel(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let [r, g, b] = dialog.custom_rgb;
    let swatch = kylver_kit::to_rune_color(kylver_tokens::Rgba::from_rgb8(r, g, b));
    let cancel_btn = small_btn(
        look,
        BtnSpec::secondary(CUSTOMIZE_COLOR_CANCEL_KEY, "Cancel"),
        |s, tx| {
            if let Some(d) = s.customize.as_mut() {
                d.cancel_custom_color();
            }
            tx.focus(CUSTOMIZE_COLOR_CUSTOM_KEY, true);
        },
    );
    let apply_btn = small_btn(
        look,
        BtnSpec::primary(CUSTOMIZE_COLOR_APPLY_KEY, "Apply"),
        |s, tx| {
            if let Some(d) = s.customize.as_mut()
                && d.apply_custom_color()
            {
                tx.focus(CUSTOMIZE_COLOR_CUSTOM_KEY, true);
            }
        },
    );
    let top = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(
            el().size(24.0, 24.0)
                .radius(radius_px(look, 5.0))
                .fill(swatch)
                .border(1.0, kit.c.border_base)
                .a11y_hidden(),
        )
        .child(hex_field(dialog, look))
        .child(spacer())
        .child(cancel_btn)
        .child(apply_btn);
    let steppers = row()
        .w_full()
        .gap(10.0)
        .child(rgb_stepper(look, "R", 0, r))
        .child(rgb_stepper(look, "G", 1, g))
        .child(rgb_stepper(look, "B", 2, b));
    let mut panel = col()
        .key("startmenu-customize-custom-color-panel")
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(radius_px(look, 8.0))
        .fill(muted_pill_fill(look))
        .border(1.0, kit.c.border_muted)
        .child(top)
        .child(steppers);
    if let Some(ref err) = dialog.hex_error {
        panel = panel.child(field_error("startmenu-customize-hex-error", err, look));
    }
    panel
}

fn rgb_stepper(look: &KylverLook, label: &'static str, channel: usize, val: u8) -> El {
    let kit = &look.kit;
    row()
        .gap(4.0)
        .items_center()
        .child(
            text(label)
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_muted),
        )
        .child(rgb_step_btn(look, label, channel, -16))
        .child(
            text(format!("{val}"))
                .w(26.0)
                .font(scaled_font(look, kit.ty.mono))
                .color(kit.c.text_base),
        )
        .child(rgb_step_btn(look, label, channel, 16))
}

fn rgb_step_btn(look: &KylverLook, label: &'static str, channel: usize, delta: i16) -> El {
    let kit = &look.kit;
    let (dir, action, glyph) = if delta < 0 {
        ("dec", "Decrease", "-")
    } else {
        ("inc", "Increase", "+")
    };
    let key = format!(
        "startmenu-customize-rgb-{}-{dir}",
        label.to_ascii_lowercase()
    );
    row()
        .key(key)
        .role("button")
        .label(format!("{action} {label}"))
        .size(20.0, 20.0)
        .center()
        .radius(radius_px(look, 4.0))
        .fill(control_surface_fill(look))
        .border(1.0, kit.c.border_muted)
        .hover(kit.c.hover)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, -1.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut StartMenuState, _tx: &mut Tx| {
            if let Some(d) = s.customize.as_mut() {
                d.adjust_rgb(channel, delta);
            }
        })
        .child(
            text(glyph)
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_base),
        )
}

fn glyph_tile(
    look: &KylverLook,
    idx: usize,
    (icon_name, label): (IconName, &'static str),
    active: bool,
) -> El {
    let kit = &look.kit;
    let fill = if active {
        kit.alpha(kit.c.text_strong, 0.14)
    } else {
        control_surface_fill(look)
    };
    let (border_w, border_c) = if active {
        (2.0, kit.c.text_strong)
    } else {
        (1.0, kit.c.border_muted)
    };
    let ink = if active {
        kit.c.text_strong
    } else {
        kit.c.icon_base
    };
    row()
        .key(customize_icon_choice_key(idx))
        .role("button")
        .label(label)
        .help(label)
        .a11y_selected(active)
        .size(GLYPH_TILE_SIZE, GLYPH_TILE_SIZE)
        .center()
        .radius(radius_px(look, 7.0))
        .fill(fill)
        .border(border_w, border_c)
        .hover(kit.c.hover)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, 1.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut StartMenuState, _tx: &mut Tx| {
            if let Some(d) = s.customize.as_mut() {
                d.select_glyph(icon_name);
            }
        })
        .on_key(move |s: &mut StartMenuState, ev: &KeyEvent, tx: &mut Tx| {
            s.handle_customize_glyph_grid_key(idx, ev, tx)
        })
        .child(icons::icon_el(icon_name, 19.0, ink))
}

fn glyph_grid(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let active_glyph = dialog
        .parsed_icon()
        .and_then(|icon| icon.glyph().map(str::to_owned));
    let mut grid = col().w_full().gap(6.0);
    for (row_idx, chunk) in CUSTOMIZE_ICON_CHOICES
        .chunks(GLYPH_GRID_COLUMNS)
        .enumerate()
    {
        let mut grid_row = row().w_full().gap(6.0);
        for (col_idx, &choice) in chunk.iter().enumerate() {
            let idx = row_idx * GLYPH_GRID_COLUMNS + col_idx;
            let active = active_glyph.as_deref() == Some(choice.0.id());
            grid_row = grid_row.child(glyph_tile(look, idx, choice, active));
        }
        grid = grid.child(grid_row);
    }
    grid
}

fn emoji_toggle_button(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let label = match dialog.parsed_icon() {
        Some(AppIconOverride::Emoji(emoji)) => format!("Emoji  {emoji}"),
        _ => "Choose Emoji…".to_owned(),
    };
    row()
        .key(CUSTOMIZE_EMOJI_BUTTON_KEY)
        .role("button")
        .label(label.clone())
        .w_full()
        .h(34.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .fill(control_surface_fill(look))
        .border(1.0, kit.c.border_muted)
        .hover(kit.c.hover)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, -1.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut StartMenuState, tx: &mut Tx| {
            let open = s.customize.as_mut().is_some_and(|d| {
                d.toggle_emoji_picker();
                d.emoji_picker_open
            });
            if open {
                tx.focus(CUSTOMIZE_EMOJI_QUERY_KEY, true);
            }
        })
        .child(look.icon_el(IconName::Smile, 15.0, kit.c.icon_accent))
        .child(
            text(label)
                .font(scaled_font(look, kit.ty.small_medium))
                .color(kit.c.text_base),
        )
}

fn icon_section(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let reset = dialog.icon.is_some().then_some(ResetAction {
        key: CUSTOMIZE_ICON_DEFAULT_KEY,
        label: "Use application icon",
        on_press: reset_icon_action,
    });
    col()
        .w_full()
        .gap(8.0)
        .child(section_header("ICON", reset, look))
        .child(glyph_grid(dialog, look))
        .child(emoji_toggle_button(dialog, look))
}

fn emoji_picker_panel(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let query_input = text_input(&dialog.emoji_query, scaled_font(look, kit.ty.small))
        .single_line()
        .key(CUSTOMIZE_EMOJI_QUERY_KEY)
        .label("Search emoji")
        .placeholder("Search emoji…", kit.c.text_weak)
        .color(kit.c.text_strong)
        .caret(kit.c.text_accent, kit.selection())
        .spellcheck(false)
        .w_full()
        .px(8.0)
        .py(5.0)
        .radius(radius_px(look, 5.0))
        .fill(control_surface_fill(look))
        .border(1.0, kit.c.border_muted)
        .focus_ring(2.0, -1.0, kit.c.border_focus)
        .on_edit(|s: &mut StartMenuState| {
            &mut s
                .customize
                .as_mut()
                .expect("customize dialog open")
                .emoji_query
        })
        .on_input_key(|s: &mut StartMenuState, ev: &KeyEvent, tx: &mut Tx| {
            s.handle_customize_input_key(CustomizeInputField::EmojiQuery, ev, tx)
        });

    let mut grid = row().w_full().flex_wrap().gap(4.0);
    for (idx, (glyph, name)) in dialog.filtered_emojis().into_iter().enumerate() {
        grid = grid.child(emoji_choice_tile(look, idx, glyph, name));
    }

    col()
        .key("startmenu-customize-emoji-panel")
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(radius_px(look, 8.0))
        .fill(muted_pill_fill(look))
        .border(1.0, kit.c.border_muted)
        .child(query_input)
        .child(grid)
}

fn emoji_choice_tile(look: &KylverLook, idx: usize, glyph: String, name: String) -> El {
    let kit = &look.kit;
    let choice = glyph.clone();
    let label = if name.is_empty() { glyph.clone() } else { name };
    row()
        .key(customize_emoji_choice_key(idx))
        .role("button")
        .label(label)
        .size(34.0, 34.0)
        .center()
        .radius(radius_px(look, 5.0))
        .hover(kit.c.hover)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, -1.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut StartMenuState, tx: &mut Tx| {
            let selected = s.customize.as_mut().is_some_and(|d| {
                let prev_open = d.emoji_picker_open;
                d.select_emoji(&choice);
                prev_open && !d.emoji_picker_open
            });
            if selected {
                tx.focus(CUSTOMIZE_EMOJI_BUTTON_KEY, true);
            }
        })
        .child(text(glyph).font(scaled_font(
            look,
            TextStyle {
                size: 17.0,
                ..kit.ty.ui
            },
        )))
}

fn save_error_banner(error: &str, look: &KylverLook) -> El {
    let kit = &look.kit;
    row()
        .key("startmenu-customize-save-error")
        .role("alert")
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(8.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .fill(kit.alpha(kit.c.danger.fg, 0.14))
        .border(1.0, look.border_danger)
        .child(look.icon_el(IconName::Error, 14.0, kit.c.danger.icon))
        .child(
            text(error.to_owned())
                .font(scaled_font(look, kit.ty.small))
                .color(kit.c.danger.fg)
                .grow(1.0),
        )
}

fn dialog_footer(dialog: &CustomizeDialogState, look: &KylverLook) -> El {
    let clear_btn = small_btn(
        look,
        BtnSpec::secondary(CUSTOMIZE_CLEAR_BUTTON_KEY, "Clear"),
        |s, tx| {
            if let Some(d) = s.customize.as_mut() {
                d.clear_draft();
            }
            tx.focus(CUSTOMIZE_NAME_FIELD_KEY, true);
        },
    )
    .disabled(!dialog.has_any_override());

    let cancel_btn = small_btn(
        look,
        BtnSpec::secondary(CUSTOMIZE_CANCEL_BUTTON_KEY, "Cancel"),
        |s, tx| {
            s.close_customize_discard(Some(tx));
        },
    );

    let saving = matches!(dialog.save_state, CustomizeSaveState::Saving);
    let done_label = if saving { "Saving…" } else { "Done" };
    let done_btn = small_btn(
        look,
        BtnSpec::primary(CUSTOMIZE_DONE_BUTTON_KEY, done_label),
        |s, tx| {
            let _ = s.commit_customize(Some(tx));
        },
    )
    .disabled(saving);

    row()
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(8.0)
        .items_center()
        .child(clear_btn)
        .child(spacer())
        .child(cancel_btn)
        .child(done_btn)
}

struct BtnSpec {
    key: &'static str,
    label: &'static str,
    primary: bool,
}

impl BtnSpec {
    const fn primary(key: &'static str, label: &'static str) -> Self {
        Self {
            key,
            label,
            primary: true,
        }
    }

    const fn secondary(key: &'static str, label: &'static str) -> Self {
        Self {
            key,
            label,
            primary: false,
        }
    }
}

fn small_btn(
    look: &KylverLook,
    spec: BtnSpec,
    on_press: impl Fn(&mut StartMenuState, &mut Tx) + 'static,
) -> El {
    let kit = &look.kit;
    let (fill, border, fg) = if spec.primary {
        (
            look.accent,
            look.border_accent,
            crate::readable_accent_ink(
                look,
                look.bg_overlay,
                look.accent,
                look.accent,
                look.accent,
            ),
        )
    } else {
        (
            control_surface_fill(look),
            kit.c.border_muted,
            kit.c.text_base,
        )
    };
    row()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .px(12.0)
        .py(6.0)
        .center()
        .radius(radius_px(look, 6.0))
        .fill(fill)
        .border(1.0, border)
        .hover(kit.c.hover)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, -1.0, kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(
            text(spec.label)
                .font(scaled_font(look, kit.ty.small_medium))
                .color(fg),
        )
}
