// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::color::Rgba;
use kylver_core::desktop_widgets::mesh::MeshGrid;
use kylver_kit::{IconName, KylverLook, icon_el};
use kylver_luau::desktop::{
    DesktopNode, DesktopNodeKind, DesktopPaint, DesktopScene, SceneTrackState, StrokeSpec,
};
use kylver_shell_core::ComponentHost;
use rune::{Color, El, Shape, SurfaceFit, TextStyle, canvas_with, col, el, row, text};

use super::fixture::WallpaperBackdrop;
use super::raster::{MeshTileCache, MeshTileRequest};

const CHECKER_TILE_PX: f32 = 16.0;

#[derive(Clone, Copy)]
pub struct SceneRenderOpts<'a> {
    pub look: &'a KylverLook,
    pub cache: &'a MeshTileCache,
    pub tracks: &'a SceneTrackState,
    pub now_ms: u64,
    pub scale: f32,
    pub frozen: bool,
    pub show_hit_regions: bool,
    pub show_mesh_points: bool,
}

#[must_use]
pub fn wallpaper_backdrop_el(backdrop: WallpaperBackdrop, look: &KylverLook) -> El {
    let base = el().key("desktop-wallpaper").w_full().h_full();
    match backdrop {
        WallpaperBackdrop::Midnight => base.fill(Color::srgba_u8(16, 26, 40, 255)),
        WallpaperBackdrop::Dusk => base.fill(Color::srgba_u8(42, 34, 58, 255)),
        WallpaperBackdrop::Light => base.fill(Color::srgba_u8(226, 232, 240, 255)),
        WallpaperBackdrop::Solid => base.fill(look.bg_base),
        WallpaperBackdrop::Checker => checker_backdrop(),
    }
}

fn checker_backdrop() -> El {
    canvas_with(|[w, h], _scale| checker_shape(w, h))
        .key("desktop-wallpaper")
        .w_full()
        .h_full()
        .fill(Color::srgba_u8(30, 36, 44, 255))
}

fn is_positive_canvas(w: f32, h: f32) -> bool {
    w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0
}

#[must_use]
pub fn checker_shape(w: f32, h: f32) -> Shape {
    if !is_positive_canvas(w, h) {
        return Shape::new();
    }
    let light = Color::srgba_u8(46, 54, 66, 255);
    let mut shape = Shape::new().view_box(w, h);
    let cols = (w / CHECKER_TILE_PX).ceil() as usize;
    let rows = (h / CHECKER_TILE_PX).ceil() as usize;
    for r in 0..rows {
        let y0 = r as f32 * CHECKER_TILE_PX;
        let y1 = (y0 + CHECKER_TILE_PX).min(h);
        for c in 0..cols {
            if (r + c).is_multiple_of(2) {
                continue;
            }
            let x0 = c as f32 * CHECKER_TILE_PX;
            let x1 = (x0 + CHECKER_TILE_PX).min(w);
            shape = shape.fill(vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]], light);
        }
    }
    shape
}

#[must_use]
pub fn lower_desktop_scene(scene: &DesktopScene, opts: SceneRenderOpts<'_>) -> El {
    let root_box = scene.root.box_rect.unwrap_or([0.0, 0.0, 320.0, 320.0]);
    let mut stage = el()
        .key("desktop-scene-root")
        .size(root_box[2].max(1.0), root_box[3].max(1.0))
        .child(lower_node(&scene.root, opts));

    if opts.show_hit_regions {
        stage = add_hit_region_overlays(stage, scene, opts.look);
    }
    if opts.show_mesh_points {
        stage = add_mesh_point_overlays(stage, &scene.root, opts);
    }
    stage
}

fn lower_node(node: &DesktopNode, opts: SceneRenderOpts<'_>) -> El {
    let opacity = opts
        .tracks
        .sample_opacity(&node.key, opts.now_ms, opts.frozen)
        .unwrap_or(node.opacity)
        .clamp(0.0, 1.0);
    let mut elem = match &node.kind {
        DesktopNodeKind::Scene { children }
        | DesktopNodeKind::Group { children }
        | DesktopNodeKind::Stack { children, .. } => lower_container(node, children, opts),
        DesktopNodeKind::Row {
            gap,
            padding,
            children,
            ..
        } => lower_flex_row(node, (*gap, *padding), children, opts),
        DesktopNodeKind::Column {
            gap,
            padding,
            children,
            ..
        } => lower_flex_col(node, (*gap, *padding), children, opts),
        _ => lower_leaf_node(node, opacity, opts),
    };
    if opacity < 0.999 && !opacity_applied_in_leaf(&node.kind) {
        elem = elem.opacity(opacity);
    }
    if node.clip {
        elem = elem.clip_rounded(0.0);
    }
    elem
}

fn opacity_applied_in_leaf(kind: &DesktopNodeKind) -> bool {
    matches!(
        kind,
        DesktopNodeKind::Circle { .. } | DesktopNodeKind::Rect { .. }
    )
}

fn lower_flex_row(
    node: &DesktopNode,
    spacing: (f32, f32),
    children: &[DesktopNode],
    opts: SceneRenderOpts<'_>,
) -> El {
    let mut r = row()
        .key(node.key.clone())
        .gap(spacing.0)
        .padding(spacing.1);
    for child in children {
        r = r.child(lower_node(child, opts));
    }
    apply_box(r, node.box_rect)
}

fn lower_flex_col(
    node: &DesktopNode,
    spacing: (f32, f32),
    children: &[DesktopNode],
    opts: SceneRenderOpts<'_>,
) -> El {
    let mut c = col()
        .key(node.key.clone())
        .gap(spacing.0)
        .padding(spacing.1);
    for child in children {
        c = c.child(lower_node(child, opts));
    }
    apply_box(c, node.box_rect)
}

fn lower_leaf_node(node: &DesktopNode, opacity: f32, opts: SceneRenderOpts<'_>) -> El {
    match &node.kind {
        DesktopNodeKind::Rect { radius, fill, .. } => {
            lower_rect(node, (*radius, opacity), fill.as_ref(), opts)
        }
        DesktopNodeKind::Circle {
            cx, cy, r, fill, ..
        } => lower_circle(
            node,
            CircleDraw {
                cx: *cx,
                cy: *cy,
                r: *r,
                fill: fill.as_ref(),
                opacity,
            },
            opts,
        ),
        DesktopNodeKind::Text {
            x,
            y,
            text: content,
            size,
            color,
            align,
            ..
        } => lower_text(
            &node.key,
            TextDraw {
                pos: (*x, *y),
                content,
                size: *size,
                color: *color,
                align,
            },
            opts.look,
        ),
        DesktopNodeKind::Icon {
            name,
            x,
            y,
            size,
            color,
        } => el()
            .key(node.key.clone())
            .absolute(*x - *size * 0.5, *y - *size * 0.5)
            .size(*size, *size)
            .child(icon_el(map_icon(name), *size, to_rune_color(*color))),
        DesktopNodeKind::Button {
            label,
            pressed,
            disabled,
            ..
        } => lower_button(node, label, (*pressed, *disabled), opts),
        DesktopNodeKind::Polyline { points, stroke, .. } => {
            lower_polyline(&node.key, points, stroke.as_ref(), opts.look)
        }
        DesktopNodeKind::Arc { cx, cy, r, .. } => el()
            .key(node.key.clone())
            .absolute(*cx - *r, *cy - *r)
            .size(*r * 2.0, *r * 2.0)
            .radius(*r)
            .border(2.0, opts.look.accent),
        _ => apply_box(el().key(node.key.clone()), node.box_rect),
    }
}

fn lower_container(node: &DesktopNode, children: &[DesktopNode], opts: SceneRenderOpts<'_>) -> El {
    let mut box_el = apply_box(el().key(node.key.clone()), node.box_rect);
    for child in children {
        box_el = box_el.child(lower_node(child, opts));
    }
    box_el
}

fn apply_opt_opacity(el: El, opacity: f32) -> El {
    if opacity < 0.999 {
        el.opacity(opacity)
    } else {
        el
    }
}

fn lower_rect(
    node: &DesktopNode,
    style: (f32, f32),
    fill: Option<&DesktopPaint>,
    opts: SceneRenderOpts<'_>,
) -> El {
    let (radius, opacity) = style;
    let box_rect = node.box_rect.unwrap_or([0.0, 0.0, 64.0, 64.0]);
    let rect_el = apply_box(el().key(node.key.clone()), Some(box_rect)).radius(radius);
    let Some(paint) = fill else {
        return apply_opt_opacity(rect_el, opacity);
    };
    if let DesktopPaint::Mesh(grid) = paint {
        let sampled = sampled_mesh(&node.key, grid, opts);
        let req = MeshTileRequest {
            grid: &sampled,
            logical_size: (box_rect[2], box_rect[3]),
            scale: opts.scale,
            opacity,
            circle_mask: false,
        };
        return if let Some(px) = opts.cache.get_or_rasterize(req) {
            rect_el
                .clip_rounded(radius)
                .pixels_fit(&px, SurfaceFit::Stretch)
        } else {
            rect_el
        };
    }
    match paint_fallback_color(paint) {
        Some(c) => apply_opt_opacity(rect_el.fill(c), opacity),
        None => rect_el,
    }
}

fn paint_fallback_color(paint: &DesktopPaint) -> Option<Color> {
    match paint {
        DesktopPaint::Solid(c) => Some(to_rune_color(*c)),
        DesktopPaint::Linear { stops, .. }
        | DesktopPaint::Radial { stops, .. }
        | DesktopPaint::Conic { stops, .. } => stops.first().map(|s| to_rune_color(s.color)),
        DesktopPaint::Mesh(_) => None,
    }
}

struct CircleDraw<'a> {
    cx: f32,
    cy: f32,
    r: f32,
    fill: Option<&'a DesktopPaint>,
    opacity: f32,
}

fn lower_circle(node: &DesktopNode, draw: CircleDraw<'_>, opts: SceneRenderOpts<'_>) -> El {
    let diam = (draw.r * 2.0).max(1.0);
    let mut circle_el = el()
        .key(node.key.clone())
        .absolute(draw.cx - draw.r, draw.cy - draw.r)
        .size(diam, diam)
        .radius(draw.r);
    let Some(paint) = draw.fill else {
        return circle_el;
    };
    match paint {
        DesktopPaint::Solid(c) => {
            circle_el = circle_el.fill(to_rune_color(*c)).opacity(draw.opacity);
        }
        DesktopPaint::Mesh(grid) => {
            let sampled = sampled_mesh(&node.key, grid, opts);
            let req = MeshTileRequest {
                grid: &sampled,
                logical_size: (diam, diam),
                scale: opts.scale,
                opacity: draw.opacity,
                circle_mask: true,
            };
            if let Some(px) = opts.cache.get_or_rasterize(req) {
                circle_el = circle_el.pixels_fit(&px, SurfaceFit::Fit);
            }
        }
        DesktopPaint::Linear { stops, .. }
        | DesktopPaint::Radial { stops, .. }
        | DesktopPaint::Conic { stops, .. } => {
            if let Some(first) = stops.first() {
                circle_el = circle_el
                    .fill(to_rune_color(first.color))
                    .opacity(draw.opacity);
            }
        }
    }
    circle_el
}

struct TextDraw<'a> {
    pos: (f32, f32),
    content: &'a str,
    size: Option<f32>,
    color: Rgba,
    align: &'a str,
}

fn lower_text(key: &str, draw: TextDraw<'_>, look: &KylverLook) -> El {
    let font_size = draw.size.unwrap_or(14.0).max(6.0);
    let line_h = (font_size * 1.15).round();
    let est_w = (draw.content.chars().count().max(1) as f32 * font_size * 0.65).max(font_size);
    let left = match draw.align {
        "center" => draw.pos.0 - est_w * 0.5,
        "right" | "end" => draw.pos.0 - est_w,
        _ => draw.pos.0,
    };
    let top = draw.pos.1 - line_h * 0.5;
    let style = TextStyle {
        size: font_size,
        weight: 500.0,
        ..look.kit.ty.ui
    }
    .lh(line_h);
    el().key(key.to_owned())
        .absolute(left, top)
        .size(est_w, line_h)
        .center()
        .child(
            text(draw.content)
                .font(style)
                .color(to_rune_color(draw.color)),
        )
}

fn lower_button(
    node: &DesktopNode,
    label: &str,
    state: (bool, bool),
    opts: SceneRenderOpts<'_>,
) -> El {
    let (pressed, disabled) = state;
    let r = node.box_rect.unwrap_or([0.0, 0.0, 64.0, 32.0]);
    let mut btn = el()
        .key(node.key.clone())
        .role("button")
        .label(label)
        .focusable(!disabled)
        .absolute(r[0], r[1])
        .size(r[2].max(24.0), r[3].max(24.0))
        .radius(opts.look.kit.radius.md);
    if pressed {
        btn = btn.border(1.0, opts.look.kit.alpha(opts.look.border_accent, 0.45));
    }
    if !disabled {
        let node_key = node.key.clone();
        btn = btn.on_press(move |host: &mut ComponentHost| {
            let args = [node_key.clone()];
            let _ = host
                .component
                .on_command("desktop_activate", &args, &host.dispatcher);
        });
    }
    btn
}

fn lower_polyline(
    key: &str,
    points: &[[f32; 2]],
    stroke: Option<&StrokeSpec>,
    look: &KylverLook,
) -> El {
    let color = stroke
        .and_then(|s| paint_fallback_color(&s.color))
        .unwrap_or(look.accent);
    let width = stroke.map_or(2.0, |s| s.width.max(1.0));
    let pts = points.to_vec();
    canvas_with(move |[w, h], _scale| polyline_shape(w, h, &pts, (color, width)))
        .key(key.to_owned())
        .w_full()
        .h_full()
}

#[must_use]
pub fn polyline_shape(w: f32, h: f32, points: &[[f32; 2]], stroke: (Color, f32)) -> Shape {
    if !is_positive_canvas(w, h) || points.is_empty() {
        return Shape::new();
    }
    let (color, width) = stroke;
    let half = width * 0.5;
    let mut shape = Shape::new().view_box(w, h);
    if points.len() == 1 {
        let [px, py] = points[0];
        return shape.fill(
            vec![
                [px - half, py - half],
                [px + half, py - half],
                [px + half, py + half],
                [px - half, py + half],
            ],
            color,
        );
    }
    for seg in points.windows(2) {
        if let Some(quad) = segment_quad(seg[0], seg[1], half) {
            shape = shape.fill(quad, color);
        }
    }
    shape
}

fn segment_quad(a: [f32; 2], b: [f32; 2], half: f32) -> Option<Vec<[f32; 2]>> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = (dx * dx + dy * dy).sqrt();
    if !len.is_finite() || len <= 1e-4 {
        return None;
    }
    let nx = -dy / len * half;
    let ny = dx / len * half;
    Some(vec![
        [a[0] + nx, a[1] + ny],
        [b[0] + nx, b[1] + ny],
        [b[0] - nx, b[1] - ny],
        [a[0] - nx, a[1] - ny],
    ])
}

fn add_hit_region_overlays(mut stage: El, scene: &DesktopScene, look: &KylverLook) -> El {
    for hit in &scene.hit_rects {
        let [x, y, w, h] = hit.box_rect;
        let color = if hit.disabled {
            look.text_muted
        } else {
            look.accent
        };
        stage = stage.child(
            el().key(format!("desktop-hit-{}", hit.key))
                .absolute(x, y)
                .size(w.max(1.0), h.max(1.0))
                .fill(look.kit.alpha(color, 0.14))
                .border(1.0, color),
        );
    }
    stage
}

fn add_mesh_point_overlays(mut stage: El, node: &DesktopNode, opts: SceneRenderOpts<'_>) -> El {
    stage = render_node_mesh_points(stage, node, opts);
    for child in node_children(node).unwrap_or(&[]) {
        stage = add_mesh_point_overlays(stage, child, opts);
    }
    stage
}

fn render_node_mesh_points(mut stage: El, node: &DesktopNode, opts: SceneRenderOpts<'_>) -> El {
    let Some((bounds, grid)) = mesh_bounds_and_grid(node, opts) else {
        return stage;
    };
    let [bx, by, bw, bh] = bounds;
    for (idx, pt) in grid.points().iter().enumerate() {
        stage = stage.child(
            el().key(format!("desktop-mesh-pt-{}-{idx}", node.key))
                .absolute(bx + pt.x * bw - 4.0, by + pt.y * bh - 4.0)
                .size(8.0, 8.0)
                .radius(4.0)
                .fill(to_rune_color(pt.color))
                .border(1.5, Color::srgba_u8(255, 255, 255, 255)),
        );
    }
    stage
}

fn mesh_bounds_and_grid(
    node: &DesktopNode,
    opts: SceneRenderOpts<'_>,
) -> Option<([f32; 4], MeshGrid)> {
    match &node.kind {
        DesktopNodeKind::Circle {
            cx,
            cy,
            r,
            fill: Some(DesktopPaint::Mesh(grid)),
            ..
        } => Some((
            [cx - r, cy - r, r * 2.0, r * 2.0],
            sampled_mesh(&node.key, grid, opts),
        )),
        DesktopNodeKind::Rect {
            fill: Some(DesktopPaint::Mesh(grid)),
            ..
        } => node
            .box_rect
            .map(|b| (b, sampled_mesh(&node.key, grid, opts))),
        _ => None,
    }
}

fn sampled_mesh(key: &str, fallback: &MeshGrid, opts: SceneRenderOpts<'_>) -> MeshGrid {
    opts.tracks
        .meshes
        .get(key)
        .map_or_else(|| fallback.clone(), |t| t.sample(opts.now_ms, opts.frozen))
}

fn node_children(node: &DesktopNode) -> Option<&[DesktopNode]> {
    match &node.kind {
        DesktopNodeKind::Scene { children }
        | DesktopNodeKind::Group { children }
        | DesktopNodeKind::Row { children, .. }
        | DesktopNodeKind::Column { children, .. }
        | DesktopNodeKind::Stack { children, .. } => Some(children),
        _ => None,
    }
}

fn apply_box(elem: El, rect: Option<[f32; 4]>) -> El {
    match rect {
        Some([x, y, w, h]) => elem.absolute(x, y).size(w.max(1.0), h.max(1.0)),
        None => elem.w_full().h_full(),
    }
}

fn to_rune_color(c: Rgba) -> Color {
    let [r, g, b, a] = c.to_rgba8();
    Color::srgba_u8(r, g, b, a)
}

fn map_icon(name: &str) -> IconName {
    match name {
        "play" => IconName::Play,
        "pause" => IconName::Pause,
        "refresh" => IconName::Refresh,
        "warning" => IconName::Warning,
        _ => IconName::Code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaf_opacity_flag_prevents_double_opacity_on_rects_and_circles() {
        let rect_kind = DesktopNodeKind::Rect {
            radius: 4.0,
            fill: None,
            stroke: None,
        };
        let circle_kind = DesktopNodeKind::Circle {
            cx: 10.0,
            cy: 10.0,
            r: 10.0,
            fill: None,
            stroke: None,
        };
        assert!(opacity_applied_in_leaf(&rect_kind));
        assert!(opacity_applied_in_leaf(&circle_kind));
        assert!(segment_quad([0.0, 0.0], [10.0, 0.0], 1.0).is_some());
        assert!(segment_quad([5.0, 5.0], [5.0, 5.0], 1.0).is_none());
    }
}
