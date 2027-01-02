// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::desktop_widgets::color::{Rgba, parse_hex_color};
use kylver_core::desktop_widgets::mesh::{MAX_MESH_POINTS, MeshGrid, MeshPoint};

use super::value::DesktopValue;

#[derive(Debug, Clone, PartialEq)]
pub struct GradientStop {
    pub pos: f32,
    pub color: Rgba,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DesktopPaint {
    Solid(Rgba),
    Linear {
        angle_deg: f32,
        stops: Vec<GradientStop>,
    },
    Radial {
        cx: f32,
        cy: f32,
        r: f32,
        stops: Vec<GradientStop>,
    },
    Conic {
        cx: f32,
        cy: f32,
        start_deg: f32,
        stops: Vec<GradientStop>,
    },
    Mesh(MeshGrid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokeCap {
    Butt,
    Round,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrokeJoin {
    Miter,
    Round,
    Bevel,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StrokeSpec {
    pub color: DesktopPaint,
    pub width: f32,
    pub cap: StrokeCap,
    pub join: StrokeJoin,
    pub dash: Vec<f32>,
    pub trim_start: f32,
    pub trim_end: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformSpec {
    pub translate_x: f32,
    pub translate_y: f32,
    pub scale_x: f32,
    pub scale_y: f32,
    pub rotate_deg: f32,
    pub origin_x: Option<f32>,
    pub origin_y: Option<f32>,
}

impl Default for TransformSpec {
    fn default() -> Self {
        Self {
            translate_x: 0.0,
            translate_y: 0.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotate_deg: 0.0,
            origin_x: None,
            origin_y: None,
        }
    }
}

impl TransformSpec {
    #[must_use]
    pub fn has_rotation(self) -> bool {
        self.rotate_deg.abs() > 1e-6
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageBinding {
    pub tag: String,
    pub include: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EaseKind {
    Linear,
    EaseIn,
    EaseOut,
    EaseInOut,
    Spring,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackLoopDirection {
    Forward,
    Reverse,
    Alternate,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackKeyframe {
    pub offset: f32,
    pub value: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TweenSpec {
    pub fields: Vec<String>,
    pub ms: f32,
    pub ease: EaseKind,
    pub delay_ms: f32,
    pub on_complete: Option<MessageBinding>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeyframesSpec {
    pub key: String,
    pub field: String,
    pub ms: f32,
    pub ease: EaseKind,
    pub keyframes: Vec<TrackKeyframe>,
    pub on_complete: Option<MessageBinding>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoopSpec {
    pub key: String,
    pub field: String,
    pub period_ms: f32,
    pub direction: TrackLoopDirection,
    pub rest: f32,
    pub keyframes: Vec<TrackKeyframe>,
}

#[derive(Clone, Copy)]
pub(super) struct RecordView<'a> {
    pub(super) map: &'a BTreeMap<String, DesktopValue>,
    pub(super) path: &'a str,
}

impl<'a> RecordView<'a> {
    pub(super) fn from_value(value: &'a DesktopValue, path: &'a str) -> Result<Self, String> {
        let map = value
            .as_record()
            .ok_or_else(|| format!("{path}: expected record table"))?;
        Ok(Self { map, path })
    }

    pub(super) fn req(self, key: &str) -> Result<&'a DesktopValue, String> {
        self.map
            .get(key)
            .filter(|v| !matches!(v, DesktopValue::Null))
            .ok_or_else(|| format!("{}.{key}: missing required field", self.path))
    }

    pub(super) fn opt(self, key: &str) -> Option<&'a DesktopValue> {
        self.map
            .get(key)
            .filter(|v| !matches!(v, DesktopValue::Null))
    }

    pub(super) fn req_str(self, key: &str) -> Result<&'a str, String> {
        self.req(key)?
            .as_str()
            .ok_or_else(|| format!("{}.{key}: expected string", self.path))
    }

    pub(super) fn req_non_empty(self, key: &str) -> Result<String, String> {
        let s = self.req_str(key)?;
        if s.trim().is_empty() {
            return Err(format!("{}.{key}: must not be empty", self.path));
        }
        Ok(s.to_owned())
    }

    pub(super) fn opt_str(self, key: &str) -> Result<Option<&'a str>, String> {
        self.opt(key)
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| format!("{}.{key}: expected string", self.path))
            })
            .transpose()
    }

    pub(super) fn opt_bool(self, key: &str) -> Result<Option<bool>, String> {
        self.opt(key)
            .map(|v| {
                v.as_bool()
                    .ok_or_else(|| format!("{}.{key}: expected boolean", self.path))
            })
            .transpose()
    }

    pub(super) fn req_f32(self, key: &str) -> Result<f32, String> {
        self.as_finite_f32(self.req(key)?, key)
    }

    pub(super) fn opt_f32(self, key: &str) -> Result<Option<f32>, String> {
        self.opt(key)
            .map(|v| self.as_finite_f32(v, key))
            .transpose()
    }

    fn as_finite_f32(self, value: &DesktopValue, key: &str) -> Result<f32, String> {
        value
            .as_f64()
            .map(|n| n as f32)
            .filter(|f| f.is_finite())
            .ok_or_else(|| format!("{}.{key}: expected finite number", self.path))
    }

    pub(super) fn req_f32_checked(
        self,
        key: &str,
        predicate: impl Fn(f32) -> bool,
        desc: &str,
    ) -> Result<f32, String> {
        let v = self.req_f32(key)?;
        if !predicate(v) {
            return Err(format!("{}.{key}: {desc}, got {v}", self.path));
        }
        Ok(v)
    }

    pub(super) fn opt_f32_checked(
        self,
        key: &str,
        predicate: impl Fn(f32) -> bool,
        desc: &str,
    ) -> Result<Option<f32>, String> {
        let Some(v) = self.opt_f32(key)? else {
            return Ok(None);
        };
        if !predicate(v) {
            return Err(format!("{}.{key}: {desc}, got {v}", self.path));
        }
        Ok(Some(v))
    }

    pub(super) fn req_usize(self, key: &str) -> Result<usize, String> {
        let n = self
            .req(key)?
            .as_f64()
            .filter(|v| is_whole_non_neg(*v))
            .ok_or_else(|| format!("{}.{key}: expected non-negative integer", self.path))?;
        Ok(n as usize)
    }
}

fn is_whole_non_neg(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0 && n >= 0.0
}

struct FieldInput<'a> {
    value: &'a DesktopValue,
    path: &'a str,
}

impl<'a> FieldInput<'a> {
    fn new(value: &'a DesktopValue, path: &'a str) -> Self {
        Self { value, path }
    }
}

pub(super) fn parse_color(value: &DesktopValue, path: &str) -> Result<Rgba, String> {
    let raw = value
        .as_str()
        .ok_or_else(|| format!("{path}: expected hex color string"))?;
    parse_hex_color(raw).map_err(|err| format!("{path}: invalid color '{raw}': {err:?}"))
}

pub(super) fn parse_fill(
    value: &DesktopValue,
    path: &str,
    mesh_count: &mut usize,
    max_meshes: usize,
) -> Result<DesktopPaint, String> {
    if let DesktopValue::String(_) = value {
        return Ok(DesktopPaint::Solid(parse_color(value, path)?));
    }
    let rec = RecordView::from_value(value, path)?;
    match rec.req_str("kind")? {
        "solid" => Ok(DesktopPaint::Solid(parse_color(
            rec.req("color")?,
            &format!("{path}.color"),
        )?)),
        "linear" => Ok(DesktopPaint::Linear {
            angle_deg: rec.opt_f32("angle_deg")?.unwrap_or(0.0),
            stops: parse_stops(FieldInput::new(rec.req("stops")?, &format!("{path}.stops")))?,
        }),
        "radial" => Ok(DesktopPaint::Radial {
            cx: rec.opt_f32("cx")?.unwrap_or(0.5),
            cy: rec.opt_f32("cy")?.unwrap_or(0.5),
            r: rec
                .opt_f32_checked("r", |v| v > 0.0, "must be > 0")?
                .unwrap_or(0.5),
            stops: parse_stops(FieldInput::new(rec.req("stops")?, &format!("{path}.stops")))?,
        }),
        "conic" => Ok(DesktopPaint::Conic {
            cx: rec.opt_f32("cx")?.unwrap_or(0.5),
            cy: rec.opt_f32("cy")?.unwrap_or(0.5),
            start_deg: rec.opt_f32("start_deg")?.unwrap_or(0.0),
            stops: parse_stops(FieldInput::new(rec.req("stops")?, &format!("{path}.stops")))?,
        }),
        "mesh" => {
            *mesh_count += 1;
            if *mesh_count > max_meshes {
                return Err(format!(
                    "{path}: exceeded maximum mesh count ({max_meshes})"
                ));
            }
            Ok(DesktopPaint::Mesh(parse_mesh(rec)?))
        }
        other => Err(format!("{path}.kind: unsupported paint kind '{other}'")),
    }
}

fn parse_stops(input: FieldInput<'_>) -> Result<Vec<GradientStop>, String> {
    let items = input
        .value
        .as_array()
        .ok_or_else(|| format!("{}: expected array of gradient stops", input.path))?;
    if items.len() < 2 {
        return Err(format!(
            "{}: gradient requires at least 2 stops",
            input.path
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let sp = format!("{}[{i}]", input.path);
        let rec = RecordView::from_value(item, &sp)?;
        let pos = rec.req_f32_checked("pos", |v| (0.0..=1.0).contains(&v), "must be in [0, 1]")?;
        let color = parse_color(rec.req("color")?, &format!("{sp}.color"))?;
        out.push(GradientStop { pos, color });
    }
    Ok(out)
}

fn parse_mesh(rec: RecordView<'_>) -> Result<MeshGrid, String> {
    let rows = rec.req_usize("rows")?;
    let cols = rec.req_usize("cols")?;
    let items = rec
        .req("points")?
        .as_array()
        .ok_or_else(|| format!("{}.points: expected array", rec.path))?;
    if items.len() > MAX_MESH_POINTS {
        return Err(format!(
            "{}.points: exceeded maximum points per mesh ({MAX_MESH_POINTS})",
            rec.path
        ));
    }
    let mut points = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let pp = format!("{}.points[{i}]", rec.path);
        let pm = RecordView::from_value(item, &pp)?;
        let x = pm.req_f32("x")?;
        let y = pm.req_f32("y")?;
        let color = parse_color(pm.req("color")?, &format!("{pp}.color"))?;
        points.push(MeshPoint::new(x, y, color));
    }
    MeshGrid::new(rows, cols, points).map_err(|err| format!("{}: invalid mesh: {err:?}", rec.path))
}

pub(super) fn parse_stroke(
    value: &DesktopValue,
    path: &str,
    mesh_count: &mut usize,
    max_meshes: usize,
) -> Result<StrokeSpec, String> {
    let rec = RecordView::from_value(value, path)?;
    let color = parse_fill(
        rec.req("color")?,
        &format!("{path}.color"),
        mesh_count,
        max_meshes,
    )?;
    let width = rec.req_f32_checked("width", |v| v > 0.0, "must be > 0")?;
    let cap = match rec.opt_str("cap")? {
        None | Some("butt") => StrokeCap::Butt,
        Some("round") => StrokeCap::Round,
        Some("square") => StrokeCap::Square,
        Some(other) => return Err(format!("{path}.cap: invalid value '{other}'")),
    };
    let join = match rec.opt_str("join")? {
        None | Some("miter") => StrokeJoin::Miter,
        Some("round") => StrokeJoin::Round,
        Some("bevel") => StrokeJoin::Bevel,
        Some(other) => return Err(format!("{path}.join: invalid value '{other}'")),
    };
    let dash = match rec.opt("dash") {
        None => Vec::new(),
        Some(v) => parse_non_neg_f32_array(FieldInput::new(v, &format!("{path}.dash")))?,
    };
    let trim_start = rec
        .opt_f32_checked(
            "trim_start",
            |v| (0.0..=1.0).contains(&v),
            "must be in [0, 1]",
        )?
        .unwrap_or(0.0);
    let trim_end = rec
        .opt_f32_checked(
            "trim_end",
            |v| (0.0..=1.0).contains(&v),
            "must be in [0, 1]",
        )?
        .unwrap_or(1.0);
    Ok(StrokeSpec {
        color,
        width,
        cap,
        join,
        dash,
        trim_start,
        trim_end,
    })
}

pub(super) fn parse_transform(value: &DesktopValue, path: &str) -> Result<TransformSpec, String> {
    let rec = RecordView::from_value(value, path)?;
    Ok(TransformSpec {
        translate_x: rec.opt_f32("translate_x")?.unwrap_or(0.0),
        translate_y: rec.opt_f32("translate_y")?.unwrap_or(0.0),
        scale_x: rec.opt_f32("scale_x")?.unwrap_or(1.0),
        scale_y: rec.opt_f32("scale_y")?.unwrap_or(1.0),
        rotate_deg: rec.opt_f32("rotate_deg")?.unwrap_or(0.0),
        origin_x: rec.opt_f32("origin_x")?,
        origin_y: rec.opt_f32("origin_y")?,
    })
}

pub(super) fn parse_binding(value: &DesktopValue, path: &str) -> Result<MessageBinding, String> {
    let rec = RecordView::from_value(value, path)?;
    let include = rec.opt_str("include")?.map(str::to_owned);
    if include.as_deref() == Some("tag") {
        return Err(format!(
            "{path}.include: cannot overwrite reserved field 'tag'"
        ));
    }
    Ok(MessageBinding {
        tag: rec.req_non_empty("tag")?,
        include,
    })
}

pub(super) fn parse_tween(value: &DesktopValue, path: &str) -> Result<TweenSpec, String> {
    let rec = RecordView::from_value(value, path)?;
    let field_items = rec
        .req("fields")?
        .as_array()
        .ok_or_else(|| format!("{path}.fields: expected array of strings"))?;
    if field_items.is_empty() {
        return Err(format!("{path}.fields: must not be empty"));
    }
    let fields = field_items
        .iter()
        .enumerate()
        .map(|(i, f)| {
            f.as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("{path}.fields[{i}]: expected non-empty string"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ms = rec.req_f32_checked("ms", |v| v >= 0.0, "must be >= 0")?;
    let ease = parse_ease(rec.opt_str("ease")?, path)?;
    let delay_ms = rec
        .opt_f32_checked("delay_ms", |v| v >= 0.0, "must be >= 0")?
        .unwrap_or(0.0);
    let on_complete = rec
        .opt("on_complete")
        .map(|v| parse_binding(v, &format!("{path}.on_complete")))
        .transpose()?;
    Ok(TweenSpec {
        fields,
        ms,
        ease,
        delay_ms,
        on_complete,
    })
}

pub(super) fn parse_keyframes_spec(
    value: &DesktopValue,
    path: &str,
) -> Result<KeyframesSpec, String> {
    let rec = RecordView::from_value(value, path)?;
    let keyframes = parse_keyframes(FieldInput::new(
        rec.req("keyframes")?,
        &format!("{path}.keyframes"),
    ))?;
    let on_complete = rec
        .opt("on_complete")
        .map(|v| parse_binding(v, &format!("{path}.on_complete")))
        .transpose()?;
    Ok(KeyframesSpec {
        key: rec.req_non_empty("key")?,
        field: rec.req_non_empty("field")?,
        ms: rec.req_f32_checked("ms", |v| v >= 0.0, "must be >= 0")?,
        ease: parse_ease(rec.opt_str("ease")?, path)?,
        keyframes,
        on_complete,
    })
}

pub(super) fn parse_loop_spec(value: &DesktopValue, path: &str) -> Result<LoopSpec, String> {
    let rec = RecordView::from_value(value, path)?;
    let direction = match rec.opt_str("direction")? {
        None | Some("forward") => TrackLoopDirection::Forward,
        Some("reverse") => TrackLoopDirection::Reverse,
        Some("alternate") => TrackLoopDirection::Alternate,
        Some(other) => return Err(format!("{path}.direction: invalid value '{other}'")),
    };
    let keyframes = parse_keyframes(FieldInput::new(
        rec.req("keyframes")?,
        &format!("{path}.keyframes"),
    ))?;
    Ok(LoopSpec {
        key: rec.req_non_empty("key")?,
        field: rec.req_non_empty("field")?,
        period_ms: rec.req_f32_checked("period_ms", |v| v > 0.0, "must be > 0")?,
        direction,
        rest: rec.req_f32("rest")?,
        keyframes,
    })
}

fn parse_keyframes(input: FieldInput<'_>) -> Result<Vec<TrackKeyframe>, String> {
    let items = input
        .value
        .as_array()
        .ok_or_else(|| format!("{}: expected array of keyframes", input.path))?;
    if items.len() < 2 {
        return Err(format!("{}: requires at least 2 keyframes", input.path));
    }
    let mut out = Vec::with_capacity(items.len());
    let mut prev_offset = -1.0_f32;
    for (i, item) in items.iter().enumerate() {
        let kp = format!("{}[{i}]", input.path);
        let rec = RecordView::from_value(item, &kp)?;
        let offset =
            rec.req_f32_checked("offset", |v| (0.0..=1.0).contains(&v), "must be in [0, 1]")?;
        if offset < prev_offset {
            return Err(format!("{kp}.offset: keyframes must be ordered"));
        }
        prev_offset = offset;
        out.push(TrackKeyframe {
            offset,
            value: rec.req_f32("value")?,
        });
    }
    Ok(out)
}

fn parse_ease(raw: Option<&str>, path: &str) -> Result<EaseKind, String> {
    match raw {
        None | Some("linear") => Ok(EaseKind::Linear),
        Some("ease_in") => Ok(EaseKind::EaseIn),
        Some("ease_out") => Ok(EaseKind::EaseOut),
        Some("ease_in_out") => Ok(EaseKind::EaseInOut),
        Some("spring") => Ok(EaseKind::Spring),
        Some(other) => Err(format!("{path}.ease: invalid easing '{other}'")),
    }
}

fn parse_non_neg_f32_array(input: FieldInput<'_>) -> Result<Vec<f32>, String> {
    let items = match input.value {
        DesktopValue::Array(arr) => arr.as_slice(),
        DesktopValue::Record(r) if r.is_empty() => return Ok(Vec::new()),
        _ => return Err(format!("{}: expected array of numbers", input.path)),
    };
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            item.as_f64()
                .map(|n| n as f32)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .ok_or_else(|| format!("{}[{i}]: expected finite non-negative number", input.path))
        })
        .collect()
}
