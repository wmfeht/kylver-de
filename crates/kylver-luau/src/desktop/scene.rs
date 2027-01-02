// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::path::Path;

use kylver_core::desktop_widgets::animation::{PropertyKey, detect_track_conflicts};
use kylver_core::desktop_widgets::color::Rgba;

use super::scene_asset::validate_local_asset;
use super::scene_paint::{
    DesktopPaint, KeyframesSpec, LoopSpec, MessageBinding, RecordView, StrokeSpec, TransformSpec,
    TweenSpec, parse_binding, parse_color, parse_fill, parse_keyframes_spec, parse_loop_spec,
    parse_stroke, parse_transform, parse_tween,
};
use super::value::DesktopValue;

pub const MAX_SCENE_NODES: usize = 1_024;
pub const MAX_PATH_SEGMENTS: usize = 8_192;
pub const MAX_ACTIVE_TRACKS: usize = 64;
pub const MAX_MESHES: usize = 8;
pub const MAX_HIT_RECTS: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct DesktopScene {
    pub root: DesktopNode,
    pub node_count: usize,
    pub mesh_count: usize,
    pub track_count: usize,
    pub path_segments: usize,
    pub hit_rects: Vec<HitRect>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesktopNode {
    pub key: String,
    pub box_rect: Option<[f32; 4]>,
    pub opacity: f32,
    pub clip: bool,
    pub transform: Option<TransformSpec>,
    pub tween: Option<TweenSpec>,
    pub keyframes: Option<KeyframesSpec>,
    pub loop_track: Option<LoopSpec>,
    pub kind: DesktopNodeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractiveKind {
    Button,
    Slider,
    Toggle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HitRect {
    pub key: String,
    pub kind: InteractiveKind,
    pub box_rect: [f32; 4],
    pub disabled: bool,
    pub on_activate: Option<MessageBinding>,
    pub on_change: Option<MessageBinding>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DesktopNodeKind {
    Scene {
        children: Vec<DesktopNode>,
    },
    Group {
        children: Vec<DesktopNode>,
    },
    Row {
        gap: f32,
        padding: f32,
        align: String,
        justify: String,
        children: Vec<DesktopNode>,
    },
    Column {
        gap: f32,
        padding: f32,
        align: String,
        justify: String,
        children: Vec<DesktopNode>,
    },
    Stack {
        align: String,
        children: Vec<DesktopNode>,
    },
    Rect {
        radius: f32,
        fill: Option<DesktopPaint>,
        stroke: Option<StrokeSpec>,
    },
    Circle {
        cx: f32,
        cy: f32,
        r: f32,
        fill: Option<DesktopPaint>,
        stroke: Option<StrokeSpec>,
    },
    Arc {
        cx: f32,
        cy: f32,
        r: f32,
        start_deg: f32,
        end_deg: f32,
        stroke: StrokeSpec,
    },
    Path {
        d: String,
        fill: Option<DesktopPaint>,
        stroke: Option<StrokeSpec>,
    },
    Polyline {
        points: Vec<[f32; 2]>,
        fill: Option<DesktopPaint>,
        stroke: Option<StrokeSpec>,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        font: Option<String>,
        size: Option<f32>,
        color: Rgba,
        align: String,
        tabular: bool,
        weight: Option<String>,
        max_width: Option<f32>,
    },
    Icon {
        name: String,
        x: f32,
        y: f32,
        size: f32,
        color: Rgba,
    },
    Image {
        asset: String,
        fit: String,
        radius: f32,
    },
    Button {
        label: String,
        pressed: bool,
        disabled: bool,
        on_activate: Option<MessageBinding>,
    },
    Slider {
        label: String,
        value: f32,
        min: f32,
        max: f32,
        step: Option<f32>,
        disabled: bool,
        on_change: Option<MessageBinding>,
    },
    Toggle {
        label: String,
        checked: bool,
        disabled: bool,
        on_change: Option<MessageBinding>,
    },
}

struct Validator<'a> {
    package_root: Option<&'a Path>,
    seen_keys: HashSet<String>,
    track_keys: Vec<PropertyKey>,
    node_count: usize,
    mesh_count: usize,
    path_segments: usize,
    hit_rects: Vec<HitRect>,
}

#[derive(Clone, Copy, Default)]
struct AncestorFlags {
    under_animated_transform: bool,
    under_rotation: bool,
}

#[derive(Clone, Copy)]
struct NodeMeta<'a> {
    key: &'a str,
    box_rect: Option<[f32; 4]>,
    flags: AncestorFlags,
}

struct NodeTracks {
    tween: Option<TweenSpec>,
    keyframes: Option<KeyframesSpec>,
    loop_track: Option<LoopSpec>,
}

pub fn validate_scene(
    value: &DesktopValue,
    package_root: Option<&Path>,
) -> Result<DesktopScene, String> {
    let mut v = Validator {
        package_root,
        seen_keys: HashSet::new(),
        track_keys: Vec::new(),
        node_count: 0,
        mesh_count: 0,
        path_segments: 0,
        hit_rects: Vec::new(),
    };
    let root = v.parse_node(value, "scene", AncestorFlags::default())?;
    if !matches!(root.kind, DesktopNodeKind::Scene { .. }) {
        return Err("scene: root node must have kind = \"scene\"".to_owned());
    }
    if root.box_rect.is_none() {
        return Err("scene.box: root scene requires a valid box [x, y, w, h]".to_owned());
    }
    detect_track_conflicts(&v.track_keys).map_err(|err| {
        format!(
            "scene: conflicting animation tracks on node '{}' field '{}'",
            err.property.node_key, err.property.field
        )
    })?;
    detect_track_alias_conflicts(&v.track_keys)?;
    Ok(DesktopScene {
        root,
        node_count: v.node_count,
        mesh_count: v.mesh_count,
        track_count: v.track_keys.len(),
        path_segments: v.path_segments,
        hit_rects: v.hit_rects,
    })
}

impl<'a> Validator<'a> {
    fn parse_node(
        &mut self,
        value: &DesktopValue,
        path: &str,
        flags: AncestorFlags,
    ) -> Result<DesktopNode, String> {
        self.bump_node_count(path)?;
        let rec = RecordView::from_value(value, path)?;
        let key = rec.req_non_empty("key")?;
        if !self.seen_keys.insert(key.clone()) {
            return Err(format!("{path}.key: duplicate node key '{key}'"));
        }
        let box_rect = parse_opt_box(rec)?;
        let opacity = rec
            .opt_f32_checked("opacity", |v| (0.0..=1.0).contains(&v), "must be in [0, 1]")?
            .unwrap_or(1.0);
        let clip = rec.opt_bool("clip")?.unwrap_or(false);
        let transform = rec
            .opt("transform")
            .map(|t| parse_transform(t, &format!("{path}.transform")))
            .transpose()?;
        let tracks = parse_node_tracks(rec)?;
        let anim_tf = self.record_tracks(&key, &tracks, path)?;
        let next_flags = AncestorFlags {
            under_animated_transform: flags.under_animated_transform || anim_tf,
            under_rotation: flags.under_rotation
                || transform.is_some_and(TransformSpec::has_rotation),
        };
        let meta = NodeMeta {
            key: &key,
            box_rect,
            flags: next_flags,
        };
        let kind = self.dispatch_kind(rec, meta)?;
        Ok(DesktopNode {
            key,
            box_rect,
            opacity,
            clip,
            transform,
            tween: tracks.tween,
            keyframes: tracks.keyframes,
            loop_track: tracks.loop_track,
            kind,
        })
    }

    fn bump_node_count(&mut self, path: &str) -> Result<(), String> {
        self.node_count += 1;
        if self.node_count > MAX_SCENE_NODES {
            return Err(format!(
                "{path}: exceeded maximum scene node count ({MAX_SCENE_NODES})"
            ));
        }
        Ok(())
    }

    fn dispatch_kind(
        &mut self,
        rec: RecordView<'_>,
        meta: NodeMeta<'_>,
    ) -> Result<DesktopNodeKind, String> {
        match rec.req_str("kind")? {
            "scene" | "group" | "row" | "column" | "stack" => self.parse_container(rec, meta.flags),
            "rect" | "circle" | "arc" | "path" | "polyline" => self.parse_shape(rec, meta.box_rect),
            "text" | "icon" | "image" => self.parse_content(rec, meta.box_rect),
            "button" | "slider" | "toggle" => self.parse_interactive(rec, meta),
            other => Err(format!(
                "{}.kind: unsupported node kind '{other}'",
                rec.path
            )),
        }
    }

    fn parse_container(
        &mut self,
        rec: RecordView<'_>,
        flags: AncestorFlags,
    ) -> Result<DesktopNodeKind, String> {
        let children = self.parse_children(rec, flags)?;
        match rec.req_str("kind")? {
            "scene" => Ok(DesktopNodeKind::Scene { children }),
            "group" => Ok(DesktopNodeKind::Group { children }),
            "row" => Ok(DesktopNodeKind::Row {
                gap: rec.opt_f32("gap")?.unwrap_or(0.0),
                padding: rec.opt_f32("padding")?.unwrap_or(0.0),
                align: rec.opt_str("align")?.unwrap_or("start").to_owned(),
                justify: rec.opt_str("justify")?.unwrap_or("start").to_owned(),
                children,
            }),
            "column" => Ok(DesktopNodeKind::Column {
                gap: rec.opt_f32("gap")?.unwrap_or(0.0),
                padding: rec.opt_f32("padding")?.unwrap_or(0.0),
                align: rec.opt_str("align")?.unwrap_or("start").to_owned(),
                justify: rec.opt_str("justify")?.unwrap_or("start").to_owned(),
                children,
            }),
            _ => Ok(DesktopNodeKind::Stack {
                align: rec.opt_str("align")?.unwrap_or("start").to_owned(),
                children,
            }),
        }
    }

    fn parse_shape(
        &mut self,
        rec: RecordView<'_>,
        box_rect: Option<[f32; 4]>,
    ) -> Result<DesktopNodeKind, String> {
        match rec.req_str("kind")? {
            "rect" => {
                if box_rect.is_none() {
                    return Err(format!("{}.box: rect requires box [x, y, w, h]", rec.path));
                }
                let (fill, stroke) = self.parse_fill_and_stroke(rec)?;
                Ok(DesktopNodeKind::Rect {
                    radius: rec.opt_f32("radius")?.unwrap_or(0.0),
                    fill,
                    stroke,
                })
            }
            "circle" => {
                let (fill, stroke) = self.parse_fill_and_stroke(rec)?;
                Ok(DesktopNodeKind::Circle {
                    cx: rec.req_f32("cx")?,
                    cy: rec.req_f32("cy")?,
                    r: rec.req_f32_checked("r", |v| v > 0.0, "must be > 0")?,
                    fill,
                    stroke,
                })
            }
            "arc" => Ok(DesktopNodeKind::Arc {
                cx: rec.req_f32("cx")?,
                cy: rec.req_f32("cy")?,
                r: rec.req_f32_checked("r", |v| v > 0.0, "must be > 0")?,
                start_deg: rec.req_f32("start_deg")?,
                end_deg: rec.req_f32("end_deg")?,
                stroke: parse_stroke(
                    rec.req("stroke")?,
                    &format!("{}.stroke", rec.path),
                    &mut self.mesh_count,
                    MAX_MESHES,
                )?,
            }),
            "path" => {
                let d = rec.req_non_empty("d")?;
                let segs = count_svg_path_segments(&d, &format!("{}.d", rec.path))?;
                self.add_segments(segs, rec.path)?;
                let (fill, stroke) = self.parse_fill_and_stroke(rec)?;
                Ok(DesktopNodeKind::Path { d, fill, stroke })
            }
            _ => {
                let points = parse_polyline_points(rec.req("points")?, rec.path)?;
                self.add_segments(points.len().saturating_sub(1), rec.path)?;
                let (fill, stroke) = self.parse_fill_and_stroke(rec)?;
                Ok(DesktopNodeKind::Polyline {
                    points,
                    fill,
                    stroke,
                })
            }
        }
    }

    fn parse_content(
        &mut self,
        rec: RecordView<'_>,
        box_rect: Option<[f32; 4]>,
    ) -> Result<DesktopNodeKind, String> {
        match rec.req_str("kind")? {
            "text" => Ok(DesktopNodeKind::Text {
                x: rec.req_f32("x")?,
                y: rec.req_f32("y")?,
                text: rec.req_str("text")?.to_owned(),
                font: rec.opt_str("font")?.map(str::to_owned),
                size: rec.opt_f32_checked("size", |v| v > 0.0, "must be > 0")?,
                color: parse_color(rec.req("color")?, &format!("{}.color", rec.path))?,
                align: rec.opt_str("align")?.unwrap_or("left").to_owned(),
                tabular: rec.opt_bool("tabular")?.unwrap_or(false),
                weight: rec.opt_str("weight")?.map(str::to_owned),
                max_width: rec.opt_f32_checked("max_width", |v| v > 0.0, "must be > 0")?,
            }),
            "icon" => Ok(DesktopNodeKind::Icon {
                name: rec.req_non_empty("name")?,
                x: rec.req_f32("x")?,
                y: rec.req_f32("y")?,
                size: rec.req_f32_checked("size", |v| v > 0.0, "must be > 0")?,
                color: parse_color(rec.req("color")?, &format!("{}.color", rec.path))?,
            }),
            _ => {
                if box_rect.is_none() {
                    return Err(format!("{}.box: image requires box [x, y, w, h]", rec.path));
                }
                let asset = rec.req_non_empty("asset")?;
                validate_local_asset(self.package_root, &asset, &format!("{}.asset", rec.path))?;
                Ok(DesktopNodeKind::Image {
                    asset,
                    fit: rec.opt_str("fit")?.unwrap_or("contain").to_owned(),
                    radius: rec.opt_f32("radius")?.unwrap_or(0.0),
                })
            }
        }
    }

    fn parse_interactive(
        &mut self,
        rec: RecordView<'_>,
        meta: NodeMeta<'_>,
    ) -> Result<DesktopNodeKind, String> {
        let rect = self.check_interactive_constraints(rec.path, meta)?;
        match rec.req_str("kind")? {
            "button" => self.parse_button(rec, meta.key, rect),
            "slider" => self.parse_slider(rec, meta.key, rect),
            _ => self.parse_toggle(rec, meta.key, rect),
        }
    }

    fn check_interactive_constraints(
        &self,
        path: &str,
        meta: NodeMeta<'_>,
    ) -> Result<[f32; 4], String> {
        if meta.flags.under_animated_transform {
            return Err(format!(
                "{path}: interactive control '{}' cannot descend from or carry an animated transform",
                meta.key
            ));
        }
        if meta.flags.under_rotation {
            return Err(format!(
                "{path}: interactive control '{}' cannot be rotated in API 1",
                meta.key
            ));
        }
        if self.hit_rects.len() >= MAX_HIT_RECTS {
            return Err(format!(
                "{path}: exceeded maximum hit rect count ({MAX_HIT_RECTS})"
            ));
        }
        meta.box_rect
            .ok_or_else(|| format!("{path}.box: interactive control requires box [x, y, w, h]"))
    }

    fn parse_button(
        &mut self,
        rec: RecordView<'_>,
        key: &str,
        rect: [f32; 4],
    ) -> Result<DesktopNodeKind, String> {
        let on_activate = parse_opt_binding(rec, "on_activate")?;
        let (label, disabled) = parse_control_common(rec)?;
        self.hit_rects.push(HitRect {
            key: key.to_owned(),
            kind: InteractiveKind::Button,
            box_rect: rect,
            disabled,
            on_activate: on_activate.clone(),
            on_change: None,
        });
        Ok(DesktopNodeKind::Button {
            label,
            pressed: rec.opt_bool("pressed")?.unwrap_or(false),
            disabled,
            on_activate,
        })
    }

    fn parse_slider(
        &mut self,
        rec: RecordView<'_>,
        key: &str,
        rect: [f32; 4],
    ) -> Result<DesktopNodeKind, String> {
        let (label, disabled) = parse_control_common(rec)?;
        let min = rec.req_f32("min")?;
        let max = rec.req_f32("max")?;
        if min >= max {
            return Err(format!(
                "{}: slider min ({min}) must be < max ({max})",
                rec.path
            ));
        }
        let value = rec.req_f32_checked(
            "value",
            |v| (min..=max).contains(&v),
            "slider value must be in [min, max]",
        )?;
        let step = rec.opt_f32_checked("step", |s| s > 0.0, "slider step must be > 0")?;
        let on_change = parse_opt_binding(rec, "on_change")?;
        self.hit_rects.push(HitRect {
            key: key.to_owned(),
            kind: InteractiveKind::Slider,
            box_rect: rect,
            disabled,
            on_activate: None,
            on_change: on_change.clone(),
        });
        Ok(DesktopNodeKind::Slider {
            label,
            value,
            min,
            max,
            step,
            disabled,
            on_change,
        })
    }

    fn parse_toggle(
        &mut self,
        rec: RecordView<'_>,
        key: &str,
        rect: [f32; 4],
    ) -> Result<DesktopNodeKind, String> {
        let (label, disabled) = parse_control_common(rec)?;
        let checked = rec
            .req("checked")?
            .as_bool()
            .ok_or_else(|| format!("{}.checked: expected boolean", rec.path))?;
        let on_change = parse_opt_binding(rec, "on_change")?;
        self.hit_rects.push(HitRect {
            key: key.to_owned(),
            kind: InteractiveKind::Toggle,
            box_rect: rect,
            disabled,
            on_activate: None,
            on_change: on_change.clone(),
        });
        Ok(DesktopNodeKind::Toggle {
            label,
            checked,
            disabled,
            on_change,
        })
    }

    fn parse_children(
        &mut self,
        rec: RecordView<'_>,
        flags: AncestorFlags,
    ) -> Result<Vec<DesktopNode>, String> {
        let Some(val) = rec.opt("children") else {
            return Ok(Vec::new());
        };
        let items = match val {
            DesktopValue::Array(arr) => arr.as_slice(),
            DesktopValue::Record(r) if r.is_empty() => return Ok(Vec::new()),
            _ => return Err(format!("{}.children: expected array", rec.path)),
        };
        items
            .iter()
            .enumerate()
            .map(|(i, child)| self.parse_node(child, &format!("{}.children[{i}]", rec.path), flags))
            .collect()
    }

    fn parse_fill_and_stroke(
        &mut self,
        rec: RecordView<'_>,
    ) -> Result<(Option<DesktopPaint>, Option<StrokeSpec>), String> {
        let fill = rec
            .opt("fill")
            .map(|v| {
                parse_fill(
                    v,
                    &format!("{}.fill", rec.path),
                    &mut self.mesh_count,
                    MAX_MESHES,
                )
            })
            .transpose()?;
        let stroke = rec
            .opt("stroke")
            .map(|v| {
                parse_stroke(
                    v,
                    &format!("{}.stroke", rec.path),
                    &mut self.mesh_count,
                    MAX_MESHES,
                )
            })
            .transpose()?;
        Ok((fill, stroke))
    }

    fn record_tracks(
        &mut self,
        node_key: &str,
        tracks: &NodeTracks,
        path: &str,
    ) -> Result<bool, String> {
        let mut fields: Vec<&str> = Vec::new();
        if let Some(tw) = &tracks.tween {
            fields.extend(tw.fields.iter().map(String::as_str));
        }
        if let Some(kf) = &tracks.keyframes {
            fields.push(&kf.field);
        }
        if let Some(lp) = &tracks.loop_track {
            fields.push(&lp.field);
        }
        let mut animates_transform = false;
        for field in fields {
            animates_transform |= is_transform_field(field);
            self.push_track_key(node_key, field, path)?;
        }
        Ok(animates_transform)
    }

    fn push_track_key(&mut self, node_key: &str, field: &str, path: &str) -> Result<(), String> {
        if self.track_keys.len() >= MAX_ACTIVE_TRACKS {
            return Err(format!(
                "{path}: exceeded maximum active track count ({MAX_ACTIVE_TRACKS})"
            ));
        }
        self.track_keys.push(PropertyKey::new(node_key, field));
        Ok(())
    }

    fn add_segments(&mut self, count: usize, path: &str) -> Result<(), String> {
        self.path_segments = self.path_segments.saturating_add(count);
        if self.path_segments > MAX_PATH_SEGMENTS {
            return Err(format!(
                "{path}: exceeded maximum path segment count ({MAX_PATH_SEGMENTS})"
            ));
        }
        Ok(())
    }
}

fn parse_node_tracks(rec: RecordView<'_>) -> Result<NodeTracks, String> {
    let tween = rec
        .opt("tween")
        .map(|t| parse_tween(t, &format!("{}.tween", rec.path)))
        .transpose()?;
    let keyframes = rec
        .opt("keyframes")
        .map(|t| parse_keyframes_spec(t, &format!("{}.keyframes", rec.path)))
        .transpose()?;
    let loop_track = rec
        .opt("loop")
        .map(|t| parse_loop_spec(t, &format!("{}.loop", rec.path)))
        .transpose()?;
    Ok(NodeTracks {
        tween,
        keyframes,
        loop_track,
    })
}

fn parse_control_common(rec: RecordView<'_>) -> Result<(String, bool), String> {
    Ok((
        rec.req_non_empty("label")?,
        rec.opt_bool("disabled")?.unwrap_or(false),
    ))
}

fn parse_opt_binding(rec: RecordView<'_>, key: &str) -> Result<Option<MessageBinding>, String> {
    rec.opt(key)
        .map(|v| parse_binding(v, &format!("{}.{key}", rec.path)))
        .transpose()
}

fn is_transform_field(field: &str) -> bool {
    field == "transform"
        || field.starts_with("transform.")
        || matches!(
            field,
            "translate_x" | "translate_y" | "scale_x" | "scale_y" | "rotate_deg"
        )
}

fn parse_opt_box(rec: RecordView<'_>) -> Result<Option<[f32; 4]>, String> {
    let Some(val) = rec.opt("box") else {
        return Ok(None);
    };
    let arr = val
        .as_array()
        .filter(|a| a.len() == 4)
        .ok_or_else(|| format!("{}.box: expected 4-element [x, y, w, h]", rec.path))?;
    let mut out = [0.0_f32; 4];
    for (i, item) in arr.iter().enumerate() {
        out[i] = item
            .as_f64()
            .map(|n| n as f32)
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("{}.box[{i}]: expected finite number", rec.path))?;
    }
    if out[2] <= 0.0 || out[3] <= 0.0 {
        return Err(format!("{}.box: width and height must be > 0", rec.path));
    }
    Ok(Some(out))
}

fn parse_polyline_points(value: &DesktopValue, path: &str) -> Result<Vec<[f32; 2]>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{path}.points: expected array of [x, y] pairs"))?;
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let pair = item
            .as_array()
            .filter(|a| a.len() == 2)
            .ok_or_else(|| format!("{path}.points[{i}]: expected [x, y]"))?;
        let x = pair[0]
            .as_f64()
            .map(|n| n as f32)
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("{path}.points[{i}][0]: expected finite number"))?;
        let y = pair[1]
            .as_f64()
            .map(|n| n as f32)
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("{path}.points[{i}][1]: expected finite number"))?;
        out.push([x, y]);
    }
    Ok(out)
}

fn detect_track_alias_conflicts(keys: &[PropertyKey]) -> Result<(), String> {
    for (i, a) in keys.iter().enumerate() {
        for b in &keys[i + 1..] {
            if a.node_key == b.node_key && fields_alias(&a.field, &b.field) {
                return Err(format!(
                    "scene: conflicting animation tracks on node '{}' fields '{}' and '{}'",
                    a.node_key, a.field, b.field
                ));
            }
        }
    }
    Ok(())
}

fn fields_alias(a: &str, b: &str) -> bool {
    is_parent_field(a, b) || is_parent_field(b, a)
}

fn is_parent_field(parent: &str, child: &str) -> bool {
    child
        .strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with('.'))
}

fn svg_command_arity(cmd: char) -> Result<usize, char> {
    match cmd {
        'M' | 'm' | 'L' | 'l' | 'T' | 't' => Ok(2),
        'H' | 'h' | 'V' | 'v' => Ok(1),
        'C' | 'c' => Ok(6),
        'S' | 's' | 'Q' | 'q' => Ok(4),
        'A' | 'a' => Ok(7),
        'Z' | 'z' => Ok(0),
        other => Err(other),
    }
}

fn count_svg_number_tokens(slice: &str) -> usize {
    let bytes = slice.as_bytes();
    let mut i = 0;
    let mut count = 0usize;
    while i < bytes.len() {
        if let Some(next) = consume_svg_number(bytes, i) {
            count += 1;
            i = next;
        } else {
            i += 1;
        }
    }
    count
}

fn consume_svg_number(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    if matches!(bytes[i], b'+' | b'-') {
        i += 1;
    }
    let (after_mantissa, saw_digit) = consume_mantissa(bytes, i);
    if !saw_digit {
        return None;
    }
    Some(consume_exponent(bytes, after_mantissa))
}

fn consume_mantissa(bytes: &[u8], mut i: usize) -> (usize, bool) {
    let mut saw_dot = false;
    let mut saw_digit = false;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            saw_digit = true;
        } else if bytes[i] == b'.' && !saw_dot {
            saw_dot = true;
        } else {
            break;
        }
        i += 1;
    }
    (i, saw_digit)
}

fn consume_exponent(bytes: &[u8], mut i: usize) -> usize {
    if i >= bytes.len() || !matches!(bytes[i], b'e' | b'E') {
        return i;
    }
    i += 1;
    if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
        i += 1;
    }
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    i
}

fn count_svg_path_segments(d: &str, path: &str) -> Result<usize, String> {
    let mut total = 0usize;
    let mut current: Option<(char, usize)> = None;
    for (idx, ch) in d.char_indices() {
        if !ch.is_ascii_alphabetic() || matches!(ch, 'e' | 'E') {
            continue;
        }
        if let Some((cmd, start)) = current {
            total = total.saturating_add(segment_count_for(cmd, &d[start..idx], path)?);
        }
        svg_command_arity(ch).map_err(|bad| format!("{path}: invalid SVG path command '{bad}'"))?;
        current = Some((ch, idx + ch.len_utf8()));
    }
    if let Some((cmd, start)) = current {
        total = total.saturating_add(segment_count_for(cmd, &d[start..], path)?);
    }
    if total == 0 {
        return Err(format!(
            "{path}: path data must contain at least one command"
        ));
    }
    Ok(total)
}

fn segment_count_for(cmd: char, args: &str, path: &str) -> Result<usize, String> {
    let arity = svg_command_arity(cmd)
        .map_err(|bad| format!("{path}: invalid SVG path command '{bad}'"))?;
    if arity == 0 {
        return Ok(1);
    }
    let nums = count_svg_number_tokens(args);
    if nums == 0 {
        return Err(format!(
            "{path}: SVG command '{cmd}' is missing coordinates"
        ));
    }
    Ok(nums.div_ceil(arity))
}
