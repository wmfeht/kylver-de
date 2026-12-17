// SPDX-License-Identifier: MIT

//! Sandboxed read-only Luau helper modules (`kylver.color` and `kylver.template`) exposed to
//! external theme & settings sync reducers.

use kylver_tokens::Rgba;
use mlua::{Lua, Table, Value};

use crate::sync::MAX_TEMPLATE_BYTES;

const DEFAULT_DARK_FG: &str = "#000000";
const DEFAULT_LIGHT_FG: &str = "#ffffff";

/// Maximum rendered output byte length produced by `kylver.template.render` (1 MiB).
pub const MAX_TEMPLATE_OUTPUT_BYTES: usize = 1024 * 1024;

/// Maximum number of `{{ ... }}` placeholders evaluated in a single `kylver.template.render` call.
pub const MAX_TEMPLATE_PLACEHOLDERS: usize = 4096;

/// Maximum number of pipe filters permitted inside a single `{{ path | ... }}` expression.
pub const MAX_TEMPLATE_FILTERS: usize = 8;

/// Maximum number of `.`-separated path segments permitted in a template variable lookup.
pub const MAX_TEMPLATE_PATH_SEGMENTS: usize = 16;

/// Installs the read-only global `kylver` helper table (`kylver.color` and `kylver.template`)
/// inside a sandboxed Luau VM.
///
/// # Errors
/// Returns an [`mlua::Error`] if Lua table or closure creation fails.
pub fn register_sync_helpers(lua: &Lua) -> mlua::Result<()> {
    let color_tbl = build_color_table(lua)?;
    let template_tbl = build_template_table(lua)?;

    let kylver_tbl = lua.create_table()?;
    kylver_tbl.set("color", color_tbl)?;
    kylver_tbl.set("template", template_tbl)?;
    kylver_tbl.set_readonly(true);

    lua.globals().set("kylver", kylver_tbl)?;
    Ok(())
}

fn build_color_table(lua: &Lua) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;

    tbl.set(
        "strip_hash",
        lua.create_function(|_, hex: String| Ok(strip_hash_str(&hex)))?,
    )?;

    tbl.set(
        "rgb",
        lua.create_function(|lua, hex: String| rgb_table(lua, parse_hex(&hex)?, channel_u8))?,
    )?;

    tbl.set(
        "rgb_f",
        lua.create_function(|lua, hex: String| rgb_table(lua, parse_hex(&hex)?, f64::from))?,
    )?;

    tbl.set(
        "rgba_css",
        lua.create_function(|_, (hex, alpha): (String, Option<f64>)| format_rgba_css(&hex, alpha))?,
    )?;

    tbl.set(
        "argb_hex",
        lua.create_function(|_, (hex, alpha): (String, Option<f64>)| format_argb_hex(&hex, alpha))?,
    )?;

    register_color_transforms(lua, &tbl)?;
    register_contrast_helpers(lua, &tbl)?;
    tbl.set_readonly(true);
    Ok(tbl)
}

fn rgb_table<T: mlua::IntoLua>(
    lua: &Lua,
    color: Rgba,
    channel: impl Fn(f32) -> T,
) -> mlua::Result<Table> {
    let out = lua.create_table()?;
    out.set("r", channel(color.r))?;
    out.set("g", channel(color.g))?;
    out.set("b", channel(color.b))?;
    Ok(out)
}

fn register_color_transforms(lua: &Lua, tbl: &Table) -> mlua::Result<()> {
    tbl.set(
        "blend",
        lua.create_function(|_, (a, b, t): (String, String, f64)| {
            if !t.is_finite() {
                return Err(mlua::Error::RuntimeError(
                    "kylver.color.blend factor `t` must be finite".to_owned(),
                ));
            }
            let ca = parse_hex(&a)?;
            let cb = parse_hex(&b)?;
            let clamped = t.clamp(0.0, 1.0) as f32;
            Ok(ca.blend(cb, clamped).to_string())
        })?,
    )?;

    tbl.set(
        "lighten",
        lua.create_function(|_, (hex, delta): (String, f64)| {
            if !delta.is_finite() {
                return Err(mlua::Error::RuntimeError(
                    "kylver.color.lighten `delta` must be finite".to_owned(),
                ));
            }
            let color = parse_hex(&hex)?;
            let d = delta.clamp(0.0, 1.0) as f32;
            Ok(color.shift_oklab_lightness(d).to_string())
        })?,
    )?;

    tbl.set(
        "darken",
        lua.create_function(|_, (hex, delta): (String, f64)| {
            if !delta.is_finite() {
                return Err(mlua::Error::RuntimeError(
                    "kylver.color.darken `delta` must be finite".to_owned(),
                ));
            }
            let color = parse_hex(&hex)?;
            let d = delta.clamp(0.0, 1.0) as f32;
            Ok(color.shift_oklab_lightness(-d).to_string())
        })?,
    )?;

    tbl.set(
        "with_alpha",
        lua.create_function(|_, (hex, alpha): (String, f64)| {
            if !alpha.is_finite() {
                return Err(mlua::Error::RuntimeError(
                    "kylver.color.with_alpha `alpha` must be finite".to_owned(),
                ));
            }
            let color = parse_hex(&hex)?;
            let a = alpha.clamp(0.0, 1.0) as f32;
            Ok(color.with_alpha(a).to_hex_rgba())
        })?,
    )?;

    Ok(())
}

fn register_contrast_helpers(lua: &Lua, tbl: &Table) -> mlua::Result<()> {
    tbl.set(
        "luminance",
        lua.create_function(|_, hex: String| {
            let color = parse_hex(&hex)?;
            Ok(f64::from(color.luminance()))
        })?,
    )?;

    tbl.set(
        "contrast_ratio",
        lua.create_function(|_, (a, b): (String, String)| {
            let ca = parse_hex(&a)?;
            let cb = parse_hex(&b)?;
            Ok(f64::from(ca.contrast_ratio(cb)))
        })?,
    )?;

    tbl.set(
        "readable_on",
        lua.create_function(
            |_, (bg, dark_fg, light_fg): (String, Option<String>, Option<String>)| {
                let bg_color = parse_hex(&bg)?;
                let dark_str = dark_fg.as_deref().unwrap_or(DEFAULT_DARK_FG);
                let light_str = light_fg.as_deref().unwrap_or(DEFAULT_LIGHT_FG);
                let dark_color = parse_hex(dark_str)?;
                let light_color = parse_hex(light_str)?;
                if bg_color.contrast_ratio(dark_color) >= bg_color.contrast_ratio(light_color) {
                    Ok(dark_str.to_owned())
                } else {
                    Ok(light_str.to_owned())
                }
            },
        )?,
    )?;
    Ok(())
}

fn build_template_table(lua: &Lua) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    tbl.set(
        "render",
        lua.create_function(|_, (template_str, vars): (String, Table)| {
            render_template(&template_str, &vars)
        })?,
    )?;
    tbl.set_readonly(true);
    Ok(tbl)
}

fn parse_hex(raw: &str) -> mlua::Result<Rgba> {
    Rgba::from_hex(raw)
        .map_err(|err| mlua::Error::RuntimeError(format!("invalid hex color `{raw}`: {err}")))
}

fn strip_hash_str(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed.strip_prefix('#').unwrap_or(trimmed).to_owned()
}

fn channel_u8(v: f32) -> u8 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn format_css_alpha(alpha: f64) -> String {
    let clamped = alpha.clamp(0.0, 1.0);
    let formatted = format!("{clamped:.4}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn effective_alpha(color: Rgba, alpha: Option<f64>, format: &str) -> mlua::Result<f64> {
    match alpha {
        None => Ok(f64::from(color.a)),
        Some(a) if a.is_finite() => Ok(a.clamp(0.0, 1.0)),
        Some(_) => Err(mlua::Error::RuntimeError(format!(
            "{format} `alpha` must be finite"
        ))),
    }
}

fn format_rgba_css(hex: &str, alpha: Option<f64>) -> mlua::Result<String> {
    let color = parse_hex(hex)?;
    let eff_alpha = effective_alpha(color, alpha, "rgba_css")?;
    let r = channel_u8(color.r);
    let g = channel_u8(color.g);
    let b = channel_u8(color.b);
    let a = format_css_alpha(eff_alpha);
    Ok(format!("rgba({r}, {g}, {b}, {a})"))
}

fn format_argb_hex(hex: &str, alpha: Option<f64>) -> mlua::Result<String> {
    let color = parse_hex(hex)?;
    let eff_alpha = effective_alpha(color, alpha, "argb_hex")? as f32;
    let a = channel_u8(eff_alpha);
    let r = channel_u8(color.r);
    let g = channel_u8(color.g);
    let b = channel_u8(color.b);
    Ok(format!("#{a:02x}{r:02x}{g:02x}{b:02x}"))
}

fn format_rgb_csv(hex: &str) -> mlua::Result<String> {
    let color = parse_hex(hex)?;
    let r = channel_u8(color.r);
    let g = channel_u8(color.g);
    let b = channel_u8(color.b);
    Ok(format!("{r}, {g}, {b}"))
}

fn push_bounded(output: &mut String, chunk: &str) -> mlua::Result<()> {
    if output.len().saturating_add(chunk.len()) > MAX_TEMPLATE_OUTPUT_BYTES {
        return Err(mlua::Error::RuntimeError(format!(
            "kylver.template.render: rendered output exceeded maximum of {MAX_TEMPLATE_OUTPUT_BYTES} bytes"
        )));
    }
    output.push_str(chunk);
    Ok(())
}

/// Deterministically renders a `{{ path }}` / `{{ path | filter }}` template against `vars`.
///
/// Enforces strict resource bounds (`template.len() <= MAX_TEMPLATE_BYTES`,
/// `output.len() <= MAX_TEMPLATE_OUTPUT_BYTES`, at most [`MAX_TEMPLATE_PLACEHOLDERS`]
/// placeholders, [`MAX_TEMPLATE_FILTERS`] filters per expression, and
/// [`MAX_TEMPLATE_PATH_SEGMENTS`] dot-path segments).
///
/// # Errors
/// Returns [`mlua::Error::RuntimeError`] on bound violations, unclosed `{{`, nested `{{`, empty
/// expressions, missing variables, non-scalar variable values, or unknown/malformed filters.
pub(crate) fn render_template(template: &str, vars: &Table) -> mlua::Result<String> {
    if template.len() > MAX_TEMPLATE_BYTES {
        return Err(mlua::Error::RuntimeError(format!(
            "kylver.template.render: template is {} bytes, exceeding maximum of {MAX_TEMPLATE_BYTES} bytes",
            template.len()
        )));
    }

    let mut output = String::with_capacity(template.len().min(MAX_TEMPLATE_OUTPUT_BYTES));
    let mut rest = template;
    let mut placeholders: usize = 0;

    while let Some(open_idx) = rest.find("{{") {
        push_bounded(&mut output, &rest[..open_idx])?;
        placeholders = placeholders.saturating_add(1);
        if placeholders > MAX_TEMPLATE_PLACEHOLDERS {
            return Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: exceeded maximum of {MAX_TEMPLATE_PLACEHOLDERS} placeholders"
            )));
        }

        let after_open = &rest[open_idx + 2..];
        let Some(close_idx) = after_open.find("}}") else {
            return Err(mlua::Error::RuntimeError(
                "kylver.template.render: unclosed template expression `{{`".to_owned(),
            ));
        };
        let expr = &after_open[..close_idx];
        if expr.contains("{{") {
            return Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: unclosed or nested `{{{{` inside expression `{expr}`"
            )));
        }

        let evaluated = evaluate_template_expr(expr, vars)?;
        push_bounded(&mut output, &evaluated)?;
        rest = &after_open[close_idx + 2..];
    }

    push_bounded(&mut output, rest)?;
    Ok(output)
}

fn evaluate_template_expr(raw_expr: &str, vars: &Table) -> mlua::Result<String> {
    let trimmed = raw_expr.trim();
    if trimmed.is_empty() {
        return Err(mlua::Error::RuntimeError(
            "kylver.template.render: empty template expression `{{}}`".to_owned(),
        ));
    }

    let mut parts = trimmed.split('|');
    let path_expr = parts.next().unwrap_or("").trim();
    if path_expr.is_empty() {
        return Err(mlua::Error::RuntimeError(format!(
            "kylver.template.render: missing variable path in `{trimmed}`"
        )));
    }

    let mut rendered = resolve_var_path(vars, path_expr)?;
    let mut filter_count: usize = 0;

    for filter_raw in parts {
        filter_count = filter_count.saturating_add(1);
        if filter_count > MAX_TEMPLATE_FILTERS {
            return Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: expression `{trimmed}` exceeded maximum of {MAX_TEMPLATE_FILTERS} filters"
            )));
        }
        let filter_expr = filter_raw.trim();
        if filter_expr.is_empty() {
            return Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: empty filter in `{trimmed}`"
            )));
        }
        rendered = Filter::parse(filter_expr)?.apply(&rendered)?;
    }

    Ok(rendered)
}

fn resolve_var_path(vars: &Table, path_expr: &str) -> mlua::Result<String> {
    let mut current: Value = Value::Table(vars.clone());
    let mut segment_count: usize = 0;

    for segment in path_expr.split('.') {
        segment_count = segment_count.saturating_add(1);
        if segment_count > MAX_TEMPLATE_PATH_SEGMENTS {
            return Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: variable path `{path_expr}` exceeded maximum of {MAX_TEMPLATE_PATH_SEGMENTS} segments"
            )));
        }
        if segment.is_empty() {
            return Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: invalid dotted path `{path_expr}`"
            )));
        }
        let Value::Table(table) = current else {
            return Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: cannot traverse segment `{segment}` of `{path_expr}` through non-table value"
            )));
        };

        let mut next: Value = table.get(segment)?;
        if matches!(next, Value::Nil)
            && let Ok(index) = segment.parse::<i64>()
        {
            next = table.get(index)?;
        }
        if matches!(next, Value::Nil) {
            return Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: missing template variable `{path_expr}`"
            )));
        }
        current = next;
    }

    render_scalar(current, path_expr)
}

fn render_scalar(current: Value, path_expr: &str) -> mlua::Result<String> {
    match current {
        Value::String(s) => Ok(s.to_str()?.to_owned()),
        Value::Integer(i) => Ok(i.to_string()),
        Value::Number(n) => {
            if !n.is_finite() {
                return Err(mlua::Error::RuntimeError(format!(
                    "kylver.template.render: variable `{path_expr}` is non-finite ({n})"
                )));
            }
            Ok(n.to_string())
        }
        Value::Boolean(b) => Ok(if b { "true" } else { "false" }.to_owned()),
        other => Err(mlua::Error::RuntimeError(format!(
            "kylver.template.render: variable `{path_expr}` must resolve to string, number, or boolean, got {}",
            other.type_name()
        ))),
    }
}

struct Filter<'a> {
    name: &'a str,
    arg: Option<&'a str>,
}

impl<'a> Filter<'a> {
    fn parse(filter_expr: &'a str) -> mlua::Result<Self> {
        let (name, arg) = if let Some(paren_idx) = filter_expr.find('(') {
            let Some(rest) = filter_expr.strip_suffix(')') else {
                return Err(mlua::Error::RuntimeError(format!(
                    "kylver.template.render: malformed filter `{filter_expr}` (missing closing `)`)"
                )));
            };
            let fname = filter_expr[..paren_idx].trim();
            let farg = rest[paren_idx + 1..].trim();
            (fname, Some(farg))
        } else {
            (filter_expr, None)
        };

        Ok(Self { name, arg })
    }

    fn apply(&self, value: &str) -> mlua::Result<String> {
        match self.name {
            "strip_hash" => {
                self.ensure_no_arg()?;
                Ok(strip_hash_str(value))
            }
            "rgb_csv" => {
                self.ensure_no_arg()?;
                format_rgb_csv(value)
            }
            "rgba_css" => {
                let alpha = self.optional_alpha()?;
                format_rgba_css(value, alpha)
            }
            "hex_argb" | "argb_hex" => {
                let alpha = self.optional_alpha()?;
                format_argb_hex(value, alpha)
            }
            "lower" => {
                self.ensure_no_arg()?;
                Ok(value.to_lowercase())
            }
            "upper" => {
                self.ensure_no_arg()?;
                Ok(value.to_uppercase())
            }
            unknown => Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: unknown filter `{unknown}`"
            ))),
        }
    }

    fn ensure_no_arg(&self) -> mlua::Result<()> {
        let Self { name, arg } = self;
        if let Some(a) = arg {
            return Err(mlua::Error::RuntimeError(format!(
                "kylver.template.render: filter `{name}` does not accept arguments (got `({a})`)"
            )));
        }
        Ok(())
    }

    fn optional_alpha(&self) -> mlua::Result<Option<f64>> {
        let Self { name, arg } = *self;
        match arg {
            None | Some("") => Ok(None),
            Some(raw) => {
                let parsed = raw.parse::<f64>().map_err(|_| {
                    mlua::Error::RuntimeError(format!(
                        "kylver.template.render: filter `{name}` expects numeric alpha, got `{raw}`"
                    ))
                })?;
                if !parsed.is_finite() {
                    return Err(mlua::Error::RuntimeError(format!(
                        "kylver.template.render: filter `{name}` alpha must be finite"
                    )));
                }
                Ok(Some(parsed))
            }
        }
    }
}
