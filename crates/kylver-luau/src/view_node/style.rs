// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn lower_props(
    lua: &Lua,
    table: &Table,
    path: &str,
    kind: &str,
) -> Result<NodeProps, LuauError> {
    let style_table = match field(table, "style", path).raw()? {
        Value::Table(t) => Some(t),
        Value::Nil => None,
        other => {
            return Err(err(
                &format!("{path}.style"),
                format!("expected table, got {}", other.type_name()),
            ));
        }
    };
    let s = style_table.as_ref().unwrap_or(table);
    let align = if style_table.is_none() && kind == "text" {
        None
    } else {
        lower_opt_align(field(s, "align", path))?
    };

    let style = lower_style(s, path, align)?;
    let events = ActionBinding {
        key: field(table, "key", path).opt_string()?,
        a11y_label: field(table, "a11y_label", path).opt_string()?,
        tooltip: field(table, "tooltip", path).opt_string()?,
        hit_region: field(table, "hit_region", path)
            .opt_bool()?
            .unwrap_or(false),
        on_press: lower_opt_action(lua, table, "on_press", path)?,
        on_secondary_press: lower_opt_action(lua, table, "on_secondary_press", path)?,
        on_middle_press: lower_opt_action(lua, table, "on_middle_press", path)?,
        on_double_press: lower_opt_action(lua, table, "on_double_press", path)?,
        on_wheel: lower_opt_action(lua, table, "on_wheel", path)?,
        on_hover_change: lower_opt_action(lua, table, "on_hover_change", path)?,
        on_collapsed: lower_opt_action(lua, table, "on_collapsed", path)?.map(Box::new),
        on_drag: lower_opt_action(lua, table, "on_drag", path)?,
        on_key: lower_opt_action(lua, table, "on_key", path)?,
        focus_after_press: field(table, "focus_after_press", path).opt_string()?,
    };

    Ok(NodeProps { style, events })
}

fn lower_style(s: &Table, path: &str, align: Option<Align>) -> Result<NodeStyle, LuauError> {
    Ok(NodeStyle {
        width: field(s, "width", path).opt_f32()?,
        height: field(s, "height", path).opt_f32()?,
        min_width: field(s, "min_width", path).opt_f32()?,
        max_width: field(s, "max_width", path).opt_f32()?,
        min_height: field(s, "min_height", path).opt_f32()?,
        max_height: field(s, "max_height", path).opt_f32()?,
        flex: field(s, "flex", path).opt_f32()?,
        padding: lower_opt_insets(field(s, "padding", path))?,
        margin: lower_opt_insets(field(s, "margin", path))?,
        gap: field(s, "gap", path).opt_f32()?,
        align,
        justify: lower_opt_justify(field(s, "justify", path))?,
        clip: field(s, "clip", path).opt_bool()?.unwrap_or(false),
        opacity: field(s, "opacity", path).opt_finite_f32()?,
        bg: field(s, "bg", path).opt_string()?,
        border_color: field(s, "border_color", path).opt_string()?,
        border_width: field(s, "border_width", path).opt_f32()?,
        radius: field(s, "radius", path).opt_f32()?,
        corners: lower_opt_corners(field(s, "corners", path))?,
        color: field(s, "color", path).opt_string()?,
        font_family: field(s, "font_family", path).opt_string()?,
        font_size: field(s, "font_size", path).opt_f32()?,
        font_weight: lower_opt_font_weight(field(s, "font_weight", path))?,
        italic: field(s, "italic", path).opt_bool()?.unwrap_or(false),
        wrap: field(s, "wrap", path).opt_bool()?.unwrap_or(false),
        ellipsize: field(s, "ellipsize", path).opt_bool()?.unwrap_or(false),
        z_index: field(s, "z_index", path).opt_i32()?,
        x: field(s, "x", path).opt_finite_f32()?,
        y: field(s, "y", path).opt_finite_f32()?,
        translate_x: field(s, "translate_x", path).opt_finite_f32()?,
        translate_y: field(s, "translate_y", path).opt_finite_f32()?,
        scale: field(s, "scale", path).opt_finite_f32()?,
        rotate_deg: field(s, "rotate_deg", path).opt_finite_f32()?,
        origin: lower_opt_origin(field(s, "origin", path))?,
        press_scale: field(s, "press_scale", path).opt_non_neg_f32()?,
        motion: lower_opt_spring(field(s, "motion", path))?,
        transition: lower_opt_transition(field(s, "transition", path))?,
        matched_id: field(s, "matched_id", path).opt_string()?,
        matched_in_place: field(s, "matched_in_place", path)
            .opt_bool()?
            .unwrap_or(false),
        enter_delay: field(s, "enter_delay", path).opt_non_neg_f32()?,
        loop_opacity: lower_opt_loop_opacity(field(s, "loop_opacity", path))?,
        loop_rotate: lower_opt_loop_rotate(field(s, "loop_rotate", path))?,
        effect_sequence: lower_opt_effect_sequence(field(s, "effect_sequence", path))?,
        clip_fade: lower_opt_clip_fade(field(s, "clip_fade", path))?,
        backdrop_blur: field(s, "backdrop_blur", path).opt_non_neg_f32()?,
        gradient: lower_opt_gradient(field(s, "gradient", path))?,
        shadow: lower_opt_shadows(field(s, "shadow", path))?,
        surface_effects: lower_opt_surface_effects(field(s, "surface_effects", path))?,
        hover_bg: field(s, "hover_bg", path).opt_string()?,
        hover_border: field(s, "hover_border", path).opt_string()?,
        raise: field(s, "raise", path).opt_bool()?.unwrap_or(false),
        cache: field(s, "cache", path).opt_bool()?.unwrap_or(false),
    })
}

fn lower_opt_insets(input: Field<'_>) -> Result<Option<EdgeInsets>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::Number(n) => Ok(Some(EdgeInsets::all(n as f32))),
        Value::Integer(n) => Ok(Some(EdgeInsets::all(n as f32))),
        Value::Table(t) => {
            if let Some(v) =
                field(&t, "v", &field_path)
                    .opt_f32()?
                    .or(field(&t, "vertical", &field_path).opt_f32()?)
            {
                let h = field(&t, "h", &field_path)
                    .opt_f32()?
                    .or(field(&t, "horizontal", &field_path).opt_f32()?)
                    .unwrap_or(0.0);
                return Ok(Some(EdgeInsets::symmetric(v, h)));
            }
            if let Some(h) =
                field(&t, "h", &field_path)
                    .opt_f32()?
                    .or(field(&t, "horizontal", &field_path).opt_f32()?)
            {
                return Ok(Some(EdgeInsets::symmetric(0.0, h)));
            }
            let top = field(&t, "top", &field_path).opt_f32()?.unwrap_or(0.0);
            let right = field(&t, "right", &field_path).opt_f32()?.unwrap_or(0.0);
            let bottom = field(&t, "bottom", &field_path).opt_f32()?.unwrap_or(0.0);
            let left = field(&t, "left", &field_path).opt_f32()?.unwrap_or(0.0);
            Ok(Some(EdgeInsets {
                top,
                right,
                bottom,
                left,
            }))
        }
        other => Err(err(
            &field_path,
            format!("expected number or insets table, got {}", other.type_name()),
        )),
    }
}

fn lower_opt_align(input: Field<'_>) -> Result<Option<Align>, LuauError> {
    match input.opt_string()?.as_deref() {
        None => Ok(None),
        Some("start") => Ok(Some(Align::Start)),
        Some("center") => Ok(Some(Align::Center)),
        Some("end") => Ok(Some(Align::End)),
        Some("stretch") => Ok(Some(Align::Stretch)),
        Some(other) => Err(err(&input.path(), format!("invalid align '{other}'"))),
    }
}

fn lower_opt_justify(input: Field<'_>) -> Result<Option<Justify>, LuauError> {
    match input.opt_string()?.as_deref() {
        None => Ok(None),
        Some("start") => Ok(Some(Justify::Start)),
        Some("center") => Ok(Some(Justify::Center)),
        Some("end") => Ok(Some(Justify::End)),
        Some("space-between" | "space_between" | "between") => Ok(Some(Justify::SpaceBetween)),
        Some("space-around" | "space_around" | "around") => Ok(Some(Justify::SpaceAround)),
        Some("space-evenly" | "space_evenly" | "evenly") => Ok(Some(Justify::SpaceEvenly)),
        Some(other) => Err(err(&input.path(), format!("invalid justify '{other}'"))),
    }
}

fn lower_opt_font_weight(input: Field<'_>) -> Result<Option<FontWeight>, LuauError> {
    match input.opt_string()?.as_deref() {
        None => Ok(None),
        Some("thin") => Ok(Some(FontWeight::Thin)),
        Some("light") => Ok(Some(FontWeight::Light)),
        Some("normal" | "regular") => Ok(Some(FontWeight::Normal)),
        Some("medium") => Ok(Some(FontWeight::Medium)),
        Some("semibold" | "semi-bold" | "semi_bold") => Ok(Some(FontWeight::SemiBold)),
        Some("bold") => Ok(Some(FontWeight::Bold)),
        Some("extrabold" | "extra-bold" | "extra_bold") => Ok(Some(FontWeight::ExtraBold)),
        Some(other) => Err(err(&input.path(), format!("invalid font_weight '{other}'"))),
    }
}

const VALID_SPRING_PRESETS: &[&str] = &[
    "instant", "snap", "settle", "reflow", "glide", "morph", "pop", "drift", "none",
];

fn validate_spring_preset(preset: &str, path: &str) -> Result<SpringSpec, LuauError> {
    if VALID_SPRING_PRESETS.contains(&preset) {
        Ok(SpringSpec::Preset(preset.to_owned()))
    } else {
        Err(err(
            path,
            format!(
                "invalid spring preset '{preset}', expected one of: {}",
                VALID_SPRING_PRESETS.join(", ")
            ),
        ))
    }
}

fn lower_opt_spring(input: Field<'_>) -> Result<Option<SpringSpec>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::String(s) => {
            let preset = s.to_str().map_err(|e| err(&field_path, e.to_string()))?;
            validate_spring_preset(&preset, &field_path).map(Some)
        }
        Value::Table(t) => {
            if let Some(preset) = field(&t, "preset", &field_path).opt_string()? {
                return validate_spring_preset(&preset, &format!("{field_path}.preset")).map(Some);
            }
            let duration = field(&t, "duration", &field_path).req_non_neg_f32()?;
            let bounce = field(&t, "bounce", &field_path)
                .opt_finite_f32()?
                .unwrap_or(0.0)
                .clamp(-1.0, 1.0);
            Ok(Some(SpringSpec::Custom { duration, bounce }))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected spring preset string or {{ duration, bounce? }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_transition(input: Field<'_>) -> Result<Option<TransitionSpec>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::Table(t) => Ok(Some(TransitionSpec {
            opacity: field(&t, "opacity", &field_path).opt_finite_f32()?,
            scale: field(&t, "scale", &field_path).opt_finite_f32()?,
            offset_x: field(&t, "offset_x", &field_path).opt_finite_f32()?,
            offset_y: field(&t, "offset_y", &field_path).opt_finite_f32()?,
            blur: field(&t, "blur", &field_path).opt_non_neg_f32()?,
            enter_spring: lower_opt_spring(field(&t, "enter_spring", &field_path))?,
            exit_spring: lower_opt_spring(field(&t, "exit_spring", &field_path))?,
            enter_in_instant: field(&t, "enter_in_instant", &field_path)
                .opt_bool()?
                .unwrap_or(false),
        })),
        other => Err(err(
            &field_path,
            format!("expected transition table, got {}", other.type_name()),
        )),
    }
}

fn lower_opt_loop_opacity(input: Field<'_>) -> Result<Option<LoopOpacitySpec>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let period = field(&t, "period", &field_path)
                .opt_finite_f32()?
                .ok_or_else(|| err(&format!("{field_path}.period"), "missing required number"))?
                .clamp(0.1, 3600.0);
            let low = field(&t, "low", &field_path)
                .opt_finite_f32()?
                .unwrap_or_else(default_loop_opacity_low)
                .clamp(0.0, 1.0);
            let high = field(&t, "high", &field_path)
                .opt_finite_f32()?
                .unwrap_or_else(default_loop_opacity_high)
                .clamp(0.0, 1.0);
            let fps = field(&t, "fps", &field_path)
                .opt_finite_f32()?
                .map(|f| f.clamp(1.0, 60.0));
            Ok(Some(LoopOpacitySpec {
                period,
                low,
                high,
                fps,
            }))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected {{ period, low?, high?, fps? }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_loop_rotate(input: Field<'_>) -> Result<Option<LoopRotateSpec>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let period = field(&t, "period", &field_path)
                .opt_finite_f32()?
                .ok_or_else(|| err(&format!("{field_path}.period"), "missing required number"))?
                .clamp(0.1, 3600.0);
            let fps = field(&t, "fps", &field_path)
                .opt_finite_f32()?
                .map(|f| f.clamp(1.0, 60.0));
            Ok(Some(LoopRotateSpec { period, fps }))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected {{ period, fps? }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn parse_effect_sequence_preset(raw: &str, path: &str) -> Result<EffectSequencePreset, LuauError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "none" => Ok(EffectSequencePreset::None),
        "shake" => Ok(EffectSequencePreset::Shake),
        "jitter" => Ok(EffectSequencePreset::Jitter),
        "pop-up" | "pop_up" | "popup" => Ok(EffectSequencePreset::PopUp),
        other => Err(err(
            path,
            format!(
                "invalid effect_sequence preset '{other}', expected one of: shake, jitter, pop-up, none"
            ),
        )),
    }
}

fn lower_opt_effect_sequence(input: Field<'_>) -> Result<Option<EffectSequenceSpec>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::String(s) => {
            let raw = s.to_str().map_err(|e| err(&field_path, e.to_string()))?;
            let preset = parse_effect_sequence_preset(&raw, &field_path)?;
            Ok(Some(EffectSequenceSpec {
                preset,
                amplitude: None,
                trigger: None,
            }))
        }
        Value::Table(t) => {
            let raw = field(&t, "preset", &field_path)
                .opt_string()?
                .ok_or_else(|| {
                    err(
                        &format!("{field_path}.preset"),
                        "missing required preset string",
                    )
                })?;
            let preset = parse_effect_sequence_preset(&raw, &format!("{field_path}.preset"))?;
            let amplitude = field(&t, "amplitude", &field_path)
                .opt_finite_f32()?
                .map(|a| a.clamp(0.0, 32.0));
            let trigger = match field(&t, "trigger", &field_path).raw()? {
                Value::Nil => None,
                Value::Integer(n) => Some(n.max(0) as u32),
                Value::Number(n) if n.is_finite() => {
                    Some(n.clamp(0.0, f64::from(u32::MAX)).floor() as u32)
                }
                Value::Number(_) => {
                    return Err(err(
                        &format!("{field_path}.trigger"),
                        "expected finite number",
                    ));
                }
                other => {
                    return Err(err(
                        &format!("{field_path}.trigger"),
                        format!("expected number, got {}", other.type_name()),
                    ));
                }
            };
            Ok(Some(EffectSequenceSpec {
                preset,
                amplitude,
                trigger,
            }))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected effect_sequence preset string or {{ preset, amplitude? }} table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_origin(input: Field<'_>) -> Result<Option<[f32; 2]>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let x = match field(&t, "x", &field_path).opt_finite_f32()? {
                Some(v) => v,
                None => get_pos_finite_f32(&t, 1, &field_path)?,
            };
            let y = match field(&t, "y", &field_path).opt_finite_f32()? {
                Some(v) => v,
                None => get_pos_finite_f32(&t, 2, &field_path)?,
            };
            Ok(Some([x, y]))
        }
        other => Err(err(
            &field_path,
            format!(
                "expected {{ x, y }} or [x, y] origin table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_corners(input: Field<'_>) -> Result<Option<[f32; 4]>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let len = t.raw_len();
            if len == 4 {
                Ok(Some([
                    get_pos_non_neg_f32(&t, 1, &field_path)?,
                    get_pos_non_neg_f32(&t, 2, &field_path)?,
                    get_pos_non_neg_f32(&t, 3, &field_path)?,
                    get_pos_non_neg_f32(&t, 4, &field_path)?,
                ]))
            } else if len > 0 {
                Err(err(
                    &field_path,
                    format!("corners array must have 4 elements, got {len}"),
                ))
            } else {
                Ok(Some([
                    field(&t, "tl", &field_path)
                        .opt_non_neg_f32()?
                        .unwrap_or(0.0),
                    field(&t, "tr", &field_path)
                        .opt_non_neg_f32()?
                        .unwrap_or(0.0),
                    field(&t, "br", &field_path)
                        .opt_non_neg_f32()?
                        .unwrap_or(0.0),
                    field(&t, "bl", &field_path)
                        .opt_non_neg_f32()?
                        .unwrap_or(0.0),
                ]))
            }
        }
        other => Err(err(
            &field_path,
            format!(
                "expected [tl, tr, br, bl] or {{ tl?, tr?, br?, bl? }} corners table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_clip_fade(input: Field<'_>) -> Result<Option<[f32; 4]>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::Number(n) => {
            let v = validate_non_neg_f32(n, &field_path)?;
            Ok(Some([v, v, v, v]))
        }
        Value::Integer(n) => {
            let v = validate_non_neg_f32(n as f64, &field_path)?;
            Ok(Some([v, v, v, v]))
        }
        Value::Table(t) => {
            let len = t.raw_len();
            if len == 4 {
                Ok(Some([
                    get_pos_non_neg_f32(&t, 1, &field_path)?,
                    get_pos_non_neg_f32(&t, 2, &field_path)?,
                    get_pos_non_neg_f32(&t, 3, &field_path)?,
                    get_pos_non_neg_f32(&t, 4, &field_path)?,
                ]))
            } else if len > 0 {
                Err(err(
                    &field_path,
                    format!("clip_fade array must have 4 elements, got {len}"),
                ))
            } else {
                let left = field(&t, "left", &field_path)
                    .opt_non_neg_f32()?
                    .unwrap_or(0.0);
                let top = field(&t, "top", &field_path)
                    .opt_non_neg_f32()?
                    .unwrap_or(0.0);
                let right = field(&t, "right", &field_path)
                    .opt_non_neg_f32()?
                    .unwrap_or(0.0);
                let bottom = field(&t, "bottom", &field_path)
                    .opt_non_neg_f32()?
                    .unwrap_or(0.0);
                Ok(Some([left, top, right, bottom]))
            }
        }
        other => Err(err(
            &field_path,
            format!(
                "expected number or 4-element clip_fade table, got {}",
                other.type_name()
            ),
        )),
    }
}

fn lower_opt_gradient(input: Field<'_>) -> Result<Option<LinearGradientSpec>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::Table(t) => {
            let angle_deg = field(&t, "angle_deg", &field_path)
                .opt_finite_f32()?
                .unwrap_or(0.0);
            let stops = gradient_stops(&t, &field_path)?;
            Ok(Some(LinearGradientSpec { angle_deg, stops }))
        }
        other => Err(err(
            &field_path,
            format!("expected gradient table, got {}", other.type_name()),
        )),
    }
}

fn gradient_stops(t: &Table, field_path: &str) -> Result<Vec<LinearGradientStop>, LuauError> {
    let stops_path = format!("{field_path}.stops");
    let stops_table = match field(t, "stops", field_path).raw()? {
        Value::Table(list) => list,
        Value::Nil => return Err(err(&stops_path, "missing required field 'stops'")),
        other => {
            return Err(err(
                &stops_path,
                format!("expected stops array table, got {}", other.type_name()),
            ));
        }
    };
    let len = stops_table.raw_len();
    if len == 0 {
        return Err(err(
            &stops_path,
            "gradient stops must contain at least one stop",
        ));
    }
    let mut stops = Vec::with_capacity(len);
    for i in 1..=len {
        let stop_path = format!("{stops_path}[{i}]");
        stops.push(gradient_stop(&stops_table, i, &stop_path)?);
    }
    Ok(stops)
}

fn gradient_stop(
    stops_table: &Table,
    i: usize,
    stop_path: &str,
) -> Result<LinearGradientStop, LuauError> {
    let stop_t = match stops_table
        .raw_get::<Value>(i)
        .map_err(|e| err(stop_path, e.to_string()))?
    {
        Value::Table(st) => st,
        other => {
            return Err(err(
                stop_path,
                format!(
                    "gradient stop must be a table {{ pos, color }}, got {}",
                    other.type_name()
                ),
            ));
        }
    };
    let pos = match field(&stop_t, "pos", stop_path).opt_finite_f32()? {
        Some(v) => v,
        None => get_pos_finite_f32(&stop_t, 1, stop_path)?,
    };
    if !(0.0..=1.0).contains(&pos) {
        return Err(err(
            &format!("{stop_path}.pos"),
            format!("gradient stop pos must be in [0.0, 1.0], got {pos}"),
        ));
    }
    let color = match field(&stop_t, "color", stop_path).opt_string()? {
        Some(c) => c,
        None => match stop_t
            .raw_get::<Value>(2)
            .map_err(|e| err(stop_path, e.to_string()))?
        {
            Value::String(s) => s
                .to_str()
                .map_err(|e| err(stop_path, e.to_string()))?
                .to_owned(),
            _ => {
                return Err(err(
                    &format!("{stop_path}.color"),
                    "missing required field 'color'",
                ));
            }
        },
    };
    Ok(LinearGradientStop { pos, color })
}

fn lower_single_shadow(table: &Table, path: &str) -> Result<BoxShadowSpec, LuauError> {
    Ok(BoxShadowSpec {
        x: field(table, "x", path).opt_finite_f32()?.unwrap_or(0.0),
        y: field(table, "y", path).opt_finite_f32()?.unwrap_or(0.0),
        blur: field(table, "blur", path).opt_non_neg_f32()?.unwrap_or(0.0),
        spread: field(table, "spread", path)
            .opt_finite_f32()?
            .unwrap_or(0.0),
        color: field(table, "color", path).req_string()?,
        inset: field(table, "inset", path).opt_bool()?.unwrap_or(false),
    })
}

fn lower_opt_shadows(input: Field<'_>) -> Result<Option<Vec<BoxShadowSpec>>, LuauError> {
    let field_path = input.path();
    match input.raw()? {
        Value::Nil => Ok(None),
        Value::Table(t) => shadow_list(&t, &field_path).map(Some),
        other => Err(err(
            &field_path,
            format!(
                "expected box shadow table or list of shadows, got {}",
                other.type_name()
            ),
        )),
    }
}

fn shadow_list(t: &Table, field_path: &str) -> Result<Vec<BoxShadowSpec>, LuauError> {
    let len = t.raw_len();
    if len == 0 {
        return shadow_object(t, field_path);
    }
    let mut shadows = Vec::with_capacity(len);
    for i in 1..=len {
        let item_path = format!("{field_path}[{i}]");
        let item = match t
            .raw_get::<Value>(i)
            .map_err(|e| err(&item_path, e.to_string()))?
        {
            Value::Table(st) => st,
            Value::Nil => continue,
            other => {
                return Err(err(
                    &item_path,
                    format!("box shadow must be a table, got {}", other.type_name()),
                ));
            }
        };
        shadows.push(lower_single_shadow(&item, &item_path)?);
    }
    Ok(shadows)
}

fn shadow_object(t: &Table, field_path: &str) -> Result<Vec<BoxShadowSpec>, LuauError> {
    for key in ["color", "x", "y", "blur", "spread", "inset"] {
        if !matches!(field(t, key, field_path).raw()?, Value::Nil) {
            return Ok(vec![lower_single_shadow(t, field_path)?]);
        }
    }
    Ok(Vec::new())
}

fn lower_opt_surface_effects(input: Field<'_>) -> Result<Option<SurfaceEffectsRole>, LuauError> {
    match input.opt_string()?.as_deref() {
        None => Ok(None),
        Some("none") => Ok(Some(SurfaceEffectsRole::None)),
        Some("panel") => Ok(Some(SurfaceEffectsRole::Panel)),
        Some("card") => Ok(Some(SurfaceEffectsRole::Card)),
        Some(other) => Err(err(
            &input.path(),
            format!("invalid surface_effects '{other}', expected 'none', 'panel', or 'card'"),
        )),
    }
}
