// SPDX-License-Identifier: MIT

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use kylver_core::desktop_widgets::color::Rgba;
use kylver_core::desktop_widgets::mesh::MAX_RASTER_DIM;
use kylver_kit::look::KylverLook;
use kylver_luau::desktop::{
    DesktopNode, DesktopNodeKind, DesktopPaint, DesktopScene, EaseKind, InteractiveKind,
    TrackLoopDirection,
};
use kylver_protocol::desktop_widgets::{
    DesktopDrawRangeRecord, DesktopMeshRecord, DesktopSceneHeader, DesktopSceneRevision,
    DesktopTrackRecord, DesktopWidgetRecord, DrawRangeKind, MAX_MESHES_PER_WIDGET,
    TRACK_FLAG_ALTERNATE, TRACK_FLAG_REVERSE, TrackEasingWire, TrackKindWire, TrackPropertyKind,
    WIDGET_FLAG_INTERACTIVE, WIDGET_FLAG_PRIVATE, WIDGET_FLAG_VISIBLE, WireRect,
};
use rune::Color;

use super::scene_lower_mesh::{
    CachedMeshTile, CpuMeshTileCache, MeshWireRequest, TileRasterRequest, mesh_paint_to_wire,
};
use super::theme_util::rgba_to_rune_color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoweringPath {
    Accelerated,
    StaticCompat,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoweredHitRecord {
    pub key: String,
    pub kind: InteractiveKind,
    pub rect: [f32; 4],
    pub label: String,
    pub disabled: bool,
    pub pressed: bool,
    pub tooltip: Option<String>,
    pub outline_color: Option<Color>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccessibleWidgetAction {
    pub key: String,
    pub label: String,
    pub role: &'static str,
    pub disabled: bool,
    pub pressed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoweredTextItem {
    pub key: String,
    pub x: f32,
    pub y: f32,
    pub text: String,
    pub font_family: String,
    pub size_px: f32,
    pub align: String,
    pub tabular: bool,
    pub color: Color,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoweredDesktopScene {
    pub path: LoweringPath,
    pub revision: DesktopSceneRevision,
    pub texts: Vec<LoweredTextItem>,
    pub hits: Vec<LoweredHitRecord>,
    pub accessible_actions: Vec<AccessibleWidgetAction>,
    pub compat_tiles: Vec<(String, CachedMeshTile)>,
}

pub struct LowerSceneInput<'a> {
    pub scene: &'a DesktopScene,
    pub look: &'a KylverLook,
    pub widget_slot: u16,
    pub placement_id: &'a str,
    pub scene_seq: u64,
    pub generation: u64,
    pub bounds: [f32; 4],
    pub z_order: i32,
    pub opacity: f32,
    pub interactive: bool,
    pub private: bool,
    pub focused_key: Option<&'a str>,
    pub hovered_key: Option<&'a str>,
    pub pressed_key: Option<&'a str>,
    pub path: LoweringPath,
}

pub fn lower_desktop_scene(
    input: &LowerSceneInput<'_>,
    tile_cache: Option<&mut CpuMeshTileCache>,
) -> Result<LoweredDesktopScene, String> {
    let mut ctx = LowerBuilder {
        input,
        meshes: Vec::new(),
        tracks: Vec::new(),
        draw_ranges: Vec::new(),
        texts: Vec::new(),
        hits: Vec::new(),
        accessible_actions: Vec::new(),
        compat_tiles: Vec::new(),
        tile_cache,
        rune_cursor: 0,
    };
    let root_rect = WireRect::new(0.0, 0.0, input.bounds[2].max(0.0), input.bounds[3].max(0.0));
    let placement_rect = WireRect::new(
        input.bounds[0],
        input.bounds[1],
        input.bounds[2].max(0.0),
        input.bounds[3].max(0.0),
    );
    ctx.visit_node(&input.scene.root, root_rect, 1.0)?;
    ctx.finish(placement_rect)
}

struct HitSpec<'a> {
    key: &'a str,
    kind: InteractiveKind,
    label: &'a str,
    disabled: bool,
    pressed: bool,
    rect: WireRect,
}

struct PaintSpec<'a> {
    key: &'a str,
    paint: Option<&'a DesktopPaint>,
    rect: WireRect,
    radius: f32,
    opacity: f32,
}

struct TextSpec<'a> {
    key: &'a str,
    x: f32,
    y: f32,
    text: &'a str,
    font: Option<&'a str>,
    size: Option<f32>,
    align: &'a str,
    color: Rgba,
    tabular: bool,
}

struct LowerBuilder<'a, 'b> {
    input: &'a LowerSceneInput<'a>,
    meshes: Vec<DesktopMeshRecord>,
    tracks: Vec<DesktopTrackRecord>,
    draw_ranges: Vec<DesktopDrawRangeRecord>,
    texts: Vec<LoweredTextItem>,
    hits: Vec<LoweredHitRecord>,
    accessible_actions: Vec<AccessibleWidgetAction>,
    compat_tiles: Vec<(String, CachedMeshTile)>,
    tile_cache: Option<&'b mut CpuMeshTileCache>,
    rune_cursor: u32,
}

impl LowerBuilder<'_, '_> {
    fn finish(self, root_rect: WireRect) -> Result<LoweredDesktopScene, String> {
        let mut flags = WIDGET_FLAG_VISIBLE;
        if self.input.interactive {
            flags |= WIDGET_FLAG_INTERACTIVE;
        }
        if self.input.private {
            flags |= WIDGET_FLAG_PRIVATE;
        }
        let mesh_count =
            u32::try_from(self.meshes.len()).map_err(|_| "mesh count overflow".to_owned())?;
        let track_count =
            u32::try_from(self.tracks.len()).map_err(|_| "track count overflow".to_owned())?;
        let draw_range_count = u32::try_from(self.draw_ranges.len())
            .map_err(|_| "draw range count overflow".to_owned())?;
        let widget = DesktopWidgetRecord {
            placement_slot: self.input.widget_slot,
            placement_id_hash: stable_hash(self.input.placement_id),
            bounds: root_rect,
            z_order: self.input.z_order,
            opacity: self.input.opacity.clamp(0.0, 1.0),
            flags,
            draw_range_start: 0,
            draw_range_len: draw_range_count,
            clip_depth: 1,
        };
        let revision = DesktopSceneRevision {
            header: DesktopSceneHeader {
                scene_seq: self.input.scene_seq,
                generation: self.input.generation,
                resource_epoch: 1,
                widget_count: 1,
                mesh_count,
                track_count,
                draw_range_count,
            },
            widgets: vec![widget],
            meshes: self.meshes,
            tracks: self.tracks,
            draw_ranges: self.draw_ranges,
        };
        Ok(LoweredDesktopScene {
            path: self.input.path,
            revision,
            texts: self.texts,
            hits: self.hits,
            accessible_actions: self.accessible_actions,
            compat_tiles: self.compat_tiles,
        })
    }

    fn visit_node(
        &mut self,
        node: &DesktopNode,
        parent_rect: WireRect,
        parent_opacity: f32,
    ) -> Result<(), String> {
        let eff_opacity = (parent_opacity * node.opacity).clamp(0.0, 1.0);
        let raw_rect = node.box_rect.map_or(parent_rect, |b| {
            WireRect::new(b[0], b[1], b[2].max(0.0), b[3].max(0.0))
        });
        let rect = clip_rect(raw_rect, parent_rect);
        self.record_tracks(node);
        if let Some(children) = container_children(&node.kind) {
            let isolate = node.clip || eff_opacity < 0.999;
            return self.visit_container(isolate, (rect, eff_opacity), children);
        }
        self.visit_leaf(node, rect, eff_opacity)
    }

    fn visit_leaf(
        &mut self,
        node: &DesktopNode,
        rect: WireRect,
        eff_opacity: f32,
    ) -> Result<(), String> {
        match &node.kind {
            DesktopNodeKind::Rect { fill, radius, .. } => self.emit_paint(PaintSpec {
                key: &node.key,
                paint: fill.as_ref(),
                rect,
                radius: *radius,
                opacity: eff_opacity,
            }),
            DesktopNodeKind::Circle { r, fill, .. } => self.emit_paint(PaintSpec {
                key: &node.key,
                paint: fill.as_ref(),
                rect,
                radius: *r,
                opacity: eff_opacity,
            }),
            DesktopNodeKind::Text {
                x,
                y,
                text,
                font,
                size,
                align,
                color,
                tabular,
                ..
            } => {
                self.emit_text(
                    TextSpec {
                        key: &node.key,
                        x: *x,
                        y: *y,
                        text,
                        font: font.as_deref(),
                        size: *size,
                        align,
                        color: *color,
                        tabular: *tabular,
                    },
                    rect,
                    eff_opacity,
                );
                Ok(())
            }
            other => {
                if !self.try_record_interactive(node, (rect, eff_opacity)) {
                    self.push_rune_range(rect, eff_opacity);
                }
                let _ = other;
                Ok(())
            }
        }
    }

    fn emit_text(&mut self, spec: TextSpec<'_>, rect: WireRect, opacity: f32) {
        let font_family = spec
            .font
            .filter(|f| !f.trim().is_empty())
            .map_or_else(|| self.input.look.families.sans.clone(), str::to_owned);
        self.texts.push(LoweredTextItem {
            key: spec.key.to_owned(),
            x: spec.x,
            y: spec.y,
            text: spec.text.to_owned(),
            font_family,
            size_px: spec.size.unwrap_or(self.input.look.base_font_size).max(1.0),
            align: spec.align.to_owned(),
            tabular: spec.tabular,
            color: rgba_to_rune_color(spec.color),
        });
        self.push_rune_range(rect, opacity);
    }

    fn try_record_interactive(
        &mut self,
        node: &DesktopNode,
        (rect, eff_opacity): (WireRect, f32),
    ) -> bool {
        let is_control = matches!(
            node.kind,
            DesktopNodeKind::Button { .. }
                | DesktopNodeKind::Toggle { .. }
                | DesktopNodeKind::Slider { .. }
        );
        if !is_control {
            return false;
        }
        if !is_visible_hit(rect, eff_opacity) {
            return true;
        }
        let key = &node.key;
        let spec = match &node.kind {
            DesktopNodeKind::Button {
                label,
                disabled,
                pressed,
                ..
            } => HitSpec {
                key,
                kind: InteractiveKind::Button,
                label,
                disabled: *disabled,
                pressed: *pressed,
                rect,
            },
            DesktopNodeKind::Toggle {
                label,
                disabled,
                checked,
                ..
            } => HitSpec {
                key,
                kind: InteractiveKind::Toggle,
                label,
                disabled: *disabled,
                pressed: *checked,
                rect,
            },
            DesktopNodeKind::Slider {
                label, disabled, ..
            } => HitSpec {
                key,
                kind: InteractiveKind::Slider,
                label,
                disabled: *disabled,
                pressed: false,
                rect,
            },
            _ => return false,
        };
        self.record_hit(spec);
        true
    }

    fn visit_container(
        &mut self,
        isolate: bool,
        (rect, eff_opacity): (WireRect, f32),
        children: &[DesktopNode],
    ) -> Result<(), String> {
        if isolate {
            self.push_group_range(DrawRangeKind::GroupPush, rect, eff_opacity);
        }
        for child in children {
            self.visit_node(child, rect, eff_opacity)?;
        }
        if isolate {
            self.push_group_range(DrawRangeKind::GroupPop, rect, 1.0);
        }
        Ok(())
    }

    fn push_group_range(&mut self, kind: DrawRangeKind, rect: WireRect, opacity: f32) {
        self.draw_ranges.push(DesktopDrawRangeRecord {
            widget_slot: self.input.widget_slot,
            kind,
            start_index: 0,
            count: 0,
            opacity,
            clip_rect: rect,
            clip_radius: 0.0,
        });
    }

    fn emit_paint(&mut self, spec: PaintSpec<'_>) -> Result<(), String> {
        let Some(paint @ DesktopPaint::Mesh(grid)) = spec.paint else {
            if let Some(DesktopPaint::Solid(c)) = spec.paint {
                let _ = rgba_to_rune_color(*c);
            }
            self.push_rune_range(spec.rect, spec.opacity);
            return Ok(());
        };
        match self.input.path {
            LoweringPath::Accelerated => self.emit_mesh_wire(paint, &spec)?,
            LoweringPath::StaticCompat => self.emit_mesh_compat(grid, &spec)?,
        }
        Ok(())
    }

    fn emit_mesh_wire(&mut self, paint: &DesktopPaint, spec: &PaintSpec<'_>) -> Result<(), String> {
        if self.meshes.len() >= MAX_MESHES_PER_WIDGET {
            return Err(format!(
                "widget '{}' exceeded maximum of {MAX_MESHES_PER_WIDGET} meshes",
                self.input.placement_id
            ));
        }
        let mesh_index =
            u8::try_from(self.meshes.len()).map_err(|_| "mesh index overflow".to_owned())?;
        let wire_req = MeshWireRequest {
            widget_slot: self.input.widget_slot,
            mesh_index,
            bounds: spec.rect,
            clip_rect: spec.rect,
            clip_radius: spec.radius,
            opacity: spec.opacity,
        };
        if let Some(record) = mesh_paint_to_wire(paint, wire_req) {
            self.meshes.push(record);
            self.draw_ranges.push(DesktopDrawRangeRecord {
                widget_slot: self.input.widget_slot,
                kind: DrawRangeKind::Mesh,
                start_index: u32::from(mesh_index),
                count: 1,
                opacity: spec.opacity,
                clip_rect: spec.rect,
                clip_radius: spec.radius.max(0.0),
            });
        }
        Ok(())
    }

    fn emit_mesh_compat(
        &mut self,
        grid: &kylver_core::desktop_widgets::mesh::MeshGrid,
        spec: &PaintSpec<'_>,
    ) -> Result<(), String> {
        let w = (spec.rect.width.round().max(1.0) as u32).min(MAX_RASTER_DIM);
        let h = (spec.rect.height.round().max(1.0) as u32).min(MAX_RASTER_DIM);
        if let Some(cache) = self.tile_cache.as_deref_mut() {
            let tile = cache
                .get_or_rasterize(TileRasterRequest {
                    key: spec.key,
                    revision: self.input.scene_seq,
                    grid,
                    size: (w, h),
                    opacity: spec.opacity,
                })?
                .clone();
            self.compat_tiles.push((spec.key.to_owned(), tile));
        }
        self.push_rune_range(spec.rect, spec.opacity);
        Ok(())
    }

    fn push_rune_range(&mut self, rect: WireRect, opacity: f32) {
        let start = self.rune_cursor;
        self.rune_cursor = self.rune_cursor.saturating_add(1);
        self.draw_ranges.push(DesktopDrawRangeRecord {
            widget_slot: self.input.widget_slot,
            kind: DrawRangeKind::RuneRange,
            start_index: start,
            count: 1,
            opacity,
            clip_rect: rect,
            clip_radius: 0.0,
        });
    }

    fn record_hit(&mut self, spec: HitSpec<'_>) {
        let focused = self.input.focused_key == Some(spec.key);
        let hovered = self.input.hovered_key == Some(spec.key);
        let active_press = self.input.pressed_key == Some(spec.key);
        let outline_color = if focused {
            Some(self.input.look.border_accent)
        } else if hovered || active_press {
            Some(self.input.look.border_base)
        } else {
            None
        };
        let role = interactive_role(spec.kind);
        self.hits.push(LoweredHitRecord {
            key: spec.key.to_owned(),
            kind: spec.kind,
            rect: [spec.rect.x, spec.rect.y, spec.rect.width, spec.rect.height],
            label: spec.label.to_owned(),
            disabled: spec.disabled,
            pressed: spec.pressed || active_press,
            tooltip: (!spec.label.is_empty()).then(|| spec.label.to_owned()),
            outline_color,
        });
        self.accessible_actions.push(AccessibleWidgetAction {
            key: spec.key.to_owned(),
            label: spec.label.to_owned(),
            role,
            disabled: spec.disabled,
            pressed: spec.pressed,
        });
    }

    fn record_tracks(&mut self, node: &DesktopNode) {
        let node_key_hash = stable_hash(&node.key);
        if let Some(loop_spec) = &node.loop_track {
            let keyframes = loop_spec
                .keyframes
                .iter()
                .map(|kf| kylver_protocol::desktop_widgets::TrackKeyframeWire {
                    offset: kf.offset,
                    value: kf.value,
                })
                .collect();
            let flags = match loop_spec.direction {
                TrackLoopDirection::Forward => 0,
                TrackLoopDirection::Reverse => TRACK_FLAG_REVERSE,
                TrackLoopDirection::Alternate => TRACK_FLAG_ALTERNATE,
            };
            self.tracks.push(DesktopTrackRecord {
                widget_slot: self.input.widget_slot,
                node_key_hash,
                property_kind: field_to_property_kind(&loop_spec.field),
                track_kind: TrackKindWire::Loop,
                start_ms: 0,
                duration_ms: loop_spec.period_ms.round().max(1.0) as u64,
                easing: TrackEasingWire::Linear,
                flags,
                rest_value: loop_spec.rest,
                from_value: loop_spec.rest,
                target_value: loop_spec.rest,
                keyframes,
            });
        }
        if let Some(tween) = &node.tween {
            let easing = ease_to_wire(tween.ease);
            let duration_ms = tween.ms.round().max(1.0) as u64;
            let start_ms = tween.delay_ms.round().max(0.0) as u64;
            for field in &tween.fields {
                self.tracks.push(DesktopTrackRecord {
                    widget_slot: self.input.widget_slot,
                    node_key_hash,
                    property_kind: field_to_property_kind(field),
                    track_kind: TrackKindWire::Tween,
                    start_ms,
                    duration_ms,
                    easing,
                    flags: 0,
                    rest_value: 1.0,
                    from_value: 0.0,
                    target_value: 1.0,
                    keyframes: Vec::new(),
                });
            }
        }
    }
}

fn is_visible_hit(rect: WireRect, opacity: f32) -> bool {
    opacity > 0.0 && rect.width > 0.0 && rect.height > 0.0
}

fn clip_rect(child: WireRect, parent: WireRect) -> WireRect {
    let x0 = child.x.max(parent.x);
    let y0 = child.y.max(parent.y);
    let x1 = (child.x + child.width).min(parent.x + parent.width);
    let y1 = (child.y + child.height).min(parent.y + parent.height);
    WireRect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn field_to_property_kind(field: &str) -> TrackPropertyKind {
    match field {
        "opacity" => TrackPropertyKind::Opacity,
        "translate_x" | "transform.translate_x" => TrackPropertyKind::TranslateX,
        "translate_y" | "transform.translate_y" => TrackPropertyKind::TranslateY,
        "scale_x" | "transform.scale_x" => TrackPropertyKind::ScaleX,
        "scale_y" | "transform.scale_y" => TrackPropertyKind::ScaleY,
        "rotate_deg" | "transform.rotate_deg" => TrackPropertyKind::RotateDeg,
        "fill.points" | "mesh_points" => TrackPropertyKind::MeshPoints,
        "start_deg" => TrackPropertyKind::ArcStartDeg,
        "end_deg" => TrackPropertyKind::ArcEndDeg,
        "trim_start" => TrackPropertyKind::TrimStart,
        "trim_end" => TrackPropertyKind::TrimEnd,
        _ => TrackPropertyKind::Opacity,
    }
}

const fn ease_to_wire(ease: EaseKind) -> TrackEasingWire {
    match ease {
        EaseKind::Linear => TrackEasingWire::Linear,
        EaseKind::EaseIn => TrackEasingWire::EaseIn,
        EaseKind::EaseOut => TrackEasingWire::EaseOut,
        EaseKind::EaseInOut => TrackEasingWire::EaseInOut,
        EaseKind::Spring => TrackEasingWire::Spring,
    }
}

fn container_children(kind: &DesktopNodeKind) -> Option<&[DesktopNode]> {
    match kind {
        DesktopNodeKind::Scene { children }
        | DesktopNodeKind::Group { children }
        | DesktopNodeKind::Row { children, .. }
        | DesktopNodeKind::Column { children, .. }
        | DesktopNodeKind::Stack { children, .. } => Some(children),
        _ => None,
    }
}

const fn interactive_role(kind: InteractiveKind) -> &'static str {
    match kind {
        InteractiveKind::Button => "button",
        InteractiveKind::Slider => "slider",
        InteractiveKind::Toggle => "toggle",
    }
}

fn stable_hash(value: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}
