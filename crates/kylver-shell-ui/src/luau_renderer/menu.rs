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

const MIN_TEXT_CONTRAST: f32 = 4.5;
const MIN_ICON_CONTRAST: f32 = 3.0;
const SELECTED_ROW_FILL_ALPHA: f32 = 0.14;
const TRAILING_CHECK_GAP: f32 = 12.0;

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.040_45 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn composite_srgb_over(fg: Color, bg: Color) -> Color {
    let a = fg.a.clamp(0.0, 1.0);
    let blend = |f: f32, b: f32| {
        let out_srgb = linear_to_srgb(f) * a + linear_to_srgb(b) * (1.0 - a);
        srgb_to_linear(out_srgb)
    };
    Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

fn contrast_ratio(a: Color, b: Color) -> f32 {
    let lum = |c: Color| {
        0.2126 * c.r.clamp(0.0, 1.0) + 0.7152 * c.g.clamp(0.0, 1.0) + 0.0722 * c.b.clamp(0.0, 1.0)
    };
    let (hi, lo) = {
        let (la, lb) = (lum(a), lum(b));
        if la >= lb { (la, lb) } else { (lb, la) }
    };
    (hi + 0.05) / (lo + 0.05)
}

fn readable_checked_foreground(look: &KylverLook, row_bg: Color) -> Color {
    for candidate in [
        look.text_strong,
        look.text_accent,
        look.kit.c.text_inverse,
        Color::WHITE,
        Color::BLACK,
    ] {
        if contrast_ratio(candidate, row_bg) >= MIN_TEXT_CONTRAST {
            return candidate;
        }
    }
    look.text_strong
}

fn readable_checked_accent(look: &KylverLook, row_bg: Color, fallback: Color) -> Color {
    if contrast_ratio(look.text_accent, row_bg) >= MIN_ICON_CONTRAST {
        look.text_accent
    } else {
        fallback
    }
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

    fn checked_fill(&self, look: &KylverLook) -> Color {
        look.kit.alpha(look.accent, SELECTED_ROW_FILL_ALPHA)
    }

    const fn is_highlighted(&self) -> bool {
        self.checked && !self.danger && !self.disabled
    }

    fn checked_row_bg(&self, look: &KylverLook) -> Color {
        let panel_bg = composite_srgb_over(look.bg_overlay, look.bg_base);
        composite_srgb_over(self.checked_fill(look), panel_bg)
    }

    fn foreground(&self, look: &KylverLook) -> Color {
        if self.disabled {
            look.kit.c.text_faint
        } else if self.danger {
            look.text_danger
        } else if self.checked {
            readable_checked_foreground(look, self.checked_row_bg(look))
        } else {
            look.text_base
        }
    }

    fn trailing_color(&self, look: &KylverLook, fg: Color) -> Color {
        if self.disabled {
            look.kit.c.text_faint
        } else if self.checked {
            fg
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

    fn check_color(&self, look: &KylverLook, fg: Color) -> Color {
        if self.is_highlighted() {
            readable_checked_accent(look, self.checked_row_bg(look), fg)
        } else {
            fg
        }
    }

    fn trailing_slot(
        &self,
        ctx: &RenderViewCtx<'_>,
        (key, trailing): (&str, Option<&str>),
        fg: Color,
    ) -> Option<El> {
        let look = ctx.look;
        let check_fg = self.check_color(look, fg);
        let Some(tr) = trailing else {
            return self.check_column.then(|| self.check_slot(key, check_fg));
        };
        let tr_el = text(tr)
            .font(scale_text_style(
                look.kit.ty.small,
                ctx.panel_style.font_scale,
            ))
            .color(self.trailing_color(look, fg));
        if self.check_column {
            Some(
                row()
                    .gap(TRAILING_CHECK_GAP)
                    .items_center()
                    .child(tr_el)
                    .child(self.check_slot(key, check_fg)),
            )
        } else {
            Some(tr_el)
        }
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
        if let Some(slot) = self.trailing_slot(ctx, (key, trailing), fg) {
            content = content.child(slot);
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
        if !self.disabled {
            item = item
                .focusable(true)
                .focus_ring(2.0, -2.0, look.kit.c.border_focus);
        }
        if self.checked {
            item = item.fill(self.checked_fill(look));
        }
        if show_accent_bar {
            item = item
                .clip_rounded(row_radius)
                .child(el().w(3.0).fill(look.border_accent));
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
        let mut label_style = scale_text_style(look.kit.ty.ui_compact, ctx.panel_style.font_scale);
        if self.checked && !self.disabled {
            label_style.weight = label_style.weight.max(600.0);
        }
        let mut texts = col()
            .grow(1.0)
            .min_w(0.0)
            .gap(1.0)
            .child(text(self.label).font(label_style).color(fg).truncate());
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

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_tokens::bundled_presets;

    #[test]
    fn checked_row_foreground_meets_wcag_aa_across_bundled_presets() {
        for preset in bundled_presets() {
            let look = KylverLook::from_tokens(&preset);
            let panel_bg = composite_srgb_over(look.bg_overlay, look.bg_base);
            let fill = look.kit.alpha(look.accent, SELECTED_ROW_FILL_ALPHA);
            let row_bg = composite_srgb_over(fill, panel_bg);
            let fg = readable_checked_foreground(&look, row_bg);
            let ratio = contrast_ratio(fg, row_bg);
            assert!(
                ratio >= MIN_TEXT_CONTRAST,
                "preset `{}` checked row contrast {ratio:.2}:1 below {MIN_TEXT_CONTRAST}:1",
                preset.name
            );
            let check = readable_checked_accent(&look, row_bg, fg);
            let check_ratio = contrast_ratio(check, row_bg);
            assert!(
                check_ratio >= MIN_ICON_CONTRAST,
                "preset `{}` checked row check contrast {check_ratio:.2}:1 below {MIN_ICON_CONTRAST}:1",
                preset.name
            );
        }
    }
}
