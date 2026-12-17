// SPDX-License-Identifier: MIT

//! Labelled bar pills and compact icon slots.

use crate::bar::chrome::{
    BarGlyph, BarIconButtonSpec, BarSlotKind, bar_icon_button_el, bar_status_icon_el,
};
use kylver_kit::fonts::active_nerd_font_family;
use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::panel_ui::scale_text_style;
use kylver_luau::{BarSlotKind as LuauBarSlotKind, ViewNode};
use rune::{Color, Cursor, El, Family, TextStyle, row, text};

use super::content::map_font_weight;
use super::{LuauHostTarget, NodeRenderCtx, events, resolve_color, resolve_named_icon};

struct BarButton<'a> {
    glyph: Option<&'a str>,
    svg: Option<&'a str>,
    active: bool,
    color: Option<&'a str>,
    read_only: bool,
}

pub(super) fn render_bar_icon_button<S: LuauHostTarget>(
    render: NodeRenderCtx<'_>,
    node: &ViewNode,
) -> El {
    let ViewNode::BarIconButton {
        glyph,
        svg,
        slot,
        active,
        opacity,
        color,
        label,
        ..
    } = node
    else {
        unreachable!("bar icon button")
    };
    let key = render.key();
    let button = BarButton {
        glyph: glyph.as_deref(),
        svg: svg.as_deref(),
        active: *active,
        color: color.as_deref(),
        read_only: *slot == LuauBarSlotKind::Status
            && !events::has_press_action(&render.props.events),
    };
    let mut btn = if let Some(label) = label.as_deref().filter(|s| !s.is_empty()) {
        button.pill(render, &key, label)
    } else {
        button.icon(render, &key, *slot)
    };

    if let Some(op) = opacity.filter(|v| v.is_finite()) {
        btn = btn.opacity(op.clamp(0.0, 1.0));
    }

    render.apply::<S>(btn)
}

impl BarButton<'_> {
    fn pill(&self, render: NodeRenderCtx<'_>, key: &str, lbl: &str) -> El {
        let NodeRenderCtx { ctx, props, .. } = render;
        let look = ctx.look;
        let Self { color, active, .. } = *self;

        let fg = color
            .map(|tok| resolve_color(tok, look))
            .unwrap_or(if active {
                look.text_accent
            } else {
                look.text_base
            });
        let bg = if active {
            look.fill.highlight
        } else {
            Color::TRANSPARENT
        };
        let pill = row()
            .key(key)
            .items_center()
            .gap(5.0)
            .px(7.0)
            .h(ctx.bar_metrics.bar_thickness(ctx.bar_edge))
            .radius(look.round(6.0))
            .fill(bg);
        let pill = if self.read_only {
            pill.role("status")
                .label(props.events.tooltip.as_deref().unwrap_or(lbl))
        } else {
            pill.role("button")
                .label(lbl)
                .hover_fill(look.kit.c.hover)
                .press_fill(look.kit.c.pressed)
                .cursor(Cursor::Pointer)
        };

        let pill = self.add_icon(pill, fg);

        let mut font = look.kit.ty.ui_compact;
        if let Some(size) = props.style.font_size.filter(|s| s.is_finite() && *s > 0.0) {
            font.size = size.clamp(6.0, 200.0);
        }
        if let Some(weight) = props.style.font_weight {
            font.weight = map_font_weight(weight);
        }
        pill.child(
            text(lbl)
                .font(scale_text_style(font, ctx.panel_style.font_scale))
                .color(fg),
        )
    }

    fn add_icon(&self, mut pill: El, fg: Color) -> El {
        let Self { svg, glyph, .. } = *self;

        if let Some(svg_id) = svg
            && let Some(name) = resolve_named_icon(svg_id)
        {
            pill = pill.child(icon_el(name, 14.0, fg));
        } else if let Some(g) = glyph {
            if let Some(name) = resolve_named_icon(g) {
                pill = pill.child(icon_el(name, 14.0, fg));
            } else {
                pill = pill.child(
                    text(g)
                        .font(
                            TextStyle::new(13.0, 400.0)
                                .family(Family::Named(active_nerd_font_family())),
                        )
                        .color(fg),
                );
            }
        }

        pill
    }

    fn icon(&self, render: NodeRenderCtx<'_>, key: &str, slot: LuauBarSlotKind) -> El {
        let NodeRenderCtx { ctx, props, .. } = render;
        let look = ctx.look;
        let Self {
            svg,
            glyph,
            active,
            color,
            read_only,
        } = *self;

        let chrome_slot = match slot {
            LuauBarSlotKind::Icon => BarSlotKind::Icon,
            LuauBarSlotKind::Status => BarSlotKind::Status,
        };

        let bar_glyph = if let Some(g) = svg.or(glyph) {
            resolve_named_icon(g).map_or(BarGlyph::NerdFont(g), BarGlyph::Lucide)
        } else {
            BarGlyph::Lucide(IconName::Info)
        };

        // A widget can cap its font glyph and optical canvas without shrinking the hit slot.
        let mut metrics = ctx.bar_metrics;
        let font_limit = props.style.font_size.filter(|s| s.is_finite() && *s > 0.0);
        if let (BarGlyph::NerdFont(_), Some(size)) = (bar_glyph, font_limit) {
            metrics.icon_font = metrics.icon_font.min(size);
            metrics.icon_canvas = metrics.icon_canvas.min(size);
        }

        let build = if read_only {
            bar_status_icon_el
        } else {
            bar_icon_button_el
        };
        build(
            BarIconButtonSpec {
                key,
                a11y_label: props.events.tooltip.as_deref().unwrap_or(key),
                glyph: bar_glyph,
                slot: chrome_slot,
                bar_edge: ctx.bar_edge,
                active,
                icon_color: color.map(|tok| resolve_color(tok, look)),
                accent_color: None,
                metrics,
            },
            look,
        )
    }
}
