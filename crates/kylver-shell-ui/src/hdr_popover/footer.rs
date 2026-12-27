// SPDX-License-Identifier: MIT

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, resolve_panel_radius, scale_text_style};
use rune::{Color, Cursor, El, Tx, col, el, row, spacer, text};

use super::save_colors::{MIN_TEXT_CONTRAST, SaveMenuColors, ensure_contrast, save_menu_colors};
use super::state::{HdrPopoverState, HdrSaveScope, SAVE_MENU_KEY, SAVE_TOGGLE_KEY};

#[derive(Clone, Copy)]
struct FooterTheme<'a> {
    look: &'a KylverLook,
    style: PanelStyle,
    colors: &'a SaveMenuColors,
}

impl FooterTheme<'_> {
    fn scale(&self) -> f32 {
        self.style.font_scale.max(1.0)
    }

    fn radius(&self, base: f32) -> f32 {
        resolve_panel_radius(self.look.round(base), self.style.corner_radius)
    }
}

pub(super) fn footer_bar(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let snap = &state.snapshot;
    let has_saved = snap.resolved_window.matched_rule_id.is_some();
    let can_delete = has_saved && snap.can_delete_saved_rule;
    let can_open_save = snap.target_window_id.is_some();
    let colors = save_menu_colors(look);
    let theme = FooterTheme {
        look,
        style,
        colors: &colors,
    };

    let mut buttons = row()
        .key("hdr-footer-actions")
        .w_full()
        .gap(6.0)
        .items_center()
        .child(small_action_btn(
            "hdr-btn-reset",
            "Reset",
            false,
            can_open_save,
            look,
            style,
            |s| {
                let _ = s.reset_window(false);
            },
        ));
    if has_saved {
        buttons = buttons.child(small_action_btn(
            "hdr-btn-delete-rule",
            "Delete Saved Rule",
            false,
            can_delete,
            look,
            style,
            |s| {
                let _ = s.reset_window(true);
            },
        ));
    }
    buttons = buttons
        .child(spacer())
        .child(save_toggle_btn(state, can_open_save, theme));

    let mut footer = col().key("hdr-footer").w_full().gap(6.0).child(buttons);
    if state.save_menu_open {
        footer = footer.child(save_scope_menu(state, theme));
    }
    let wrapper_hint = matches!(
        snap.target_app_id.trim().to_ascii_lowercase().as_str(),
        "wine" | "steam" | "electron"
    );
    if wrapper_hint {
        let note_ink = ensure_contrast(
            c.text_muted,
            &[c.text_base, c.text_strong],
            &[colors.card_bg],
            MIN_TEXT_CONTRAST,
        );
        footer = footer.child(
            text("Generic wrapper app — prefer Save for Window.")
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(note_ink),
        );
    }
    footer
}

fn save_toggle_border(enabled: bool, focused: bool, theme: FooterTheme<'_>) -> (f32, Color) {
    let c = &theme.look.kit.c;
    if !enabled {
        (
            1.0,
            theme.look.kit.alpha(c.std_border, c.std_border.a * 0.55),
        )
    } else if focused {
        (2.0, theme.colors.save_btn_focus_border)
    } else {
        (1.0, theme.colors.save_btn_border)
    }
}

fn save_toggle_btn(state: &HdrPopoverState, enabled: bool, theme: FooterTheme<'_>) -> El {
    let kit = &theme.look.kit;
    let scale = theme.scale();
    let open = state.save_menu_open;
    let label = if open { "Save" } else { "Save for App" };
    let chevron = if open {
        IconName::ChevronUp
    } else {
        IconName::ChevronDown
    };
    let fill = if enabled {
        theme.colors.save_btn_fill
    } else {
        theme.look.fill.muted
    };
    let ink = if enabled {
        theme.colors.save_btn_text
    } else {
        kit.c.text_muted
    };
    let (border_w, border_col) =
        save_toggle_border(enabled, state.save_button_focused && !open, theme);
    let btn = row()
        .key(SAVE_TOGGLE_KEY)
        .role("button")
        .label(label)
        .h((26.0 * scale).round())
        .px(10.0)
        .gap(4.0)
        .center()
        .shrink()
        .min_w(0.0)
        .radius(theme.radius(6.0))
        .fill(fill)
        .border(border_w, border_col)
        .no_focus_ring()
        .child(
            text(label)
                .font(scale_text_style(
                    kit.ty.small_medium,
                    theme.style.font_scale,
                ))
                .color(ink)
                .min_w(0.0)
                .truncate(),
        )
        .child(icon_el(chevron, (13.0 * scale).round(), ink));
    if enabled {
        btn.focusable(true)
            .hover_fill(theme.colors.save_btn_hover_fill)
            .press_fill(kit.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut HdrPopoverState, tx: &mut Tx| {
                s.toggle_save_menu_with_tx(tx);
            })
    } else {
        btn.disabled(true)
    }
}

fn save_scope_menu(state: &HdrPopoverState, theme: FooterTheme<'_>) -> El {
    let kit = &theme.look.kit;
    let mut menu = col()
        .key(SAVE_MENU_KEY)
        .motion(rune::Spring::NONE)
        .role("menu")
        .label("Save HDR Profile Scope")
        .w_full()
        .padding(5.0)
        .gap(1.0)
        .radius(theme.radius(8.0))
        .fill(theme.colors.menu_bg)
        .border(1.0, theme.colors.menu_border)
        .on_background_press(|_s: &mut HdrPopoverState, tx: &mut Tx| {
            tx.live_only();
        });
    let mut any_disabled = false;
    for scope in HdrSaveScope::ALL {
        let enabled = state.can_save_scope(scope.scope_arg(), scope.output_scoped());
        let focused = enabled && state.save_menu_focused_scope == Some(scope);
        any_disabled |= !enabled;
        menu = menu.child(save_scope_row(scope, (enabled, focused), theme));
    }
    if any_disabled {
        menu = menu.child(
            text("Shadowed scope disabled — use Save for Window, This Monitor, or edit parent.")
                .font(scale_text_style(kit.ty.small, theme.style.font_scale))
                .color(theme.colors.hint_text)
                .px(4.0)
                .pt(2.0),
        );
    }
    menu.child(
        el().w_full()
            .py(2.0)
            .child(el().w_full().h(1.0).fill(theme.colors.divider)),
    )
    .child(save_menu_esc_hint(theme))
}

fn scope_row_inks(enabled: bool, focused: bool, colors: &SaveMenuColors) -> (Color, Color) {
    if !enabled {
        (colors.row_text_disabled, colors.row_text_disabled)
    } else if focused {
        (colors.row_text_focus, colors.row_meta_focus)
    } else {
        (colors.row_text, colors.row_meta)
    }
}

fn save_scope_row(scope: HdrSaveScope, flags: (bool, bool), theme: FooterTheme<'_>) -> El {
    let (enabled, focused) = flags;
    let kit = &theme.look.kit;
    let scale = theme.scale();
    let icon = match scope {
        HdrSaveScope::AppGlobal | HdrSaveScope::AppOutput => IconName::Blocks,
        HdrSaveScope::WindowGlobal | HdrSaveScope::WindowOutput => IconName::AppWindow,
    };
    let (target_ink, meta_ink) = scope_row_inks(enabled, focused, theme.colors);
    let (fill, border_col) = if focused {
        (theme.colors.row_focus_fill, theme.colors.row_focus_border)
    } else {
        (Color::TRANSPARENT, Color::TRANSPARENT)
    };
    let item = row()
        .key(scope.key())
        .motion(rune::Spring::NONE)
        .role("menuitem")
        .label(scope.a11y_label())
        .w_full()
        .min_h((26.0 * scale).round())
        .px(10.0)
        .py(2.0)
        .gap(8.0)
        .items_center()
        .radius(theme.radius(6.0))
        .fill(fill)
        .border(2.0, border_col)
        .no_focus_ring()
        .child(icon_el(icon, (14.0 * scale).round(), target_ink))
        .child(
            text(scope.target_label())
                .font(scale_text_style(
                    kit.ty.small_medium,
                    theme.style.font_scale,
                ))
                .color(target_ink)
                .min_w(0.0)
                .truncate(),
        )
        .child(spacer())
        .child(
            text(scope.monitor_label())
                .font(scale_text_style(kit.ty.small, theme.style.font_scale))
                .color(meta_ink)
                .min_w(0.0)
                .truncate(),
        );
    if enabled {
        let hover = if focused {
            theme.colors.row_focus_fill
        } else {
            kit.c.hover
        };
        item.focusable(true)
            .hover_fill(hover)
            .press_fill(kit.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut HdrPopoverState| {
                let _ = s.save_window_hdr(scope.scope_arg(), scope.output_scoped());
            })
    } else {
        item.disabled(true)
    }
}

fn save_menu_esc_hint(theme: FooterTheme<'_>) -> El {
    let kit = &theme.look.kit;
    let scale = theme.scale();
    let keycap = row()
        .key("hdr-save-esc-keycap")
        .motion(rune::Spring::NONE)
        .min_h((18.0 * scale).round())
        .px(5.0)
        .center()
        .radius(theme.radius(3.0))
        .fill(theme.colors.keycap_fill)
        .border(1.0, theme.colors.keycap_border)
        .a11y_hidden()
        .child(
            text("Esc")
                .font(scale_text_style(
                    kit.ty.small_medium,
                    theme.style.font_scale,
                ))
                .color(theme.colors.keycap_text)
                .a11y_hidden(),
        );
    row()
        .key("hdr-save-esc-hint")
        .motion(rune::Spring::NONE)
        .w_full()
        .px(6.0)
        .py(1.0)
        .gap(6.0)
        .items_center()
        .label("Escape: Back to Save")
        .child(keycap)
        .child(
            text("Back to Save")
                .font(scale_text_style(kit.ty.small, theme.style.font_scale))
                .color(theme.colors.hint_text)
                .min_w(0.0)
                .truncate()
                .a11y_hidden(),
        )
}

pub(super) fn small_action_btn(
    key: &'static str,
    label: &str,
    accent: bool,
    enabled: bool,
    look: &KylverLook,
    style: PanelStyle,
    on_press: impl Fn(&mut HdrPopoverState) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let scale = style.font_scale.max(1.0);
    let r = resolve_panel_radius(look.round(6.0), style.corner_radius);
    let fill = if accent && enabled {
        kit.alpha(c.bg_accent, 0.22)
    } else {
        look.fill.muted
    };
    let ink = if !enabled {
        c.text_muted
    } else if accent {
        c.text_accent
    } else {
        c.text_base
    };
    let btn = el()
        .key(key)
        .role("button")
        .label(label)
        .h((26.0 * scale).round())
        .px(10.0)
        .center()
        .shrink()
        .min_w(0.0)
        .radius(r)
        .fill(fill)
        .border(
            1.0,
            if accent && enabled {
                kit.alpha(c.bg_accent, 0.55)
            } else {
                kit.alpha(c.std_border, c.std_border.a * 0.55)
            },
        )
        .child(
            text(label)
                .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                .color(ink)
                .min_w(0.0)
                .truncate(),
        );
    if enabled {
        btn.hover_fill(if accent {
            kit.alpha(c.bg_accent, 0.30)
        } else {
            c.hover
        })
        .press_fill(c.pressed)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
    } else {
        btn.disabled(true)
    }
}

pub(super) fn section_divider(look: &KylverLook) -> El {
    let c = &look.kit.c;
    el().w_full()
        .h(1.0)
        .fill(look.kit.alpha(c.std_border, c.std_border.a * 0.55))
}

pub(super) fn transparent_backdrop() -> El {
    el().key("hdr-popover-backdrop")
        .motion(rune::Spring::NONE)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color::TRANSPARENT)
        .on_press(HdrPopoverState::request_close)
}
