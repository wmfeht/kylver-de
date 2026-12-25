// SPDX-License-Identifier: MIT

use kylver_kit::look::KylverLook;
use rune::{Cursor, El, Tx, col, row, spacer, text};

use super::pinned::{pinned_column, pinned_meta_label};
use super::tree::{folder_back_button, menu_column};
use super::{RenderMode, muted_pill_fill, radius_px, scaled_font};
use crate::start_menu::state::{HomeFocus, StartMenuState};

pub(super) fn compact_home_body(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    let active_pane = match state.home_focus {
        HomeFocus::Menu => menu_column(state, look, mode, true),
        HomeFocus::Pinned => pinned_column(state, look, mode, true),
    };
    col()
        .key("startmenu-home-body")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(compact_pane_header(state, look, mode))
        .child(active_pane)
}

fn compact_pane_header(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    let trailing = match state.home_focus {
        HomeFocus::Menu if mode == RenderMode::Interactive && state.is_in_subfolder() => {
            Some(folder_back_button(state, look))
        }
        HomeFocus::Menu => None,
        HomeFocus::Pinned => Some(pinned_meta_label(state, look)),
    };
    let mut header = super::column_header(look)
        .px(12.0)
        .gap(8.0)
        .child(pane_switch(state, look, mode))
        .child(spacer());
    if let Some(trailing) = trailing {
        header = header.child(trailing);
    }
    header
}

struct PaneTab {
    key: &'static str,
    label: &'static str,
    active: bool,
    disabled: bool,
    target: HomeFocus,
}

impl PaneTab {
    fn render(self, look: &KylverLook, mode: RenderMode) -> El {
        let kit = &look.kit;
        let fill = if self.active {
            look.bg_elevated
        } else {
            rune::Color::TRANSPARENT
        };
        let ink = if self.disabled {
            kit.c.text_weak
        } else if self.active {
            kit.c.text_strong
        } else {
            kit.c.text_muted
        };
        let mut tab = row()
            .key(self.key)
            .role("tab")
            .label(self.label)
            .a11y_selected(self.active)
            .disabled(self.disabled)
            .px(10.0)
            .py(4.0)
            .items_center()
            .radius(radius_px(look, 4.0))
            .fill(fill)
            .child(
                text(self.label)
                    .font(scaled_font(
                        look,
                        if self.active {
                            kit.ty.small_medium
                        } else {
                            kit.ty.small
                        },
                    ))
                    .color(ink),
            );
        if self.active {
            tab = tab.border(1.0, kit.c.border_focus);
        }
        if mode == RenderMode::Interactive && !self.disabled {
            let target = self.target;
            tab = tab
                .hover(kit.c.hover)
                .focus_ring(2.0, -2.0, kit.c.border_focus)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut StartMenuState, tx: &mut Tx| {
                    s.switch_home_focus(target, Some(tx));
                });
        }
        tab
    }
}

fn pane_switch(state: &StartMenuState, look: &KylverLook, mode: RenderMode) -> El {
    let pins_empty = state.pinned_tiles.is_empty();
    let browse = PaneTab {
        key: "startmenu-pane-browse",
        label: "Browse",
        active: state.home_focus == HomeFocus::Menu,
        disabled: false,
        target: HomeFocus::Menu,
    };
    let pinned = PaneTab {
        key: "startmenu-pane-pinned",
        label: "Pinned",
        active: state.home_focus == HomeFocus::Pinned,
        disabled: pins_empty,
        target: HomeFocus::Pinned,
    };

    row()
        .key("startmenu-pane-switch")
        .role("tablist")
        .label("Launcher panes")
        .px(2.0)
        .py(2.0)
        .gap(2.0)
        .items_center()
        .radius(radius_px(look, 6.0))
        .fill(muted_pill_fill(look))
        .border(1.0, look.kit.c.border_muted)
        .child(browse.render(look, mode))
        .child(pinned.render(look, mode))
}
