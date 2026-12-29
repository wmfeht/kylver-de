// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook, to_rune_color};
use kylver_tokens::{
    Rgba, SemanticTokens, StyleColorGroup, StyleColorRef, StyleColorTokenEntry, resolve_token_color,
};
use rune::{
    Color, Cursor, Drag, El, Key, KeyEvent, Phase, Pixels, ScrollSpec, SurfaceFit, TextEdit,
    TextStyle, Tx, col, el, row, text, text_input,
};
use rune_kit::{Placement, popover};

use crate::controls::{
    action_button, body_font, control_border, mono_font, page_title_font, readable_body_ink,
    row_desc_font, row_title_font, scaled_font, section_heading_font,
};
use crate::state::{ColorLayerTarget, CustomColorPickerState, SettingsState, hsv_to_rgb};

const SV_BOX_W: f32 = 338.0;
const SV_BOX_H: f32 = 166.0;
const HUE_BAR_W: f32 = 338.0;
const HUE_BAR_H: f32 = 16.0;

pub(crate) struct ColorDefaultOption {
    pub label: &'static str,
    pub rgba: Rgba,
    pub selected: bool,
}

pub(crate) struct ColorTriggerSpec<'a> {
    pub target: ColorLayerTarget,
    pub current_ref: &'a StyleColorRef,
    pub current_label: Option<&'a str>,
    pub resolved_rgba: Rgba,
    pub theme_display_name: &'a str,
    pub token_entries: &'a [StyleColorTokenEntry],
    pub default_option: Option<ColorDefaultOption>,
    pub disabled: bool,
}

#[must_use]
pub(crate) fn color_menu_trigger(
    state: &SettingsState,
    spec: ColorTriggerSpec<'_>,
    menu_layer: &mut Vec<El>,
) -> El {
    let id = spec.target.choice_id();
    let toggle_key = format!("settings-choice-toggle-{id}");
    let is_open = !spec.disabled && state.open_choice.as_deref() == Some(id.as_str());
    let trigger = color_trigger_button(&state.look, &spec, &id, is_open);

    if is_open {
        menu_layer.push(build_color_popover(state, &spec, &id, &toggle_key));
    }
    trigger
}

fn color_trigger_button(
    look: &KylverLook,
    spec: &ColorTriggerSpec<'_>,
    id: &str,
    is_open: bool,
) -> El {
    let c = &look.kit.c;
    let label = spec
        .current_label
        .map_or_else(|| spec.current_ref.display_label(), str::to_owned);
    let (fill, border, ink) = if spec.disabled {
        (c.surface_disabled, c.border_disabled, c.text_muted)
    } else if is_open {
        let open_ink = readable_body_ink(look, c.bg_base, look.fill.highlight, c.text_strong);
        (look.fill.highlight, c.border_active, open_ink)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };
    let swatch = el()
        .size(16.0, 16.0)
        .radius(look.round(4.0))
        .fill(to_rune_color(spec.resolved_rgba))
        .border(1.0, look.kit.alpha(c.text_strong, 0.25))
        .opacity(if spec.disabled { 0.55 } else { 1.0 });
    let mut btn = row()
        .key(format!("settings-choice-toggle-{id}"))
        .role("button")
        .label(format!("Color: {label}"))
        .checked(is_open)
        .grow(1.0)
        .shrink()
        .min_w(120.0)
        .max_w(182.0)
        .min_h(34.0)
        .px(9.0)
        .py(6.0)
        .gap(7.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .disabled(spec.disabled)
        .focusable(!spec.disabled)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(swatch)
        .child(
            text(label)
                .font(body_font(look))
                .color(ink)
                .grow(1.0)
                .truncate()
                .a11y_hidden(),
        )
        .child(look.icon_el(IconName::ChevronDown, 14.0, ink));

    if !spec.disabled {
        btn = attach_color_trigger_press(btn, look, id);
    }
    btn
}

fn attach_color_trigger_press(btn: El, look: &KylverLook, id: &str) -> El {
    let id_toggle = id.to_owned();
    btn.hover(look.kit.c.hover)
        .press(look.fill.highlight)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            s.close_font_pickers();
            s.startup_app_picker.close();
            s.open_choice = if s.open_choice.as_deref() == Some(id_toggle.as_str()) {
                None
            } else {
                Some(id_toggle.clone())
            };
        })
}

fn build_color_popover(
    state: &SettingsState,
    spec: &ColorTriggerSpec<'_>,
    id: &str,
    toggle_key: &str,
) -> El {
    let look = &state.look;
    let c = &look.kit.c;
    let anchor_dismiss = toggle_key.to_owned();
    let content = build_theme_color_menu(look, &state.theme_snapshot.tokens, spec)
        .key(format!("settings-choice-menu-{id}"))
        .role("menu")
        .label("Theme colors")
        .w(308.0)
        .max_h(520.0)
        .modal_tx(true, move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_choice = None;
            tx.focus(anchor_dismiss.clone(), true);
        });
    let opaque_fill = Color {
        a: 1.0,
        ..look.transparency.opaque(c.surface_raised)
    };
    let surface = popover::raised(&look.kit, content, look.round(10.0))
        .fill(opaque_fill)
        .border(1.0, control_border(look));
    popover::anchored(&look.kit, surface, toggle_key, Placement::BottomEnd, 4.0)
}

struct ColorMenuCtx<'a> {
    look: &'a KylverLook,
    tokens: &'a SemanticTokens,
    spec: &'a ColorTriggerSpec<'a>,
    hex_font: TextStyle,
}

fn build_theme_color_menu(
    look: &KylverLook,
    tokens: &SemanticTokens,
    spec: &ColorTriggerSpec<'_>,
) -> El {
    let c = &look.kit.c;
    let ctx = ColorMenuCtx {
        look,
        tokens,
        spec,
        hex_font: scaled_font(
            look,
            TextStyle {
                size: 12.0,
                ..mono_font(look)
            },
        ),
    };

    let popover_bg = Color {
        a: 1.0,
        ..look.transparency.opaque(c.surface_raised)
    };
    let heading_ink = readable_body_ink(look, c.bg_base, popover_bg, c.text_muted);

    let mut groups = col().w_full();
    if let Some(ref default_opt) = spec.default_option {
        groups = groups.child(theme_color_default_item(&ctx, default_opt));
    }
    for group in StyleColorGroup::ALL {
        let mut group_entries = spec
            .token_entries
            .iter()
            .filter(|e| e.group == group)
            .peekable();
        if group_entries.peek().is_none() {
            continue;
        }
        groups = groups.child(
            text(group.heading())
                .font(section_heading_font(look))
                .color(heading_ink)
                .px(16.0)
                .pt(8.0)
                .pb(4.0),
        );
        for entry in group_entries {
            groups = groups.child(theme_color_menu_item(&ctx, entry));
        }
    }

    col()
        .w_full()
        .pb(8.0)
        .child(theme_color_menu_header(
            look,
            spec.theme_display_name,
            heading_ink,
        ))
        .child(
            groups
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .max_h(416.0),
        )
        .child(theme_color_custom_footer(look, spec.target))
}

fn theme_color_menu_header(
    look: &KylverLook,
    theme_display_name: &str,
    secondary_ink: Color,
) -> El {
    let c = &look.kit.c;
    row()
        .w_full()
        .px(16.0)
        .pt(12.0)
        .pb(6.0)
        .items_center()
        .gap(8.0)
        .child(
            text("Theme colors")
                .font(row_title_font(look))
                .color(c.text_strong)
                .grow(1.0),
        )
        .child(
            text(theme_display_name.to_owned())
                .font(row_desc_font(look))
                .color(secondary_ink),
        )
}

fn theme_color_default_item(ctx: &ColorMenuCtx<'_>, opt: &ColorDefaultOption) -> El {
    let look = ctx.look;
    let c = &look.kit.c;
    let target = ctx.spec.target;
    let hex_label = opt.rgba.to_hex_rgb().to_ascii_uppercase();
    let row_bg = if opt.selected {
        look.kit.alpha(c.bg_accent, 0.16)
    } else {
        Color::TRANSPARENT
    };
    let item = row()
        .key(format!("color-menu-{}-default", target.choice_id()))
        .role("option")
        .label(format!("{} {hex_label}", opt.label))
        .checked(opt.selected)
        .w_full()
        .min_h(32.0)
        .px(12.0)
        .py(5.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(row_bg)
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            apply_default_color(s, target);
            tx.focus(
                format!("settings-choice-toggle-{}", target.choice_id()),
                true,
            );
        })
        .children(color_menu_item_cells(
            ctx,
            opt.label,
            opt.rgba,
            opt.selected,
        ));

    el().w_full().px(4.0).pt(4.0).child(item)
}

fn theme_color_menu_item(ctx: &ColorMenuCtx<'_>, entry: &StyleColorTokenEntry) -> El {
    let look = ctx.look;
    let c = &look.kit.c;
    let rgba = resolve_token_color(entry.key, ctx.tokens).unwrap_or(ctx.tokens.border.base);
    let default_selected = ctx
        .spec
        .default_option
        .as_ref()
        .is_some_and(|opt| opt.selected);
    let selected = !default_selected && ctx.spec.current_ref.token_name() == Some(entry.key);
    let token_key = entry.key.to_owned();
    let target = ctx.spec.target;
    let hex_label = rgba.to_hex_rgb().to_ascii_uppercase();
    let row_bg = if selected {
        look.kit.alpha(c.bg_accent, 0.16)
    } else {
        Color::TRANSPARENT
    };

    let item = row()
        .key(format!(
            "color-menu-{}-{}",
            target.choice_id(),
            entry.key.replace('.', "-")
        ))
        .role("option")
        .label(format!("{} {hex_label}", entry.short_name))
        .checked(selected)
        .w_full()
        .min_h(32.0)
        .px(12.0)
        .py(5.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(row_bg)
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            apply_layer_color(s, target, StyleColorRef::token(token_key.clone()));
            tx.focus(
                format!("settings-choice-toggle-{}", target.choice_id()),
                true,
            );
        })
        .children(color_menu_item_cells(ctx, entry.short_name, rgba, selected));

    el().w_full().px(4.0).child(item)
}

fn color_menu_item_cells(
    ctx: &ColorMenuCtx<'_>,
    name: &str,
    rgba: Rgba,
    selected: bool,
) -> [El; 4] {
    let look = ctx.look;
    let c = &look.kit.c;
    let name_font = if selected {
        row_title_font(look)
    } else {
        body_font(look)
    };
    let check_slot = if selected {
        look.icon_el(IconName::Check, 14.0, c.icon_accent)
    } else {
        el().size(14.0, 14.0)
    };
    let popover_bg = Color {
        a: 1.0,
        ..look.transparency.opaque(c.surface_raised)
    };
    let hex_ink = readable_body_ink(look, c.bg_base, popover_bg, c.text_muted);
    [
        el().size(18.0, 18.0)
            .radius(look.round(4.0))
            .fill(to_rune_color(rgba))
            .border(1.0, look.kit.alpha(c.text_strong, 0.28)),
        text(name)
            .font(name_font)
            .color(if selected { c.text_strong } else { c.text_base })
            .grow(1.0)
            .a11y_hidden(),
        text(rgba.to_hex_rgb().to_ascii_uppercase())
            .font(ctx.hex_font)
            .color(hex_ink)
            .a11y_hidden(),
        check_slot,
    ]
}

fn apply_default_color(state: &mut SettingsState, target: ColorLayerTarget) {
    if target == ColorLayerTarget::BarBackground {
        state.set_bar_background_color(None);
    }
}

fn apply_layer_color(state: &mut SettingsState, target: ColorLayerTarget, color: StyleColorRef) {
    match target {
        ColorLayerTarget::Border => state.set_window_style_border_color(color),
        ColorLayerTarget::Glow(idx) => state.set_window_style_glow_color(idx, color),
        ColorLayerTarget::Shadow(_) => state.set_window_style_shadow_color(color),
        ColorLayerTarget::BarBackground => state.set_bar_background_color(Some(color)),
    }
}

fn theme_color_custom_footer(look: &KylverLook, target: ColorLayerTarget) -> El {
    let c = &look.kit.c;
    let custom_btn = row()
        .key(format!("color-menu-custom-{}", target.choice_id()))
        .role("button")
        .label("Custom color...")
        .w_full()
        .min_h(30.0)
        .px(10.0)
        .py(5.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(6.0))
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_custom_color_picker(target, tx);
        })
        .child(look.icon_el(IconName::Pencil, 14.0, c.text_accent))
        .child(
            text("Custom color...")
                .font(row_title_font(look))
                .color(c.text_accent)
                .grow(1.0)
                .a11y_hidden(),
        )
        .child(look.icon_el(IconName::ChevronRight, 14.0, c.text_accent));

    el().w_full()
        .mt(8.0)
        .pt(8.0)
        .px(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], control_border(look))
        .child(custom_btn)
}

#[must_use]
pub fn custom_color_modal(
    state: &SettingsState,
    look: &KylverLook,
    modal: &CustomColorPickerState,
) -> El {
    let current_rgba = modal.current_color();
    let opaque_modal_bg = Color {
        a: 1.0,
        ..look.transparency.opaque(look.bg_elevated)
    };
    let mut dialog = col()
        .key("window-styles-custom-color-dialog")
        .role("dialog")
        .label(modal.target.modal_title())
        .w(386.0)
        .max_w_full()
        .padding(24.0)
        .gap(16.0)
        .radius(look.round(12.0))
        .fill(opaque_modal_bg)
        .border(1.0, control_border(look))
        .modal_tx(false, |s: &mut SettingsState, tx: &mut Tx| {
            s.close_custom_color_picker(tx);
        })
        .on_key(|s: &mut SettingsState, ev, tx| {
            if ev.key == Key::Escape {
                s.close_custom_color_picker(tx);
                return true;
            }
            false
        })
        .child(custom_color_header(look, modal))
        .child(custom_color_sv_picker(look, modal, current_rgba))
        .child(custom_color_hue_slider(modal.hue))
        .child(custom_color_hex_row(state, look, modal, current_rgba));

    if let Some(ref err) = modal.hex_error {
        dialog = dialog.child(
            text(err.clone())
                .font(row_desc_font(look))
                .color(look.text_danger),
        );
    }

    dialog = dialog.child(custom_color_actions(look, modal.hex_error.is_some()));

    el().key("window-styles-custom-color-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .padding(24.0)
        .fill(look.fill.panel_scrim)
        .child(look.kit.elevate(dialog, &look.kit.elevation.overlay))
}

fn custom_color_header(look: &KylverLook, modal: &CustomColorPickerState) -> El {
    let c = &look.kit.c;
    let modal_bg = Color {
        a: 1.0,
        ..look.transparency.opaque(look.bg_elevated)
    };
    let subtitle_ink = readable_body_ink(look, c.bg_base, modal_bg, c.text_muted);
    let subtitle = modal.subtitle();
    row()
        .w_full()
        .items_start()
        .gap(12.0)
        .child(
            col()
                .grow(1.0)
                .gap(4.0)
                .child(
                    text(modal.target.modal_title())
                        .font(page_title_font(look))
                        .color(c.text_strong),
                )
                .child(text(subtitle).font(row_desc_font(look)).color(subtitle_ink)),
        )
        .child(
            el().key("window-styles-custom-close")
                .role("button")
                .label("Close custom color picker")
                .size(32.0, 32.0)
                .center()
                .radius(look.round(6.0))
                .hover(c.hover)
                .press(c.pressed)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .focus_ring(2.0, -2.0, c.border_focus)
                .press_on_return()
                .on_press(|s: &mut SettingsState, tx: &mut Tx| s.close_custom_color_picker(tx))
                .child(look.icon_el(IconName::Close, 16.0, subtitle_ink)),
        )
}

fn picker_handle(x: f32, y: f32, fill: Rgba) -> El {
    el().absolute(x, y)
        .size(16.0, 16.0)
        .radius(8.0)
        .fill(to_rune_color(fill))
        .border(2.5, Color::WHITE)
        .box_shadow(rune::Shadow {
            x: 0.0,
            y: 0.0,
            blur: 2.0,
            spread: 1.0,
            color: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.70,
            },
            inset: false,
        })
}

fn custom_color_sv_picker(
    look: &KylverLook,
    modal: &CustomColorPickerState,
    current_rgba: Rgba,
) -> El {
    let sv_pixels = build_sv_pixels(modal.hue);
    let handle_x = (modal.sat.clamp(0.0, 1.0) * SV_BOX_W - 8.0).clamp(-8.0, SV_BOX_W - 8.0);
    let handle_y = ((1.0 - modal.val.clamp(0.0, 1.0)) * SV_BOX_H - 8.0).clamp(-8.0, SV_BOX_H - 8.0);

    el().key("window-styles-custom-sv")
        .size(SV_BOX_W, SV_BOX_H)
        .cursor(Cursor::Crosshair)
        .on_drag(|s: &mut SettingsState, d: &mut Drag, _tx: &mut Tx| {
            if matches!(d.phase, Phase::Down | Phase::Move | Phase::Up) {
                let sat = (d.x / SV_BOX_W).clamp(0.0, 1.0);
                let val = 1.0 - (d.y / SV_BOX_H).clamp(0.0, 1.0);
                s.update_custom_color_sv(sat, val);
            }
        })
        .child(
            el().size(SV_BOX_W, SV_BOX_H)
                .clip_rounded(look.round(8.0))
                .pixels_fit(&sv_pixels, SurfaceFit::Fill),
        )
        .child(picker_handle(handle_x, handle_y, current_rgba))
}

fn custom_color_hue_slider(hue: f32) -> El {
    let hue_pixels = build_hue_pixels();
    let hue_x = ((hue.rem_euclid(360.0) / 360.0) * HUE_BAR_W - 8.0).clamp(-4.0, HUE_BAR_W - 12.0);
    let hue_color = hsv_to_rgb(hue, 1.0, 1.0);

    el().key("window-styles-custom-hue")
        .size(HUE_BAR_W, HUE_BAR_H)
        .cursor(Cursor::Pointer)
        .on_drag(|s: &mut SettingsState, d: &mut Drag, _tx: &mut Tx| {
            if matches!(d.phase, Phase::Down | Phase::Move | Phase::Up) {
                let next_hue = ((d.x / HUE_BAR_W).clamp(0.0, 1.0)) * 360.0;
                s.update_custom_color_hue(next_hue);
            }
        })
        .child(
            el().absolute(0.0, 2.0)
                .size(HUE_BAR_W, 12.0)
                .clip_rounded(6.0)
                .pixels_fit(&hue_pixels, SurfaceFit::Fill),
        )
        .child(picker_handle(hue_x, 0.0, hue_color))
}

fn custom_color_hex_row(
    state: &SettingsState,
    look: &KylverLook,
    modal: &CustomColorPickerState,
    current_rgba: Rgba,
) -> El {
    let c = &look.kit.c;
    let fallback_edit = TextEdit::new(&modal.hex_draft);
    let hex_edit = state
        .draft_edits
        .get("window-styles-custom-hex")
        .unwrap_or(&fallback_edit);
    let border_col = if hex_edit.focused {
        c.border_focus
    } else {
        control_border(look)
    };
    let hex_input = row()
        .grow(1.0)
        .min_h(34.0)
        .px(10.0)
        .py(5.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.5, border_col)
        .child(custom_color_hex_input(look, hex_edit));
    let compare_swatch = row()
        .size(74.0, 32.0)
        .clip_rounded(look.round(6.0))
        .border(1.0, control_border(look))
        .child(
            el().w(37.0)
                .h_full()
                .fill(to_rune_color(modal.original_color)),
        )
        .child(el().w(37.0).h_full().fill(to_rune_color(current_rgba)));

    row()
        .w_full()
        .gap(12.0)
        .items_center()
        .child(text("Hex").font(row_title_font(look)).color(c.text_base))
        .child(hex_input)
        .child(compare_swatch)
}

fn custom_color_hex_input(look: &KylverLook, hex_edit: &TextEdit) -> El {
    let c = &look.kit.c;
    text_input(hex_edit, mono_font(look))
        .single_line()
        .key("window-styles-custom-hex")
        .label("Hex color")
        .placeholder("#C5A3FF", c.text_weak)
        .color(c.text_strong)
        .caret(c.text_accent, look.kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut SettingsState| {
            s.draft_edits
                .entry("window-styles-custom-hex".to_owned())
                .or_insert_with(|| TextEdit::new(""))
        })
        .on_input_change(|s: &mut SettingsState, _tx: &mut Tx| {
            if let Some(raw) = s
                .draft_edits
                .get("window-styles-custom-hex")
                .map(|e| e.text.clone())
            {
                s.update_custom_color_hex(raw);
            }
        })
        .on_input_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Enter {
                s.commit_custom_color_picker(tx);
                return true;
            }
            if ev.key == Key::Escape {
                s.close_custom_color_picker(tx);
                return true;
            }
            false
        })
}

fn custom_color_actions(look: &KylverLook, disabled: bool) -> El {
    row()
        .w_full()
        .pt(6.0)
        .gap(10.0)
        .justify_end()
        .items_center()
        .child(action_button(
            look,
            "window-styles-custom-cancel".to_owned(),
            "Cancel",
            None,
            false,
            false,
            |s, tx| s.close_custom_color_picker(tx),
        ))
        .child(use_color_primary_button(look, disabled))
}

fn use_color_primary_button(look: &KylverLook, disabled: bool) -> El {
    let c = &look.kit.c;
    let accent = Color {
        a: 1.0,
        ..c.bg_accent
    };
    let (fill, border, ink) = if disabled {
        (c.surface_disabled, c.border_disabled, c.text_muted)
    } else {
        (
            accent,
            accent,
            readable_body_ink(look, c.bg_base, accent, c.bg_base),
        )
    };
    let mut btn = el()
        .key("window-styles-custom-apply")
        .role("button")
        .label("Use color")
        .min_h(34.0)
        .px(16.0)
        .py(7.0)
        .center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(!disabled)
        .disabled(disabled)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(
            text("Use color")
                .font(row_title_font(look))
                .color(ink)
                .a11y_hidden(),
        );
    if !disabled {
        btn = btn
            .cursor(Cursor::Pointer)
            .hover(look.kit.alpha(c.bg_accent, 0.88))
            .press(look.kit.alpha(c.bg_accent, 0.76))
            .press_on_return()
            .on_press(|s: &mut SettingsState, tx: &mut Tx| s.commit_custom_color_picker(tx));
    }
    btn
}

fn build_sv_pixels(hue: f32) -> Pixels {
    const W: u32 = 169;
    const H: u32 = 83;
    let mut data = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        let val = 1.0 - (y as f32 / (H - 1) as f32);
        for x in 0..W {
            let sat = x as f32 / (W - 1) as f32;
            let rgb = hsv_to_rgb(hue, sat, val);
            data.push((rgb.r * 255.0).round() as u8);
            data.push((rgb.g * 255.0).round() as u8);
            data.push((rgb.b * 255.0).round() as u8);
            data.push(255);
        }
    }
    Pixels::from_rgba(W, H, data)
}

fn build_hue_pixels() -> Pixels {
    const W: u32 = 338;
    const H: u32 = 12;
    let mut data = Vec::with_capacity((W * H * 4) as usize);
    let mut row_bytes = Vec::with_capacity((W * 4) as usize);
    for x in 0..W {
        let hue = (x as f32 / (W - 1) as f32) * 360.0;
        let rgb = hsv_to_rgb(hue, 1.0, 1.0);
        row_bytes.push((rgb.r * 255.0).round() as u8);
        row_bytes.push((rgb.g * 255.0).round() as u8);
        row_bytes.push((rgb.b * 255.0).round() as u8);
        row_bytes.push(255);
    }
    for _ in 0..H {
        data.extend_from_slice(&row_bytes);
    }
    Pixels::from_rgba(W, H, data)
}
