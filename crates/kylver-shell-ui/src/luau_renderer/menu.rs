// SPDX-License-Identifier: MIT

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

    fn shows_accent_bar(&self) -> bool {
        self.checked && self.subtitle.is_some_and(|s| !s.is_empty())
    }

    const fn is_highlighted(&self) -> bool {
        self.checked && !self.danger && !self.disabled
    }

    fn foreground(&self, look: &KylverLook) -> Color {
        if self.disabled {
            look.kit.c.text_faint
        } else if self.danger {
            look.text_danger
        } else if self.checked {
            look.text_strong
        } else {
            look.text_base
        }
    }

    fn leading_icon(&self, look: &KylverLook, fg: Color) -> Option<El> {
        let icon = self.icon?;
        let icon_fg = if self.is_highlighted() {
            look.text_accent
        } else {
            fg
        };
        Some(render_inline_glyph(icon, 15.0, icon_fg))
    }

    fn trailing_el(&self, ctx: &RenderViewCtx<'_>, label: &str) -> El {
        let look = ctx.look;
        let tr_fg = if self.is_highlighted() {
            look.text_strong
        } else {
            look.text_muted
        };
        text(label)
            .font(scale_text_style(
                look.kit.ty.small,
                ctx.panel_style.font_scale,
            ))
            .color(tr_fg)
    }

    fn content(&self, ctx: &RenderViewCtx<'_>, key: &str, trailing: Option<&str>) -> El {
        let fg = self.foreground(ctx.look);
        let accent_w = if self.shows_accent_bar() { 3.0 } else { 0.0 };
        let mut content = row()
            .grow(1.0)
            .min_w(0.0)
            .py(6.0)
            .pl(10.0 - accent_w)
            .pr(10.0)
            .gap(8.0)
            .items_center();
        if let Some(icon) = self.leading_icon(ctx.look, fg) {
            content = content.child(icon);
        }
        content = content.child(self.texts(ctx, fg));
        if let Some(tr) = trailing {
            content = content.child(self.trailing_el(ctx, tr));
        }
        if self.check_column {
            content = content.child(self.check_slot(key, fg));
        }
        content
    }

    fn element(&self, ctx: &RenderViewCtx<'_>, key: &str, trailing_owned: Option<String>) -> El {
        let look = ctx.look;
        let row_radius = resolve_panel_radius(look.round(6.0), ctx.panel_style.corner_radius);
        let show_accent_bar = self.shows_accent_bar();
        let hover = if self.danger {
            look.kit.c.danger.bg
        } else {
            look.kit.c.hover
        };
        let cursor = if self.disabled {
            Cursor::Default
        } else {
            Cursor::Pointer
        };
        let mut item = row()
            .key(key)
            .role("menuitem")
            .label(self.label)
            .w_full()
            .min_h(30.0)
            .items_stretch()
            .radius(row_radius)
            .hover_fill(hover)
            .press_fill(look.kit.c.pressed)
            .cursor(cursor);
        if self.checked {
            item = item.fill(look.fill.highlight);
        }
        if show_accent_bar {
            item = item.child(
                el().w(3.0)
                    .corners([row_radius, 0.0, 0.0, row_radius])
                    .fill(look.border_accent),
            );
        }
        item.child(self.content(ctx, key, trailing_owned.as_deref()))
    }

    fn texts(&self, ctx: &RenderViewCtx<'_>, fg: Color) -> El {
        let look = ctx.look;
        let sub_fg = if self.is_highlighted() {
            look.text_base
        } else {
            look.text_muted
        };
        let mut texts = col().grow(1.0).min_w(0.0).gap(1.0).child(
            text(self.label)
                .font(scale_text_style(
                    look.kit.ty.ui_compact,
                    ctx.panel_style.font_scale,
                ))
                .color(fg)
                .truncate(),
        );
        if let Some(sub) = self.subtitle.filter(|s| !s.is_empty()) {
            texts = texts.child(
                text(sub)
                    .font(scale_text_style(
                        look.kit.ty.small,
                        ctx.panel_style.font_scale,
                    ))
                    .color(sub_fg)
                    .truncate(),
            );
        }
        texts
    }
}
