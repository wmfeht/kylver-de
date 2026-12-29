// SPDX-License-Identifier: MIT

use super::*;

pub(super) struct Leaf<'a> {
    pub(super) lua: &'a Lua,
    pub(super) table: &'a Table,
    pub(super) node_path: &'a str,
}

impl Leaf<'_> {
    fn field<'a>(&'a self, key: &'a str) -> Field<'a> {
        field(self.table, key, self.node_path)
    }

    pub(super) fn lower(
        &self,
        kind: &str,
        props: NodeProps,
        path: &str,
    ) -> Result<ViewNode, LuauError> {
        match kind {
            "spacer" => self.spacer(props),
            "bar_icon_button" => self.bar_icon_button(props),
            "text" => self.text(props),
            "icon" => self.icon(props),
            "marquee" => self.marquee(props),
            "image" => self.image(props),
            "dot" => self.dot(props),
            "button" => self.button(props),
            "toggle" => self.toggle(props),
            "slider" => self.slider(props),
            "dropdown" => self.dropdown(props),
            "segmented" => self.segmented(props),
            "text_field" => self.text_field(props),
            "number_field" => self.number_field(props),
            "progress" => self.progress(props),
            "separator" => self.separator(props),
            "menu_row" => self.menu_row(props),
            "canvas" => self.canvas(props),
            unknown => Err(err(path, format!("unknown ViewNode kind '{unknown}'"))),
        }
    }

    fn disabled(&self) -> Result<bool, LuauError> {
        Ok(self.field("disabled").opt_bool()?.unwrap_or(false))
    }
    fn on_change(&self) -> Result<Option<ActionRef>, LuauError> {
        lower_opt_action(self.lua, self.table, "on_change", self.node_path)
    }

    fn spacer(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::Spacer {
            flex: self.field("flex").opt_f32()?.unwrap_or(1.0),
            props,
        })
    }

    fn bar_icon_button(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        let slot = match self.field("slot").opt_string()?.as_deref() {
            None | Some("icon") => BarSlotKind::Icon,
            Some("status") => BarSlotKind::Status,
            Some(other) => {
                return Err(err(
                    &format!("{}.slot", self.node_path),
                    format!("invalid bar slot '{other}', expected 'icon' or 'status'"),
                ));
            }
        };
        let opacity = self.field("opacity").opt_f32()?;
        let color = self.field("color").opt_string()?;
        Ok(ViewNode::BarIconButton {
            props,
            glyph: self.field("glyph").opt_string()?,
            svg: self.field("svg").opt_string()?,
            font_family: self.field("font_family").opt_string()?,
            slot,
            active: self.field("active").opt_bool()?.unwrap_or(false),
            opacity,
            color,
            label: self.field("label").opt_string()?,
        })
    }

    fn text(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        let text = self.field("text").req_string()?;
        let align = parse_text_align(
            self.field("align").opt_string()?.as_deref(),
            &format!("{}.align", self.node_path),
        )?;
        Ok(ViewNode::Text { props, text, align })
    }

    fn icon(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        let source = if let Some(glyph) = self.field("glyph").opt_string()? {
            IconSource::Glyph(glyph)
        } else if let Some(svg) = self.field("svg").opt_string()? {
            IconSource::Svg(svg)
        } else if let Some(named) = self.field("name").opt_string()? {
            IconSource::Named(named)
        } else {
            return Err(err(
                self.node_path,
                "icon requires one of 'glyph', 'svg', or 'name'",
            ));
        };
        Ok(ViewNode::Icon {
            props,
            source,
            size: self.field("size").opt_f32()?,
            font_family: self.field("font_family").opt_string()?,
            color: self.field("color").opt_string()?,
        })
    }

    fn marquee(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::Marquee {
            props,
            text: self.field("text").req_string()?,
            max_width: self.field("max_width").opt_f32()?,
            speed_px_per_sec: self.field("speed_px_per_sec").opt_f32()?,
            paused: self.field("paused").opt_bool()?.unwrap_or(false),
            gap: self.field("gap").opt_f32()?,
        })
    }

    fn image(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        let fit = match self.field("fit").opt_string()?.as_deref() {
            None | Some("contain") => ImageFit::Contain,
            Some("cover") => ImageFit::Cover,
            Some("fill") => ImageFit::Fill,
            Some("none") => ImageFit::None,
            Some(other) => {
                return Err(err(
                    &format!("{}.fit", self.node_path),
                    format!("invalid image fit '{other}'"),
                ));
            }
        };
        Ok(ViewNode::Image {
            props,
            source: self.field("source").req_string()?,
            width: self.field("width").opt_f32()?,
            height: self.field("height").opt_f32()?,
            symbolic_tint: self.field("symbolic_tint").opt_bool()?.unwrap_or(false),
            fit,
            decode_width: self.field("decode_width").opt_pos_f32()?,
            decode_height: self.field("decode_height").opt_pos_f32()?,
            placeholder_bg: self.field("placeholder_bg").opt_string()?,
            anchor: lower_opt_image_anchor(self.table, "anchor", self.node_path)?,
        })
    }

    fn dot(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::Dot {
            props,
            diameter: self.field("diameter").opt_f32()?.unwrap_or(10.0),
            fill: self.field("fill").opt_string()?,
            border_color: self.field("border_color").opt_string()?,
            border_width: self.field("border_width").opt_f32()?,
        })
    }

    fn button(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        let variant = match self.field("variant").opt_string()?.as_deref() {
            None | Some("default") => ButtonVariant::Default,
            Some("primary") => ButtonVariant::Primary,
            Some("ghost") => ButtonVariant::Ghost,
            Some("danger") => ButtonVariant::Danger,
            Some("pill") => ButtonVariant::Pill,
            Some(other) => {
                return Err(err(
                    &format!("{}.variant", self.node_path),
                    format!("invalid button variant '{other}'"),
                ));
            }
        };
        Ok(ViewNode::Button {
            props,
            label: self.field("label").req_string()?,
            icon: self.field("icon").opt_string()?,
            icon_color: self.field("icon_color").opt_string()?,
            variant,
            disabled: self.disabled()?,
            active: self.field("active").opt_bool()?.unwrap_or(false),
        })
    }

    fn toggle(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::Toggle {
            props,
            label: self.field("label").req_string()?,
            description: self.field("description").opt_string()?,
            checked: self.field("checked").opt_bool()?.unwrap_or(false),
            disabled: self.disabled()?,
            on_change: self.on_change()?,
        })
    }

    fn slider(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        let min = self.field("min").opt_f64()?.unwrap_or(0.0);
        let max = self.field("max").opt_f64()?.unwrap_or(100.0);
        if min > max {
            return Err(err(
                self.node_path,
                format!("slider min ({min}) must be <= max ({max})"),
            ));
        }
        let value = self.field("value").opt_f64()?.unwrap_or(min);
        let ticks = lower_slider_ticks(self.table, self.node_path)?;
        Ok(ViewNode::Slider {
            props,
            label: self.field("label").opt_string()?,
            min,
            max,
            step: self.field("step").opt_f64()?,
            value,
            unit: self.field("unit").opt_string()?,
            ticks,
            muted: self.field("muted").opt_bool()?.unwrap_or(false),
            disabled: self.disabled()?,
            on_change: self.on_change()?,
            on_commit: lower_opt_action(self.lua, self.table, "on_commit", self.node_path)?,
        })
    }

    fn dropdown(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::Dropdown {
            props,
            label: self.field("label").opt_string()?,
            icon: self.field("icon").opt_string()?,
            icon_color: self.field("icon_color").opt_string()?,
            selected: self.field("selected").opt_string()?,
            options: lower_choice_options(self.table, self.node_path)?,
            placeholder: self.field("placeholder").opt_string()?,
            disabled: self.disabled()?,
            on_change: self.on_change()?,
        })
    }

    fn segmented(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::Segmented {
            props,
            selected: self.field("selected").opt_string()?,
            options: lower_choice_options(self.table, self.node_path)?,
            disabled: self.disabled()?,
            on_change: self.on_change()?,
        })
    }

    fn text_field(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::TextField {
            props,
            value: self.field("value").opt_string()?.unwrap_or_default(),
            placeholder: self.field("placeholder").opt_string()?,
            secret: self.field("secret").opt_bool()?.unwrap_or(false),
            autofocus: self.field("autofocus").opt_bool()?.unwrap_or(false),
            disabled: self.disabled()?,
            on_change: self.on_change()?,
            on_submit: lower_opt_action(self.lua, self.table, "on_submit", self.node_path)?,
        })
    }

    fn number_field(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::NumberField {
            props,
            label: self.field("label").opt_string()?,
            value: self.field("value").opt_f64()?.unwrap_or(0.0),
            min: self.field("min").opt_f64()?,
            max: self.field("max").opt_f64()?,
            step: self.field("step").opt_f64()?,
            unit: self.field("unit").opt_string()?,
            disabled: self.disabled()?,
            on_change: self.on_change()?,
            on_commit: lower_opt_action(self.lua, self.table, "on_commit", self.node_path)?,
        })
    }

    fn progress(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::Progress {
            props,
            fraction: self
                .field("fraction")
                .opt_f32()?
                .unwrap_or(0.0)
                .clamp(0.0, 1.0),
            tick: self.field("tick").opt_f32()?,
            pulsing: self.field("pulsing").opt_bool()?.unwrap_or(false),
            striped: self.field("striped").opt_bool()?.unwrap_or(false),
            height: self.field("height").opt_f32()?,
            color: self.field("color").opt_string()?,
            track_color: self.field("track_color").opt_string()?,
        })
    }

    fn separator(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        Ok(ViewNode::Separator {
            props,
            vertical: self.field("vertical").opt_bool()?.unwrap_or(false),
        })
    }

    fn menu_row(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        let checked = self.field("checked").opt_bool()?;
        Ok(ViewNode::MenuRow {
            props,
            label: self.field("label").req_string()?,
            subtitle: self.field("subtitle").opt_string()?,
            icon: self.field("icon").opt_string()?,
            trailing_text: self.field("trailing_text").opt_string()?,
            checked: checked.unwrap_or(false),
            checkable: checked.is_some(),
            has_submenu: self.field("has_submenu").opt_bool()?.unwrap_or(false),
            disabled: self.disabled()?,
            danger: self.field("danger").opt_bool()?.unwrap_or(false),
        })
    }

    fn canvas(&self, props: NodeProps) -> Result<ViewNode, LuauError> {
        let width = self.field("width").req_f32()?;
        let height = self.field("height").req_f32()?;
        let ops = canvas::lower_canvas_ops(self.table, self.node_path)?;
        Ok(ViewNode::Canvas {
            props,
            width,
            height,
            ops,
        })
    }
}

fn parse_align_axis(raw: &str, path: &str) -> Result<Align, LuauError> {
    match raw {
        "start" | "left" | "top" => Ok(Align::Start),
        "center" => Ok(Align::Center),
        "end" | "right" | "bottom" => Ok(Align::End),
        other => Err(err(
            path,
            format!("invalid anchor alignment '{other}', expected 'start', 'center', or 'end'"),
        )),
    }
}

fn lower_opt_image_anchor(
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Option<ImageAnchor>, LuauError> {
    let field_path = format!("{path}.{key}");
    match field(table, key, path).raw()? {
        Value::Nil => Ok(None),
        Value::String(s) => {
            let raw = s.to_str().map_err(|e| err(&field_path, e.to_string()))?;
            let anchor = match &*raw {
                "center" => ImageAnchor::Center,
                "top" => ImageAnchor::Top,
                "bottom" => ImageAnchor::Bottom,
                "left" => ImageAnchor::Left,
                "right" => ImageAnchor::Right,
                "top-left" | "top_left" => ImageAnchor::TopLeft,
                "top-right" | "top_right" => ImageAnchor::TopRight,
                "bottom-left" | "bottom_left" => ImageAnchor::BottomLeft,
                "bottom-right" | "bottom_right" => ImageAnchor::BottomRight,
                other => {
                    return Err(err(&field_path, format!("invalid image anchor '{other}'")));
                }
            };
            Ok(Some(anchor))
        }
        Value::Table(t) => {
            if t.raw_len() != 2 {
                return Err(err(
                    &field_path,
                    format!(
                        "image anchor pair must have 2 elements, got {}",
                        t.raw_len()
                    ),
                ));
            }
            let x_str = anchor_axis(&t, 1, &field_path)?;
            let y_str = anchor_axis(&t, 2, &field_path)?;
            let ax = parse_align_axis(&x_str, &format!("{field_path}[1]"))?;
            let ay = parse_align_axis(&y_str, &format!("{field_path}[2]"))?;
            let anchor = match (ax, ay) {
                (Align::Start, Align::Start) => ImageAnchor::TopLeft,
                (Align::Center, Align::Start) => ImageAnchor::Top,
                (Align::End, Align::Start) => ImageAnchor::TopRight,
                (Align::Start, Align::Center) => ImageAnchor::Left,
                (Align::Center, Align::Center) => ImageAnchor::Center,
                (Align::End, Align::Center) => ImageAnchor::Right,
                (Align::Start, Align::End) => ImageAnchor::BottomLeft,
                (Align::Center, Align::End) => ImageAnchor::Bottom,
                (Align::End, Align::End) => ImageAnchor::BottomRight,
                _ => ImageAnchor::Center,
            };
            Ok(Some(anchor))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected image anchor string or [x_align, y_align] pair, got {}",
                other.type_name()
            ),
        )),
    }
}

fn anchor_axis(t: &Table, index: usize, field_path: &str) -> Result<String, LuauError> {
    let axis = match t
        .raw_get::<Value>(index)
        .map_err(|e| err(&format!("{field_path}[{index}]"), e.to_string()))?
    {
        Value::String(s) => s
            .to_str()
            .map_err(|e| err(&format!("{field_path}[{index}]"), e.to_string()))?
            .to_owned(),
        other => {
            return Err(err(
                &format!("{field_path}[{index}]"),
                format!("expected alignment string, got {}", other.type_name()),
            ));
        }
    };
    Ok(axis)
}

fn lower_choice_options(table: &Table, path: &str) -> Result<Vec<ChoiceOption>, LuauError> {
    let field_path = format!("{path}.options");
    let list = match field(table, "options", path).raw()? {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(err(
                &field_path,
                format!("expected options table, got {}", other.type_name()),
            ));
        }
    };
    let mut out = Vec::new();
    for i in 1..=list.raw_len() {
        let item_path = format!("{field_path}[{i}]");
        match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&item_path, e.to_string()))?
        {
            Value::String(s) => {
                let text = s
                    .to_str()
                    .map_err(|e| err(&item_path, e.to_string()))?
                    .to_owned();
                out.push(ChoiceOption {
                    value: text.clone(),
                    label: text,
                    icon: None,
                    disabled: false,
                });
            }
            Value::Table(t) => {
                let value = field(&t, "value", &item_path).req_string()?;
                let label = field(&t, "label", &item_path)
                    .opt_string()?
                    .unwrap_or_else(|| value.clone());
                out.push(ChoiceOption {
                    value,
                    label,
                    icon: field(&t, "icon", &item_path).opt_string()?,
                    disabled: field(&t, "disabled", &item_path)
                        .opt_bool()?
                        .unwrap_or(false),
                });
            }
            other => {
                return Err(err(
                    &item_path,
                    format!("expected string or option table, got {}", other.type_name()),
                ));
            }
        }
    }
    Ok(out)
}

fn lower_slider_ticks(table: &Table, path: &str) -> Result<Vec<SliderTick>, LuauError> {
    let field_path = format!("{path}.ticks");
    let list = match field(table, "ticks", path).raw()? {
        Value::Nil => return Ok(Vec::new()),
        Value::Table(t) => t,
        other => {
            return Err(err(
                &field_path,
                format!("expected ticks table, got {}", other.type_name()),
            ));
        }
    };
    let mut out = Vec::new();
    for i in 1..=list.raw_len() {
        let item_path = format!("{field_path}[{i}]");
        match list
            .raw_get::<Value>(i)
            .map_err(|e| err(&item_path, e.to_string()))?
        {
            Value::Number(v) => out.push(SliderTick {
                value: v,
                label: None,
                snap: false,
                snap_threshold: None,
            }),
            Value::Integer(v) => out.push(SliderTick {
                value: v as f64,
                label: None,
                snap: false,
                snap_threshold: None,
            }),
            Value::Table(t) => out.push(SliderTick {
                value: field(&t, "value", &item_path).req_f64()?,
                label: field(&t, "label", &item_path).opt_string()?,
                snap: field(&t, "snap", &item_path).opt_bool()?.unwrap_or(false),
                snap_threshold: field(&t, "snap_threshold", &item_path).opt_f64()?,
            }),
            other => {
                return Err(err(
                    &item_path,
                    format!("expected number or tick table, got {}", other.type_name()),
                ));
            }
        }
    }
    Ok(out)
}
