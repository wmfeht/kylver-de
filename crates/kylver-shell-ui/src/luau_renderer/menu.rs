// SPDX-License-Identifier: MIT

//! Menu row selection, trailing labels and press handling.

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    MenuRowSpec, PanelGlyph, menu_row_styled, resolve_panel_radius, scale_text_style,
};
use kylver_luau::ViewNode;
use rune::{Color, Cursor, El, col, el, row, text};

use super::events::ControlPress;
use super::{
    LuauHostTarget, NodeRenderCtx, RenderViewCtx, render_inline_glyph, resolve_named_icon,
};

pub(super) fn menu_row<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let ViewNode::MenuRow {
        label,
        subtitle,
        icon,
        trailing_text,
        checked,
        checkable,
        has_submenu,
        disabled,
        danger,
        ..
    } = node
    else {
        unreachable!("MenuRow node")
    };
    let ctx = render.ctx;
    let subtitle = subtitle.as_deref();
    let icon = icon.as_deref();
    let trailing_text = trailing_text.as_deref();
    let checked = *checked;
    let has_submenu = *has_submenu;
    let disabled = *disabled;
    let danger = *danger;

    let look = ctx.look;
    let key = render.key();

    let press = ControlPress::new(render);

    let trailing_owned = trailing_label(trailing_text, has_submenu);
    let check_column = needs_check_column(icon, trailing_text, checked, *checkable);
    let detailed = subtitle.is_some() || danger;
    if detailed || check_column {
        let spec = DetailedRow {
            label,
            subtitle,
            icon,
            checked,
            danger,
            disabled,
            check_column,
        };
        let item = spec.element(ctx, &key, trailing_owned);
        return render.style_control::<S>(press.attach::<S>(item, disabled), &key);
    }

    let glyph =
        icon.map(|g| resolve_named_icon(g).map_or(PanelGlyph::NerdFont(g), PanelGlyph::Icon));
    let row_el = menu_row_styled::<S>(
        MenuRowSpec {
            key: &key,
            label,
            trailing: trailing_owned.as_deref(),
            glyph,
            selected: checked,
            disabled,
        },
        look,
        ctx.panel_style,
        move |_s: &mut S| {
            if !disabled {
                press.dispatch();
            }
        },
    );
    render.style_control::<S>(row_el, &key)
}

fn needs_check_column(
    icon: Option<&str>,
    trailing_text: Option<&str>,
    checked: bool,
    checkable: bool,
) -> bool {
    // Align badges on explicit choices, not plain shortcuts such as tray Back.
    // Older serialized rows can still be checked without a checkable flag.
    let choice_badge = checkable && trailing_text.is_some();
    icon.is_none() && (checked || choice_badge)
}

fn trailing_label(label: Option<&str>, has_submenu: bool) -> Option<String> {
    match (label, has_submenu) {
        (Some(t), true) => Some(format!("{t} ›")),
        (Some(t), false) => Some(t.to_owned()),
        (None, true) => Some("›".to_owned()),
        (None, false) => None,
    }
}

struct DetailedRow<'a> {
    label: &'a str,
    subtitle: Option<&'a str>,
    icon: Option<&'a str>,
    checked: bool,
    danger: bool,
    disabled: bool,
    check_column: bool,
}

impl DetailedRow<'_> {
    fn check_slot(&self, key: &str, fg: Color) -> El {
        const SIZE: f32 = 14.0;
        if self.checked {
            icon_el(IconName::Check, SIZE, fg).key(format!("{key}-check"))
        } else {
            el().w(SIZE)
        }
    }

    fn foreground(&self, look: &KylverLook) -> Color {
        let Self {
            disabled,
            danger,
            checked,
            ..
        } = *self;

        if disabled {
            look.kit.c.text_faint
        } else if danger {
            look.text_danger
        } else if checked {
            look.text_accent
        } else {
            look.text_base
        }
    }

    fn element(&self, ctx: &RenderViewCtx<'_>, key: &str, trailing_owned: Option<String>) -> El {
        let Self {
            label,
            icon,
            checked,
            danger,
            disabled,
            ..
        } = *self;
        let look = ctx.look;
        let fg = self.foreground(look);

        let mut item = row()
            .key(key)
            .role("menuitem")
            .label(label)
            .w_full()
            .min_h(30.0)
            .px(10.0)
            .py(6.0)
            .gap(8.0)
            .items_center()
            .radius(resolve_panel_radius(
                look.round(6.0),
                ctx.panel_style.corner_radius,
            ))
            .hover_fill(if danger {
                look.kit.c.danger.bg
            } else {
                look.kit.c.hover
            })
            .press_fill(look.kit.c.pressed)
            .cursor(if disabled {
                Cursor::Default
            } else {
                Cursor::Pointer
            });
        if checked {
            item = item.fill(look.fill.highlight);
        }
        if let Some(g) = icon {
            item = item.child(render_inline_glyph(g, 15.0, fg));
        }

        item = item.child(self.texts(ctx, fg));

        if let Some(tr) = trailing_owned {
            item = item.child(
                text(&tr)
                    .font(scale_text_style(
                        look.kit.ty.small,
                        ctx.panel_style.font_scale,
                    ))
                    .color(look.text_muted),
            );
        }

        if self.check_column {
            item = item.child(self.check_slot(key, fg));
        }
        item
    }

    fn texts(&self, ctx: &RenderViewCtx<'_>, fg: Color) -> El {
        let Self {
            label, subtitle, ..
        } = *self;
        let look = ctx.look;

        let mut texts = col().grow(1.0).min_w(0.0).gap(1.0).child(
            text(label)
                .font(scale_text_style(
                    look.kit.ty.ui_compact,
                    ctx.panel_style.font_scale,
                ))
                .color(fg)
                .truncate(),
        );
        if let Some(sub) = subtitle
            && !sub.is_empty()
        {
            texts = texts.child(
                text(sub)
                    .font(scale_text_style(
                        look.kit.ty.small,
                        ctx.panel_style.font_scale,
                    ))
                    .color(look.text_muted)
                    .truncate(),
            );
        }

        texts
    }
}
