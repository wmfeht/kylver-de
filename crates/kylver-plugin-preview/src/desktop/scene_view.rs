// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::color::Rgba;
use kylver_core::desktop_widgets::mesh::MeshGrid;
use kylver_kit::{IconName, KylverLook, icon_el};
use kylver_luau::desktop::{
    DesktopNode, DesktopNodeKind, DesktopPaint, DesktopScene, SceneTrackState,
};
use rune::{Color, El, SurfaceFit, TextStyle, col, el, row, text};

use super::fixture::WallpaperBackdrop;
use super::raster::{MeshTileCache, MeshTileRequest};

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
    let dark = Color::srgba_u8(30, 36, 44, 255);
    let light = Color::srgba_u8(46, 54, 66, 255);
    el().key("desktop-wallpaper")
        .w_full()
        .h_full()
        .fill(dark)
        .child(
            el().pin(Some(0.0), Some(0.0), Some(50.0), Some(50.0))
                .fill(light),
        )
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
    if opacity < 0.999 && !matches!(node.kind, DesktopNodeKind::Circle { .. }) {
        elem = elem.opacity(opacity);
    }
    if node.clip {
        elem = elem.clip_rounded(0.0);
    }
    elem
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
            lower_rect(node, *radius, fill.as_ref(), opts)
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
        DesktopNodeKind::Button { label, pressed, .. } => lower_button(node, label, *pressed, opts),
        DesktopNodeKind::Polyline { points, .. } => lower_polyline(node, points, opts.look),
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

fn lower_rect(
    node: &DesktopNode,
    radius: f32,
    fill: Option<&DesktopPaint>,
    opts: SceneRenderOpts<'_>,
) -> El {
    let box_rect = node.box_rect.unwrap_or([0.0, 0.0, 64.0, 64.0]);
    let mut rect_el = apply_box(el().key(node.key.clone()), Some(box_rect)).radius(radius);
    if let Some(paint) = fill {
        match paint {
            DesktopPaint::Solid(c) => rect_el = rect_el.fill(to_rune_color(*c)),
            DesktopPaint::Mesh(grid) => {
                let sampled = sampled_mesh(&node.key, grid, opts);
                let req = MeshTileRequest {
                    grid: &sampled,
                    logical_size: (box_rect[2], box_rect[3]),
                    scale: opts.scale,
                    opacity: node.opacity,
                    circle_mask: false,
                };
                if let Some(px) = opts.cache.get_or_rasterize(req) {
                    rect_el = rect_el
                        .clip_rounded(radius)
                        .pixels_fit(&px, SurfaceFit::Stretch);
                }
            }
            DesktopPaint::Linear { stops, .. }
            | DesktopPaint::Radial { stops, .. }
            | DesktopPaint::Conic { stops, .. } => {
                if let Some(first) = stops.first() {
                    rect_el = rect_el.fill(to_rune_color(first.color));
                }
            }
        }
    }
    rect_el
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

fn lower_button(node: &DesktopNode, label: &str, pressed: bool, opts: SceneRenderOpts<'_>) -> El {
    let r = node.box_rect.unwrap_or([0.0, 0.0, 64.0, 32.0]);
    let mut btn = el()
        .key(node.key.clone())
        .role("button")
        .label(label)
        .focusable(true)
        .absolute(r[0], r[1])
        .size(r[2].max(24.0), r[3].max(24.0))
        .radius(opts.look.kit.radius.md);
    if pressed {
        btn = btn.border(1.0, opts.look.kit.alpha(opts.look.border_accent, 0.45));
    }
    btn
}

fn lower_polyline(node: &DesktopNode, points: &[[f32; 2]], look: &KylverLook) -> El {
    let mut container = el().key(node.key.clone()).w_full().h_full();
    for (idx, p) in points.iter().enumerate() {
        container = container.child(
            el().key(format!("{}-pt-{idx}", node.key))
                .absolute(p[0] - 2.0, p[1] - 2.0)
                .size(4.0, 4.0)
                .radius(2.0)
                .fill(look.accent),
        );
    }
    container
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
