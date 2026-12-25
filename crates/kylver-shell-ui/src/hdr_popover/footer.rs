// SPDX-License-Identifier: MIT

//! Footer Reset/Delete/Save bar, shadowed-scope menu, shared button, and backdrop helpers.

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, resolve_panel_radius, scale_text_style};
use rune::{Color, Cursor, El, Tx, col, el, row, spacer, text};

use super::state::HdrPopoverState;

pub(super) fn footer_bar(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let snap = &state.snapshot;
    let has_saved = snap.resolved_window.matched_rule_id.is_some();
    let can_delete = has_saved && snap.can_delete_saved_rule;
    let can_open_save = snap.target_window_id.is_some();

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
    buttons = buttons.child(spacer()).child(small_action_btn(
        "hdr-btn-save-toggle",
        if state.save_menu_open {
            "Save ▴"
        } else {
            "Save for App ▾"
        },
        true,
        can_open_save,
        look,
        style,
        HdrPopoverState::toggle_save_menu,
    ));

    let mut footer = col().key("hdr-footer").w_full().gap(6.0).child(buttons);
    if state.save_menu_open {
        footer = footer.child(save_scope_menu(state, look, style));
    }
    let wrapper_hint = matches!(
        snap.target_app_id.trim().to_ascii_lowercase().as_str(),
        "wine" | "steam" | "electron"
    );
    if wrapper_hint {
        footer = footer.child(
            text("Generic wrapper app — prefer Save for Window.")
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(c.text_muted),
        );
    }
    footer
}

fn save_scope_menu(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let scopes = [
        ("hdr-save-app-global", "App (All Monitors)", "app", false),
        ("hdr-save-app-output", "App (This Monitor)", "app", true),
        (
            "hdr-save-win-global",
            "Window (All Monitors)",
            "window",
            false,
        ),
        (
            "hdr-save-win-output",
            "Window (This Monitor)",
            "window",
            true,
        ),
    ];
    let mut menu = col()
        .key("hdr-save-menu")
        .w_full()
        .padding(6.0)
        .gap(4.0)
        .radius(resolve_panel_radius(look.round(8.0), style.corner_radius))
        .fill(look.fill.muted)
        .border(1.0, kit.alpha(c.std_border, c.std_border.a * 0.55))
        .on_background_press(|_s: &mut HdrPopoverState, tx: &mut Tx| {
            tx.live_only();
        });
    let mut any_disabled = false;
    for (key, label, scope, output_scoped) in scopes {
        let enabled = state.can_save_scope(scope, output_scoped);
        any_disabled |= !enabled;
        let btn = el()
            .key(key)
            .role("button")
            .label(label)
            .w_full()
            .h(26.0)
            .px(8.0)
            .radius(resolve_panel_radius(look.round(5.0), style.corner_radius))
            .items_center()
            .child(
                text(label)
                    .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                    .color(if enabled { c.text_base } else { c.text_muted }),
            );
        let btn = if enabled {
            btn.hover_fill(c.hover)
                .press_fill(c.pressed)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut HdrPopoverState| {
                    let _ = s.save_window_hdr(scope, output_scoped);
                })
        } else {
            btn.disabled(true)
        };
        menu = menu.child(btn);
    }
    if any_disabled {
        menu = menu.child(
            text("Shadowed scope disabled — use Save for Window, This Monitor, or edit parent.")
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(c.text_muted),
        );
    }
    menu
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
        .h(26.0)
        .px(10.0)
        .center()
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
                .color(ink),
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
