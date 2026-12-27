// SPDX-License-Identifier: MIT

use kylver_kit::panel_ui::{PanelGlyph, panel_hero_styled, panel_separator, scale_text_style};
use kylver_luau::{ScrollAxis, ViewNode};
use rune::el::ScrollSpec;
use rune::{El, TextStyle, col, el, row, spacer, text};

use super::{
    LuauHostTarget, NodeRenderCtx, finite_non_neg, finite_or, node_props, render_node_inner,
    resolve_color, resolve_named_icon,
};

// Custom controls such as picker cards have no text label field. Use their
// tooltip just like bar icon buttons, including passive marks in a dot rail.
const fn is_dot_only(children: &[ViewNode]) -> bool {
    matches!(children, [] | [ViewNode::Dot { .. }])
}

fn label_container(node: El, render: NodeRenderCtx<'_>, children: &[ViewNode]) -> El {
    let events = &render.props.events;
    let Some(label) = events.tooltip.as_deref().filter(|s| !s.trim().is_empty()) else {
        return node;
    };
    if events.on_press.is_some() {
        node.label(label)
    } else if is_dot_only(children) {
        node.role("img").label(label)
    } else {
        node
    }
}

pub(super) fn container<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let (mut container, children, suffix) = match node {
        ViewNode::Row { children, .. } => (row(), children, "r"),
        ViewNode::Col { children, .. } => (col(), children, "c"),
        ViewNode::Box { children, .. } => (col(), children, "b"),
        ViewNode::Scroll {
            axis,
            children,
            props,
        } => {
            let mut inner = match axis {
                ScrollAxis::Horizontal => row().scroll_x(),
                ScrollAxis::Vertical => col().scroll(ScrollSpec::default()),
                ScrollAxis::Both => col().scroll_xy(),
            }
            .min_h(0.0)
            .min_w(0.0);
            if let Some(gap) = props.style.gap {
                inner = inner.gap(finite_non_neg(gap, 0.0));
            }

            (inner, children, "sc")
        }
        _ => unreachable!("linear container"),
    };
    let NodeRenderCtx { ctx, path, .. } = render;
    for (idx, child) in children.iter().enumerate() {
        let child_path = format!("{path}.{suffix}{idx}");

        container = container.child(render_node_inner::<S>(child, ctx, &child_path));
    }

    let rendered = render.apply::<S>(label_container(container, render, children));
    wrap_if_vertical_scroll::<S>(rendered, render, node)
}

fn wrap_if_vertical_scroll<S: LuauHostTarget>(
    rendered: El,
    render: NodeRenderCtx<'_>,
    node: &ViewNode,
) -> El {
    if !matches!(
        node,
        ViewNode::Scroll {
            axis: ScrollAxis::Vertical,
            ..
        }
    ) {
        return rendered;
    }
    let scroll_key = render.key();
    let has_reserved_right = render
        .props
        .style
        .padding
        .is_some_and(|p| p.right.is_finite() && p.right >= 8.0);
    let placement = if !has_reserved_right && render.ctx.scroll_gutter_px > 0.0 {
        crate::luau_scroll::ScrollBarPlacement::gutter(render.ctx.scroll_gutter_px)
    } else {
        crate::luau_scroll::ScrollBarPlacement::INSIDE
    };
    let mut wrapped = crate::luau_scroll::wrap_vertical_scroll::<S>(
        rendered,
        &scroll_key,
        render.ctx.look,
        placement,
    );
    if render.props.style.width.is_none() {
        wrapped = wrapped.w_full();
    }
    if let Some(flex) = render
        .props
        .style
        .flex
        .filter(|f| f.is_finite() && *f >= 0.0)
    {
        wrapped = wrapped.grow(flex);
    }
    wrapped
}

pub(super) fn stack<S: LuauHostTarget>(render: NodeRenderCtx<'_>, children: &[ViewNode]) -> El {
    let NodeRenderCtx { ctx, path, .. } = render;

    let mut container = el();
    for (idx, child) in children.iter().enumerate() {
        let child_path = format!("{path}.s{idx}");
        let mut child_el = render_node_inner::<S>(child, ctx, &child_path);
        let style = &node_props(child).style;
        if style.x.is_some() || style.y.is_some() {
            let x = style.x.map_or(0.0, |v| finite_or(v, 0.0));
            let y = style.y.map_or(0.0, |v| finite_or(v, 0.0));
            child_el = child_el.absolute(x, y);
        }
        container = container.child(child_el);
    }
    render.apply::<S>(label_container(container, render, children))
}

pub(super) fn grid<S: LuauHostTarget>(
    render: NodeRenderCtx<'_>,
    columns: u32,
    gaps: (Option<f32>, Option<f32>),
    children: &[ViewNode],
) -> El {
    let NodeRenderCtx { ctx, path, props } = render;
    let (row_gap, col_gap) = gaps;

    let cols = columns.max(1) as usize;
    let r_gap = finite_non_neg(row_gap.or(props.style.gap).unwrap_or(6.0), 6.0);
    let c_gap = finite_non_neg(col_gap.or(props.style.gap).unwrap_or(6.0), 6.0);
    let mut grid_col = col().gap(r_gap);
    for (row_idx, chunk) in children.chunks(cols).enumerate() {
        let mut grid_row = row().w_full().gap(c_gap);
        for (col_idx, child) in chunk.iter().enumerate() {
            let child_path = format!("{path}.g{row_idx}_{col_idx}");
            let cell =
                el().grow(1.0)
                    .min_w(0.0)
                    .child(render_node_inner::<S>(child, ctx, &child_path));
            grid_row = grid_row.child(cell);
        }
        for _ in chunk.len()..cols {
            grid_row = grid_row.child(el().grow(1.0).min_w(0.0));
        }
        grid_col = grid_col.child(grid_row);
    }
    render.apply::<S>(grid_col)
}

fn section_header_el(
    (key, title): (&str, &str),
    color: rune::Color,
    trailing: Option<El>,
    font_scale: f32,
) -> El {
    let header = row()
        .key(key)
        .w_full()
        .py(2.0)
        .items_center()
        .child(
            text(title.to_ascii_uppercase())
                .font(scale_text_style(
                    TextStyle::new(10.5, 600.0).tracking(0.6),
                    font_scale,
                ))
                .color(color),
        )
        .child(spacer());
    trailing.into_iter().fold(header, El::child)
}

pub(super) fn heading<S: LuauHostTarget>(render: NodeRenderCtx<'_>, node: &ViewNode) -> El {
    let NodeRenderCtx { ctx, path, .. } = render;
    let look = ctx.look;
    match node {
        ViewNode::PanelHero {
            props: _,
            icon,
            icon_font_family: _,
            icon_size: _,
            title,
            subtitle,
            trailing,
        } => {
            let key = render.key();
            let glyph_owned = icon.as_deref();
            let panel_glyph = glyph_owned
                .map(|g| resolve_named_icon(g).map_or(PanelGlyph::NerdFont(g), PanelGlyph::Icon));
            let trailing_el = trailing
                .as_deref()
                .map(|t| render_node_inner::<S>(t, ctx, &format!("{path}.trailing")));
            let hero = panel_hero_styled(
                &key,
                panel_glyph,
                title,
                subtitle.as_deref(),
                trailing_el,
                look,
                ctx.panel_style,
            );
            render.apply::<S>(hero)
        }
        ViewNode::SectionHeader {
            props,
            title,
            trailing,
        } => {
            let key = render.key();
            let trailing_el = trailing
                .as_deref()
                .map(|t| render_node_inner::<S>(t, ctx, &format!("{path}.trailing")));
            let color = props
                .style
                .color
                .as_deref()
                .map_or(look.kit.c.text_muted, |tok| resolve_color(tok, look));
            let header = section_header_el(
                (&key, title),
                color,
                trailing_el,
                ctx.panel_style.font_scale,
            );
            render.apply::<S>(header)
        }
        ViewNode::Separator { props: _, vertical } => {
            let sep = if *vertical {
                el().w(1.0).h_full().fill(look.border_subtle)
            } else {
                panel_separator(look)
            };
            render.apply::<S>(sep)
        }

        _ => unreachable!("panel heading or separator"),
    }
}
