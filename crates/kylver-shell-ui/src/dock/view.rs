// SPDX-License-Identifier: MIT

use crate::lock_screen::ensure_hue_contrast;
use kylver_kit::{IconName, KylverLook, panel_ui::apply_panel_card_border};
use kylver_shell_core::{TOOLTIP_MAX_WIDTH, tooltip_text_style};
use rune::{Align, Color, Cx, El, el, text};

use super::{
    model::{Action, Item, Target},
    state::{Area, Dock, HEIGHT, Layout, PAD, ROW},
};

fn surface(area: Area, look: &KylverLook) -> El {
    let radius = look.panel_corner_radius(look.round(14.));
    let base = el()
        .absolute(area.x, area.y)
        .size(area.w, area.h)
        .radius(radius)
        .fill(look.transparency.panel_fill(look.bg_overlay));
    let border = look.transparency.frosted_border(look.border_base);
    let card = apply_panel_card_border(
        base,
        (1., border),
        Some(&look.effects),
        look.active_panel_decoration(),
    );
    look.apply_panel_effects(card)
}

fn icon(dock: &Dock, item: &Item, size: f32) -> El {
    let look = &dock.look;
    match item.target {
        Target::Launcher => look.icon_el(IconName::LayoutGrid, size * 0.8, look.text_accent),
        Target::Trash => look.icon_el(IconName::Trash, size * 0.8, look.text_base),
        Target::App(_) | Target::Window(_) => {
            dock.catalog
                .borrow()
                .icon((&item.app, item.icon.as_deref()), size, look)
        }
    }
}

fn artwork(dock: &Dock, index: usize, slot: f32) -> El {
    let item = &dock.items[index];
    let hovered = dock.hover == Some(index);
    let look = &dock.look;
    let size = if hovered && look.animations {
        44_f32
    } else {
        40.
    };
    let maximum = (slot - 4.).max(1.);
    if matches!(item.target, Target::Window(_)) {
        let side = 32_f32.min(maximum);
        return el()
            .size(side, side)
            .center()
            .fill(look.transparency.panel_fill(look.bg_raised))
            .border(1., look.border_base)
            .radius(look.round(5.))
            .child(icon(dock, item, side * 0.75));
    }
    icon(dock, item, size.min(maximum))
}

fn marker(item: &Item, slot: f32, look: &KylverLook) -> El {
    let (w, h, color) = if item.urgent {
        (8., 4., look.text_warning)
    } else if item.focused {
        (16., 4., look.accent)
    } else if item.running {
        (4., 4., look.text_base)
    } else if matches!(item.target, Target::Window(_)) {
        (16., 2., look.text_base)
    } else {
        return el();
    };
    el().absolute((slot - w) / 2., HEIGHT - 10.)
        .size(w, h)
        .radius(h / 2.)
        .fill(color)
        .a11y_hidden()
}

fn tile(dock: &Dock, layout: Layout, i: usize) -> El {
    let item = &dock.items[i];
    let x = layout.item_x(i) - layout.shelf.x;
    let mut tile = el()
        .key(format!("dock-{:?}", item.target))
        .role("button")
        .label(item.label.clone())
        .absolute(x, 0.)
        .size(layout.slot, HEIGHT)
        .a11y_selected(item.focused);
    let hovered = dock.hover == Some(i);
    let highlight = if hovered {
        dock.look.kit.c.hover
    } else {
        Color::TRANSPARENT
    };
    let backdrop = el()
        .absolute(2., 4.)
        .size(layout.slot - 4., HEIGHT - 8.)
        .radius(dock.look.round(9.))
        .fill(highlight)
        .a11y_hidden();
    let center = el()
        .absolute(0., 0.)
        .size(layout.slot, HEIGHT - 4.)
        .center()
        .child(artwork(dock, i, layout.slot));
    tile = tile
        .child(backdrop)
        .child(center)
        .child(marker(item, layout.slot, &dock.look));
    if hovered && let Some(after) = dock.drop_after() {
        let edge = if after { layout.slot - 1. } else { -1. };
        tile = tile.child(
            el().absolute(edge, 12.)
                .size(2., HEIGHT - 24.)
                .radius(1.)
                .fill(dock.look.accent)
                .a11y_hidden(),
        );
    }
    tile
}

fn shelf(dock: &Dock, layout: Layout) -> El {
    let mut bar = surface(layout.shelf, &dock.look)
        .key("dock-shelf")
        .role("toolbar")
        .label("Dock");
    if let Some(rule) = layout.rule {
        let x = layout.item_x(rule) - layout.shelf.x - PAD;
        bar = bar.child(
            el().absolute(x, 16.)
                .size(1., 32.)
                .fill(dock.look.border_base),
        );
    }
    for index in layout.range.0..layout.range.1 {
        bar = bar.child(tile(dock, layout, index));
    }
    bar
}

fn label(name: &str, color: Color, look: &KylverLook) -> El {
    text(name)
        .w_full()
        .min_w(0.)
        .font(kylver_kit::panel_ui::scale_text_style(
            look.kit.ty.ui_compact,
            look.font_scale(),
        ))
        .color(color)
        .ellipsis("…")
}

pub(super) fn menu_ink(look: &KylverLook, preferred: Color) -> Color {
    ensure_hue_contrast(look, preferred, &[look.bg_overlay, look.bg_elevated], 4.5)
}

fn menu(dock: &Dock, layout: Layout, menu: &super::state::Menu) -> El {
    let look = &dock.look;
    let item = &dock.items[menu.anchor];
    let count = dock.visible_rows(menu.anchor);
    let area = layout.popup(menu.anchor, count);
    let mut panel = surface(area, look)
        .key("dock-menu")
        .role("menu")
        .label(item.label.clone());
    let focus = ensure_hue_contrast(
        look,
        look.text_accent,
        &[look.bg_overlay, look.bg_elevated],
        3.,
    );
    for (index, row) in item.rows.iter().enumerate().skip(menu.first).take(count) {
        let color = if matches!(row.action, Action::Close(_)) {
            look.text_danger
        } else {
            look.text_strong
        };
        let mut button = el()
            .absolute(PAD, PAD + (index - menu.first) as f32 * ROW)
            .size(area.w - 2. * PAD, ROW)
            .role("menuitem")
            .a11y_selected(menu.selected == Some(index))
            .label(row.label.clone())
            .center()
            .px(PAD);
        if menu.selected == Some(index) {
            button = button
                .fill(look.transparency.panel_fill(look.bg_elevated))
                .border(1., focus)
                .radius(look.round(5.));
        }
        panel = panel.child(button.child(label(&row.label, menu_ink(look, color), look)));
    }
    panel
}

pub fn view(dock: &Dock, _cx: &mut Cx<Dock>) -> El {
    let layout = dock.layout();
    let root = el().w_full().h_full().child(shelf(dock, layout));
    if let Some(active) = &dock.menu {
        return root.child(menu(dock, layout, active));
    }
    let message = dock
        .error
        .as_deref()
        .or_else(|| dock.hover.map(|i| dock.items[i].label.as_str()));
    let Some(message) = message else { return root };
    root.child(tooltip(dock, layout, message))
}

fn tooltip(dock: &Dock, layout: Layout, message: &str) -> El {
    let look = &dock.look;
    let font = tooltip_text_style(look.font_scale(), Some(&look.families.sans));
    let palette = crate::tooltip::resolve_tooltip_palette(look);
    let line = message.replace(['\r', '\n'], " ");
    let (width, height) = rune::text::measure(&line, &[], font, None);
    let anchor = dock.hover.unwrap_or(layout.range.0);
    let area = layout.above(
        anchor,
        (width.ceil() + 2. * PAD + 2.).min(TOOLTIP_MAX_WIDTH),
        height.ceil() + 8.,
    );
    el().key("dock-tooltip")
        .role("tooltip")
        .label(line.clone())
        .absolute(area.x, area.y)
        .size(area.w, area.h)
        .radius(look.round(5.))
        .fill(palette.bg)
        .center()
        .px(PAD)
        .child(
            text(&line)
                .w_full()
                .min_w(0.)
                .font(font)
                .color(palette.fg)
                .align(Align::Center)
                .ellipsis("…"),
        )
}
