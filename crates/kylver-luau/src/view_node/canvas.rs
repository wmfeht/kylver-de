// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn lower_canvas_ops(table: &Table, path: &str) -> Result<Vec<CanvasOp>, LuauError> {
    let ops_val = match field(table, "ops", path).raw()? {
        Value::Nil => field(table, "draw", path).raw()?,
        val => val,
    };
    let list = match ops_val {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(err(
                &format!("{path}.ops"),
                format!(
                    "expected array table of draw ops, got {}",
                    other.type_name()
                ),
            ));
        }
    };

    let mut out = Vec::new();
    for i in 1..=list.raw_len() {
        let op_path = format!("{path}.ops[{i}]");
        let item = match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&op_path, e.to_string()))?
        {
            Value::Table(t) => t,
            Value::Nil => continue,
            other => {
                return Err(err(
                    &op_path,
                    format!("canvas op must be a table, got {}", other.type_name()),
                ));
            }
        };

        out.push(
            DrawOp {
                item: &item,
                op_path: &op_path,
            }
            .lower()?,
        );
    }
    Ok(out)
}

struct DrawOp<'a> {
    item: &'a Table,
    op_path: &'a str,
}

struct Paint {
    fill: Option<String>,
    stroke: Option<String>,
    stroke_width: Option<f32>,
}

impl DrawOp<'_> {
    fn field<'a>(&'a self, key: &'a str) -> Field<'a> {
        field(self.item, key, self.op_path)
    }

    fn paint(&self) -> Result<Paint, LuauError> {
        Ok(Paint {
            fill: self.field("fill").opt_string()?,
            stroke: self.field("stroke").opt_string()?,
            stroke_width: self.field("stroke_width").opt_f32()?,
        })
    }

    fn lower(&self) -> Result<CanvasOp, LuauError> {
        let op_kind = self
            .field("op")
            .opt_string()?
            .or(self.field("kind").opt_string()?)
            .or(self.field("type").opt_string()?)
            .or_else(|| match self.item.raw_get::<Value>(1) {
                Ok(Value::String(s)) => s.to_str().ok().map(|v| v.to_owned()),
                _ => None,
            })
            .ok_or_else(|| {
                err(
                    self.op_path,
                    "canvas op missing kind ('op', 'kind', or positional [1])",
                )
            })?;

        match op_kind.as_str() {
            "rect" => self.rect(),
            "circle" => self.circle(),
            "arc" => self.arc(),
            "line" => self.line(),
            "polyline" => self.polyline(),
            "polygon" | "poly" => self.polygon(),
            "text" => self.text(),
            "pixels" => self.pixels(),
            unknown => Err(err(self.op_path, format!("unknown canvas op '{unknown}'"))),
        }
    }

    fn rect(&self) -> Result<CanvasOp, LuauError> {
        let x = self.field("x").opt_f32()?.unwrap_or(0.0);
        let y = self.field("y").opt_f32()?.unwrap_or(0.0);
        let width = self.field("width").req_f32()?;
        let height = self.field("height").req_f32()?;
        let paint = self.paint()?;
        Ok(CanvasOp::Rect {
            x,
            y,
            width,
            height,
            fill: paint.fill,
            stroke: paint.stroke,
            stroke_width: paint.stroke_width,
            radius: self.field("radius").opt_f32()?,
        })
    }

    fn center(&self) -> Result<(f32, f32), LuauError> {
        Ok((
            self.field("cx")
                .opt_f32()?
                .or(self.field("x").opt_f32()?)
                .unwrap_or(0.0),
            self.field("cy")
                .opt_f32()?
                .or(self.field("y").opt_f32()?)
                .unwrap_or(0.0),
        ))
    }

    fn circle(&self) -> Result<CanvasOp, LuauError> {
        let (cx, cy) = self.center()?;
        let radius = self.field("radius").req_f32()?;
        let paint = self.paint()?;
        Ok(CanvasOp::Circle {
            cx,
            cy,
            radius,
            fill: paint.fill,
            stroke: paint.stroke,
            stroke_width: paint.stroke_width,
        })
    }

    fn arc(&self) -> Result<CanvasOp, LuauError> {
        let (cx, cy) = self.center()?;
        let radius = self.field("radius").req_f32()?;
        let start_angle = self.field("start_angle").req_f32()?;
        let end_angle = self.field("end_angle").req_f32()?;
        let paint = self.paint()?;
        Ok(CanvasOp::Arc {
            cx,
            cy,
            radius,
            start_angle,
            end_angle,
            fill: paint.fill,
            stroke: paint.stroke,
            stroke_width: paint.stroke_width,
        })
    }

    fn line(&self) -> Result<CanvasOp, LuauError> {
        Ok(CanvasOp::Line {
            x1: self.field("x1").req_f32()?,
            y1: self.field("y1").req_f32()?,
            x2: self.field("x2").req_f32()?,
            y2: self.field("y2").req_f32()?,
            stroke: self
                .field("stroke")
                .opt_string()?
                .unwrap_or_else(|| "bar.fg".to_owned()),
            stroke_width: self.field("stroke_width").opt_f32()?,
        })
    }

    fn polyline(&self) -> Result<CanvasOp, LuauError> {
        Ok(CanvasOp::Polyline {
            points: lower_canvas_points(self.item, self.op_path)?,
            stroke: self
                .field("stroke")
                .opt_string()?
                .unwrap_or_else(|| "bar.fg".to_owned()),
            stroke_width: self.field("stroke_width").opt_f32()?,
            closed: self.field("closed").opt_bool()?.unwrap_or(false),
        })
    }

    fn polygon(&self) -> Result<CanvasOp, LuauError> {
        let points = lower_canvas_points(self.item, self.op_path)?;
        let paint = self.paint()?;
        Ok(CanvasOp::Polygon {
            points,
            fill: paint.fill,
            stroke: paint.stroke,
            stroke_width: paint.stroke_width,
        })
    }

    fn text(&self) -> Result<CanvasOp, LuauError> {
        Ok(CanvasOp::Text {
            x: self.field("x").opt_f32()?.unwrap_or(0.0),
            y: self.field("y").opt_f32()?.unwrap_or(0.0),
            text: self.field("text").req_string()?,
            color: self.field("color").opt_string()?,
            font_size: self.field("font_size").opt_f32()?,
            font_family: self.field("font_family").opt_string()?,
            align: parse_text_align(
                self.field("align").opt_string()?.as_deref(),
                &format!("{}.align", self.op_path),
            )?,
        })
    }

    fn pixels(&self) -> Result<CanvasOp, LuauError> {
        let width = self.field("width").req_u32()?;
        let height = self.field("height").req_u32()?;
        let rgba = lower_bytes(self.item, "rgba", self.op_path)?;
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if rgba.len() != expected {
            return Err(err(
                &format!("{}.rgba", self.op_path),
                format!(
                    "pixels rgba length {} does not match {width}x{height}x4 ({expected})",
                    rgba.len()
                ),
            ));
        }
        Ok(CanvasOp::Pixels {
            x: self.field("x").opt_f32()?.unwrap_or(0.0),
            y: self.field("y").opt_f32()?.unwrap_or(0.0),
            width,
            height,
            draw_width: self.field("draw_width").opt_f32()?,
            draw_height: self.field("draw_height").opt_f32()?,
            rgba,
        })
    }
}

fn lower_canvas_points(table: &Table, path: &str) -> Result<Vec<CanvasPoint>, LuauError> {
    let field_path = format!("{path}.points");
    let list = match field(table, "points", path).raw()? {
        Value::Table(t) => t,
        Value::Nil => return Ok(Vec::new()),
        other => {
            return Err(err(
                &field_path,
                format!("expected points array table, got {}", other.type_name()),
            ));
        }
    };
    let mut points = Vec::new();
    for i in 1..=list.raw_len() {
        let pt_path = format!("{field_path}[{i}]");
        let pt_table = match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&pt_path, e.to_string()))?
        {
            Value::Table(t) => t,
            other => {
                return Err(err(
                    &pt_path,
                    format!(
                        "point must be {{ x, y }} or {{ x = .., y = .. }}, got {}",
                        other.type_name()
                    ),
                ));
            }
        };
        let x = match field(&pt_table, "x", &pt_path).opt_f32()? {
            Some(v) => v,
            None => get_pos_f32(&pt_table, 1, &pt_path)?,
        };
        let y = match field(&pt_table, "y", &pt_path).opt_f32()? {
            Some(v) => v,
            None => get_pos_f32(&pt_table, 2, &pt_path)?,
        };
        points.push(CanvasPoint { x, y });
    }
    Ok(points)
}

fn lower_bytes(table: &Table, key: &str, path: &str) -> Result<Vec<u8>, LuauError> {
    let field_path = format!("{path}.{key}");
    match field(table, key, path).raw()? {
        Value::Buffer(buf) => Ok(buf.to_vec()),
        Value::String(s) => Ok(s.as_bytes().to_vec()),
        Value::Table(t) => byte_array(&t, &field_path),
        other => Err(err(
            &field_path,
            format!(
                "expected buffer, string, or byte array, got {}",
                other.type_name()
            ),
        )),
    }
}

fn byte_array(t: &Table, field_path: &str) -> Result<Vec<u8>, LuauError> {
    let len = t.raw_len();
    let mut bytes = Vec::with_capacity(len);
    for i in 1..=len {
        let val: Value = t
            .raw_get(i)
            .map_err(|e| err(&format!("{field_path}[{i}]"), e.to_string()))?;
        let byte = match val {
            Value::Integer(n) if (0..=255).contains(&n) => n as u8,
            Value::Number(n) if (0.0..=255.0).contains(&n) => n as u8,
            other => {
                return Err(err(
                    &format!("{field_path}[{i}]"),
                    format!("expected byte 0..=255, got {}", other.type_name()),
                ));
            }
        };
        bytes.push(byte);
    }
    Ok(bytes)
}
