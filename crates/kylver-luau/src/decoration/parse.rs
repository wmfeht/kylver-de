// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn parse_compiled_set(
    plugin_id: &str,
    module: &Table,
) -> mlua::Result<CompiledDecorationSet> {
    let mut base = DecorationSpec::default();

    if let Some(base_tbl) = module.get::<Option<Table>>("base")? {
        let patch = parse_decoration_patch(plugin_id, &base_tbl)?;
        base.apply_patch(&patch);
    } else {
        // Ergonomic shorthand: allow putting `border`/`shadows`/`glow`/`radius` directly on the
        // returned table when `base` is omitted.
        let root_patch = parse_decoration_patch(plugin_id, module)?;
        base.apply_patch(&root_patch);
    }

    let mut rules = Vec::new();
    if let Some(rules_tbl) = module.get::<Option<Table>>("rules")? {
        for pair in rules_tbl.sequence_values::<Table>() {
            if rules.len() >= MAX_DECORATION_RULES {
                break;
            }
            let rule_tbl = pair?;
            let when = match rule_tbl.get::<Option<Table>>("when")? {
                Some(when_tbl) => PredicateParser { plugin_id }.parse(&when_tbl)?,
                None => RulePredicate::default(),
            };
            let patch = parse_decoration_patch(plugin_id, &rule_tbl)?;
            rules.push(DecorationRule { when, patch });
        }
    }

    Ok(CompiledDecorationSet { base, rules }.sanitized())
}

struct PredicateParser<'a> {
    plugin_id: &'a str,
}

impl PredicateParser<'_> {
    fn parse(&self, tbl: &Table) -> mlua::Result<RulePredicate> {
        let plugin_id = self.plugin_id;
        let decoration_styles = match tbl.get::<Value>("decoration_style")? {
            Value::Nil => None,
            Value::String(s) => Some(vec![self.parse_decoration_style(&s.to_str()?)?]),
            Value::Table(list) => {
                let mut styles = Vec::new();
                for item in list.sequence_values::<String>() {
                    styles.push(self.parse_decoration_style(&item?)?);
                }
                Some(styles)
            }
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}`: `when.decoration_style` expects string or list, got {}",
                    other.type_name()
                )));
            }
        };

        let workspaces = self.parse_workspaces(tbl)?;
        Ok(RulePredicate {
            focused: tbl.get("focused")?,
            moving: tbl.get("moving")?,
            grabbed: tbl.get("grabbed")?,
            drop_target: tbl.get("drop_target")?,
            floating: tbl.get("floating")?,
            tiled: tbl.get("tiled")?,
            fullscreen: tbl.get("fullscreen")?,
            urgent: tbl.get("urgent")?,
            solo: tbl.get("solo")?,
            xwayland: tbl.get("xwayland")?,
            is_light: tbl.get("is_light")?,
            decoration_styles,
            layout_ids: self.parse_string_matchers(tbl, "layout_id")?,
            app_ids: self.parse_string_matchers(tbl, "app_id")?,
            titles: self.parse_string_matchers(tbl, "title")?,
            workspaces,
        })
    }

    fn parse_workspaces(&self, tbl: &Table) -> mlua::Result<Option<Vec<u32>>> {
        let plugin_id = self.plugin_id;
        let workspaces = match tbl.get::<Value>("workspace")? {
            Value::Nil => None,
            Value::Integer(i) if i >= 1 => Some(vec![u32::try_from(i).unwrap_or(1)]),
            Value::Number(n) if n.is_finite() && n >= 1.0 => Some(vec![n.round() as u32]),
            Value::Table(list) => Some(workspace_ids(&list)?),
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}`: `when.workspace` expects integer or list, got {}",
                    other.type_name()
                )));
            }
        };
        Ok(workspaces)
    }

    fn parse_string_matchers(
        &self,
        tbl: &Table,
        key: &str,
    ) -> mlua::Result<Option<Vec<StringMatcher>>> {
        let plugin_id = self.plugin_id;
        match tbl.get::<Value>(key)? {
            Value::Nil => Ok(None),
            Value::String(s) => Ok(Some(vec![StringMatcher::new(s.to_str()?.to_owned())])),
            Value::Table(list) => {
                let mut out = Vec::new();
                for item in list.sequence_values::<String>() {
                    out.push(StringMatcher::new(item?));
                }
                Ok(Some(out))
            }
            other => Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: `when.{key}` expects string or list, got {}",
                other.type_name()
            ))),
        }
    }

    fn parse_decoration_style(&self, raw: &str) -> mlua::Result<DecorationStyle> {
        let plugin_id = self.plugin_id;
        match raw {
            "none" => Ok(DecorationStyle::None),
            "tiling_border" => Ok(DecorationStyle::TilingBorder),
            "tab_strip" => Ok(DecorationStyle::TabStrip),
            "floating_titlebar" => Ok(DecorationStyle::FloatingTitlebar),
            other => Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: unknown decoration_style `{other}`"
            ))),
        }
    }
}

fn workspace_ids(list: &Table) -> mlua::Result<Vec<u32>> {
    let mut ids = Vec::new();
    for v in list.sequence_values::<i64>() {
        let id = v?;
        if id >= 1 {
            ids.push(u32::try_from(id).unwrap_or(1));
        }
    }
    Ok(ids)
}

pub(super) fn parse_decoration_patch(
    plugin_id: &str,
    tbl: &Table,
) -> mlua::Result<DecorationPatch> {
    let enabled: Option<bool> = tbl.get("enabled")?;
    let radius = match tbl.get::<Value>("radius")? {
        Value::Nil => None,
        v => Some(parse_radius(plugin_id, v)?),
    };

    let borders = parse_layers(
        plugin_id,
        tbl,
        LayerField {
            plural: "borders",
            name: "border",
            limit: MAX_DECORATION_BORDERS,
            parse: parse_border_layer,
        },
    )?;
    let shadows = parse_layers(
        plugin_id,
        tbl,
        LayerField {
            plural: "shadows",
            name: "shadow",
            limit: MAX_DECORATION_SHADOWS,
            parse: parse_shadow_layer,
        },
    )?;
    let glows = parse_layers(
        plugin_id,
        tbl,
        LayerField {
            plural: "glows",
            name: "glow",
            limit: MAX_DECORATION_GLOWS,
            parse: parse_glow_layer,
        },
    )?;
    let transition = match tbl.get::<Value>("transition")? {
        Value::Nil => None,
        Value::Boolean(enabled) => Some(DecorationTransitionSpec {
            enabled,
            stiffness: None,
            damping: None,
        }),
        Value::Table(t_tbl) => Some(DecorationTransitionSpec {
            enabled: t_tbl.get::<Option<bool>>("enabled")?.unwrap_or(true),
            stiffness: opt_f32(&t_tbl, "stiffness")?,
            damping: opt_f32(&t_tbl, "damping")?,
        }),
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: `transition` expects table or bool, got {}",
                other.type_name()
            )));
        }
    };

    Ok(DecorationPatch {
        enabled,
        radius,
        borders,
        shadows,
        glows,
        transition,
    }
    .sanitized())
}

struct LayerField<T> {
    plural: &'static str,
    name: &'static str,
    limit: usize,
    parse: fn(&str, &Table) -> mlua::Result<T>,
}

impl<T> LayerField<T> {
    fn list(&self, plugin_id: &str, tbl: &Table) -> mlua::Result<Vec<T>> {
        let mut out = Vec::new();
        for item in tbl.sequence_values::<Table>() {
            if out.len() >= self.limit {
                break;
            }
            out.push((self.parse)(plugin_id, &item?)?);
        }
        Ok(out)
    }
}

fn parse_layers<T: Default>(
    plugin_id: &str,
    tbl: &Table,
    field: LayerField<T>,
) -> mlua::Result<Option<Vec<T>>> {
    let name = field.name;
    if let Some(values) = tbl.get::<Option<Table>>(field.plural)? {
        return field.list(plugin_id, &values).map(Some);
    }
    let layers = match tbl.get::<Value>(name)? {
        Value::Nil => return Ok(None),
        Value::Boolean(false) => Vec::new(),
        Value::Boolean(true) => vec![T::default()],
        Value::Table(values) if name == "glow" && empty_table(&values)? => Vec::new(),
        Value::Table(values) if is_sequence_of_tables(&values)? => {
            field.list(plugin_id, &values)?
        }
        Value::Table(values) => vec![(field.parse)(plugin_id, &values)?],
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: `{name}` expects table or bool, got {}",
                other.type_name()
            )));
        }
    };
    Ok(Some(layers))
}

fn empty_table(tbl: &Table) -> mlua::Result<bool> {
    Ok(tbl.raw_len() == 0 && !table_has_any_key(tbl)?)
}

fn parse_radius(plugin_id: &str, value: Value) -> mlua::Result<CornerRadiusSpec> {
    match value {
        Value::Integer(i) => Ok(CornerRadiusSpec::uniform(i as f32)),
        Value::Number(n) => Ok(CornerRadiusSpec::uniform(n as f32)),
        Value::Table(tbl) => {
            let continuous = tbl.get::<Option<bool>>("continuous")?.unwrap_or(true);
            let scale_with_roundness = tbl
                .get::<Option<bool>>("scale_with_roundness")?
                .unwrap_or(true);

            if tbl.get::<Option<String>>("token")?.is_some() {
                let scale = opt_f32(&tbl, "scale")?.unwrap_or(2.0);
                return Ok(CornerRadiusSpec {
                    kind: RadiusKind::TokenScaled { scale },
                    continuous,
                    scale_with_roundness,
                });
            }

            if tbl.raw_len() >= 4 {
                let tl = read_seq_f32(&tbl, 1, 0.0)?;
                let tr = read_seq_f32(&tbl, 2, tl)?;
                let br = read_seq_f32(&tbl, 3, tl)?;
                let bl = read_seq_f32(&tbl, 4, tr)?;
                return Ok(CornerRadiusSpec {
                    kind: RadiusKind::Fixed([tl, tr, br, bl]),
                    continuous,
                    scale_with_roundness,
                });
            }

            if let Some(all) = opt_f32(&tbl, "all")? {
                return Ok(CornerRadiusSpec {
                    kind: RadiusKind::Fixed([all; 4]),
                    continuous,
                    scale_with_roundness,
                });
            }

            let tl = opt_f32(&tbl, "tl")?.unwrap_or(0.0);
            let tr = opt_f32(&tbl, "tr")?.unwrap_or(tl);
            let br = opt_f32(&tbl, "br")?.unwrap_or(tl);
            let bl = opt_f32(&tbl, "bl")?.unwrap_or(tr);
            Ok(CornerRadiusSpec {
                kind: RadiusKind::Fixed([tl, tr, br, bl]),
                continuous,
                scale_with_roundness,
            })
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: `radius` expects number or table, got {}",
            other.type_name()
        ))),
    }
}

fn parse_border_layer(plugin_id: &str, tbl: &Table) -> mlua::Result<BorderLayerSpec> {
    let enabled = tbl.get::<Option<bool>>("enabled")?.unwrap_or(true);
    let widths = match tbl.get::<Value>("width")? {
        Value::Nil => BorderWidths::Uniform(2.0),
        Value::Integer(i) => BorderWidths::Uniform(i as f32),
        Value::Number(n) => BorderWidths::Uniform(n as f32),
        Value::Table(w_tbl) => BorderWidths::Sides {
            top: opt_f32(&w_tbl, "top")?.unwrap_or(0.0),
            right: opt_f32(&w_tbl, "right")?.unwrap_or(0.0),
            bottom: opt_f32(&w_tbl, "bottom")?.unwrap_or(0.0),
            left: opt_f32(&w_tbl, "left")?.unwrap_or(0.0),
        },
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: `border.width` expects number or table, got {}",
                other.type_name()
            )));
        }
    };

    let placement = match tbl.get::<Option<String>>("placement")?.as_deref() {
        None | Some("outside") => BorderPlacement::Outside,
        Some("center") => BorderPlacement::Center,
        Some("inside") => BorderPlacement::Inside,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: unknown border.placement `{other}`"
            )));
        }
    };

    let inset = opt_f32(tbl, "inset")?.unwrap_or(0.0);
    let opacity = opt_f32(tbl, "opacity")?.unwrap_or(1.0);

    let paint = if let Some(grad_tbl) = tbl.get::<Option<Table>>("gradient")? {
        BorderPaint::Gradient(parse_gradient(plugin_id, &grad_tbl)?)
    } else {
        let color_ref = match tbl.get::<Value>("color")? {
            Value::Nil => ColorRef::token("border.subtle"),
            v => parse_color_ref(plugin_id, v)?,
        };
        match tbl.get::<Option<String>>("effect")?.as_deref() {
            None | Some("solid") => BorderPaint::Solid(color_ref),
            Some("brushed_metal") => BorderPaint::BrushedMetal(BorderBrushedMetalSpec {
                color: color_ref,
                intensity: opt_f32(tbl, "intensity")?.unwrap_or(1.0),
                speed: 0.0,
            }),
            Some(other) => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}`: unknown border.effect `{other}`"
                )));
            }
        }
    };

    let style_str = tbl.get::<Option<String>>("style")?;
    let dash = if style_str.as_deref() == Some("dashed") || has_numeric_dash(tbl)? {
        Some(BorderDashSpec {
            dash: opt_f32(tbl, "dash")?.unwrap_or(8.0),
            gap: opt_f32(tbl, "gap")?.unwrap_or(6.0),
            phase: opt_f32(tbl, "phase")?.unwrap_or(0.0),
            speed: opt_f32(tbl, "speed")?.unwrap_or(0.0),
        })
    } else {
        None
    };

    Ok(BorderLayerSpec {
        enabled,
        widths,
        placement,
        inset,
        paint,
        dash,
        opacity,
    }
    .sanitized())
}

fn has_numeric_dash(tbl: &Table) -> mlua::Result<bool> {
    Ok(tbl.get::<Value>("dash")?.is_number() || tbl.get::<Value>("dash")?.is_integer())
}

fn gradient_stop(plugin_id: &str, val: Value, default_pos: f32) -> mlua::Result<GradientStopSpec> {
    if let Value::Table(stop_tbl) = &val
        && stop_tbl.get::<Option<Value>>("color")?.is_some()
    {
        let pos = opt_f32(stop_tbl, "pos")?.unwrap_or(default_pos);
        let color = parse_color_ref(plugin_id, stop_tbl.get("color")?)?;
        return Ok(GradientStopSpec { pos, color });
    }
    Ok(GradientStopSpec {
        pos: default_pos,
        color: parse_color_ref(plugin_id, val)?,
    })
}

fn parse_gradient(plugin_id: &str, tbl: &Table) -> mlua::Result<BorderGradientSpec> {
    let kind = match tbl.get::<Option<String>>("kind")?.as_deref() {
        None | Some("linear") => GradientKind::Linear,
        Some("conic") => GradientKind::Conic,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: unknown gradient.kind `{other}`"
            )));
        }
    };

    let angle_deg = opt_f32(tbl, "angle_deg")?
        .or(opt_f32(tbl, "angle")?)
        .unwrap_or(90.0);
    let speed_deg_per_sec = opt_f32(tbl, "speed_deg_per_sec")?
        .or(opt_f32(tbl, "speed")?)
        .unwrap_or(0.0);

    let stops_tbl: Table = tbl.get("stops")?;
    let mut stops = Vec::new();
    let count = stops_tbl.raw_len();
    for (idx, item) in stops_tbl.sequence_values::<Value>().enumerate() {
        if stops.len() >= MAX_DECORATION_GRADIENT_STOPS {
            break;
        }
        let val = item?;
        let default_pos = if count > 1 {
            (idx as f32) / ((count - 1) as f32)
        } else {
            0.0
        };
        stops.push(gradient_stop(plugin_id, val, default_pos)?);
    }

    Ok(BorderGradientSpec {
        kind,
        angle_deg,
        speed_deg_per_sec,
        stops,
    }
    .sanitized())
}

fn parse_shadow_layer(plugin_id: &str, tbl: &Table) -> mlua::Result<ShadowLayerSpec> {
    let enabled = tbl.get::<Option<bool>>("enabled")?.unwrap_or(true);
    let x = opt_f32(tbl, "x")?.unwrap_or(0.0);
    let y = opt_f32(tbl, "y")?.unwrap_or(8.0);
    let blur = opt_f32(tbl, "blur")?.unwrap_or(20.0);
    let spread = opt_f32(tbl, "spread")?.unwrap_or(0.0);
    let opacity = opt_f32(tbl, "opacity")?.unwrap_or(0.38);
    let punch_out = tbl.get::<Option<bool>>("punch_out")?.unwrap_or(true);
    let color = match tbl.get::<Value>("color")? {
        Value::Nil => ColorRef::rgba(Rgba::from_rgb8(0, 0, 0)),
        v => parse_color_ref(plugin_id, v)?,
    };

    Ok(ShadowLayerSpec {
        enabled,
        x,
        y,
        blur,
        spread,
        color,
        opacity,
        punch_out,
    }
    .sanitized())
}

fn parse_glow_layer(plugin_id: &str, tbl: &Table) -> mlua::Result<GlowLayerSpec> {
    let enabled = tbl.get::<Option<bool>>("enabled")?.unwrap_or(true);
    let placement = match tbl.get::<Option<String>>("placement")?.as_deref() {
        None | Some("outer") => GlowPlacement::Outer,
        Some("inner") => GlowPlacement::Inner,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: unknown glow.placement `{other}`"
            )));
        }
    };
    let x = opt_f32(tbl, "x")?.unwrap_or(0.0);
    let y = opt_f32(tbl, "y")?.unwrap_or(0.0);
    let blur = opt_f32(tbl, "blur")?.unwrap_or(18.0);
    let spread = opt_f32(tbl, "spread")?.unwrap_or(0.0);
    let opacity = opt_f32(tbl, "opacity")?.unwrap_or(0.26);
    let color = match tbl.get::<Value>("color")? {
        Value::Nil => ColorRef::token("surface.accent"),
        v => parse_color_ref(plugin_id, v)?,
    };
    let pulse = match tbl.get::<Option<Table>>("pulse")? {
        Some(p_tbl) => Some(GlowPulseSpec {
            period_secs: opt_f32(&p_tbl, "period")?
                .or(opt_f32(&p_tbl, "period_secs")?)
                .unwrap_or(3.0),
            min_opacity: opt_f32(&p_tbl, "min_opacity")?.unwrap_or(opacity * 0.5),
            max_opacity: opt_f32(&p_tbl, "max_opacity")?.unwrap_or(opacity),
        }),
        None => None,
    };

    Ok(GlowLayerSpec {
        enabled,
        placement,
        x,
        y,
        blur,
        spread,
        color,
        opacity,
        pulse,
    }
    .sanitized())
}

fn parse_color_ref(plugin_id: &str, value: Value) -> mlua::Result<ColorRef> {
    match value {
        Value::String(s) => {
            let text = s.to_str()?;
            let trimmed = text.trim();
            if trimmed.starts_with('#') {
                let rgba = Rgba::from_hex(trimmed).map_err(|err| {
                    mlua::Error::RuntimeError(format!(
                        "plugin `{plugin_id}`: invalid hex color `{trimmed}`: {err}"
                    ))
                })?;
                Ok(ColorRef::Rgba(rgba))
            } else {
                Ok(ColorRef::token(trimmed))
            }
        }
        Value::Table(tbl) => {
            let name: String = tbl.get("token")?;
            let alpha = opt_f32(&tbl, "alpha")?;
            let lighten = opt_f32(&tbl, "lighten")?.unwrap_or(0.0);
            Ok(ColorRef::Token {
                name,
                alpha,
                lighten,
            }
            .sanitized())
        }
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: expected color string or token table, got {}",
            other.type_name()
        ))),
    }
}

fn is_sequence_of_tables(tbl: &Table) -> mlua::Result<bool> {
    if tbl.raw_len() == 0 {
        return Ok(false);
    }
    Ok(matches!(tbl.raw_get::<Value>(1)?, Value::Table(_)))
}

fn table_has_any_key(tbl: &Table) -> mlua::Result<bool> {
    Ok(tbl.pairs::<Value, Value>().next().is_some())
}

fn opt_f32(tbl: &Table, key: &str) -> mlua::Result<Option<f32>> {
    match tbl.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::Integer(i) => Ok(Some(i as f32)),
        Value::Number(n) => Ok(Some(n as f32)),
        other => Err(mlua::Error::RuntimeError(format!(
            "expected numeric field `{key}`, got {}",
            other.type_name()
        ))),
    }
}

pub(super) fn read_seq_f32(tbl: &Table, index: usize, fallback: f32) -> mlua::Result<f32> {
    match tbl.raw_get::<Value>(index)? {
        Value::Integer(i) => Ok(i as f32),
        Value::Number(n) => {
            let cast = n as f32;
            if cast.is_finite() {
                Ok(cast)
            } else {
                Ok(fallback)
            }
        }
        _ => Ok(fallback),
    }
}
