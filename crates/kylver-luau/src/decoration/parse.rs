// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn parse_compiled_set(
    plugin_id: &str,
    module: &Table,
) -> mlua::Result<CompiledChromeSet> {
    let mut base = ChromeSpec::default();

    if let Some(base_tbl) = module.get::<Option<Table>>("base")? {
        let patch = parse_chrome_patch(plugin_id, &base_tbl)?;
        base.apply_patch(&patch);
    } else {
        let root_patch = parse_chrome_patch(plugin_id, module)?;
        base.apply_patch(&root_patch);
    }

    let mut rules = Vec::new();
    if let Some(rules_tbl) = module.get::<Option<Table>>("rules")? {
        for pair in rules_tbl.sequence_values::<Table>() {
            if rules.len() >= MAX_CHROME_RULES {
                break;
            }
            let rule_tbl = pair?;
            let when = match rule_tbl.get::<Option<Table>>("when")? {
                Some(when_tbl) => PredicateParser { plugin_id }.parse(&when_tbl)?,
                None => RulePredicate::default(),
            };
            let patch = parse_chrome_patch(plugin_id, &rule_tbl)?;
            rules.push(ChromeRule { when, patch });
        }
    }

    Ok(CompiledChromeSet { base, rules }.sanitized())
}

struct PredicateParser<'a> {
    plugin_id: &'a str,
}

impl PredicateParser<'_> {
    fn parse(&self, tbl: &Table) -> mlua::Result<RulePredicate> {
        let plugin_id = self.plugin_id;
        let chrome_modes = match tbl.get::<Value>("chrome")? {
            Value::Nil => None,
            Value::String(s) => Some(vec![self.parse_chrome_mode(&s.to_str()?)?]),
            Value::Table(list) => {
                let mut modes = Vec::new();
                for item in list.sequence_values::<String>() {
                    modes.push(self.parse_chrome_mode(&item?)?);
                }
                Some(modes)
            }
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}`: `when.chrome` expects string or list, got {}",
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
            chrome_modes,
            layout_ids: self.parse_string_matchers(tbl, "layout_id")?,
            app_ids: self.parse_string_matchers(tbl, "app_id")?,
            titles: self.parse_string_matchers(tbl, "title")?,
            workspaces,
        })
    }

    fn parse_workspaces(&self, tbl: &Table) -> mlua::Result<Option<Vec<u32>>> {
        let plugin_id = self.plugin_id;
        match tbl.get::<Value>("workspace")? {
            Value::Nil => Ok(None),
            Value::Integer(i) if i >= 1 => Ok(Some(vec![u32::try_from(i).unwrap_or(1)])),
            Value::Number(n) if n.is_finite() && n >= 1.0 => Ok(Some(vec![n.round() as u32])),
            Value::Table(list) => Ok(Some(workspace_ids(&list)?)),
            other => Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: `when.workspace` expects integer or list, got {}",
                other.type_name()
            ))),
        }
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

    fn parse_chrome_mode(&self, raw: &str) -> mlua::Result<ChromeMode> {
        let plugin_id = self.plugin_id;
        match raw {
            "none" => Ok(ChromeMode::None),
            "titlebar" => Ok(ChromeMode::Titlebar),
            "tab_strip" => Ok(ChromeMode::TabStrip),
            other => Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}`: unknown chrome mode `{other}`"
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

fn parse_chrome_patch(plugin_id: &str, tbl: &Table) -> mlua::Result<ChromePatch> {
    let titlebar = tbl
        .get::<Option<Table>>("titlebar")?
        .map(|t| parse_titlebar_patch(plugin_id, &t))
        .transpose()?;
    let tab_strip = tbl
        .get::<Option<Table>>("tab_strip")?
        .map(|t| parse_tab_strip_patch(plugin_id, &t))
        .transpose()?;
    Ok(ChromePatch {
        titlebar,
        tab_strip,
    }
    .sanitized())
}

fn parse_titlebar_patch(plugin_id: &str, tbl: &Table) -> mlua::Result<TitlebarPatch> {
    Ok(TitlebarPatch {
        enabled: tbl.get("enabled")?,
        height: opt_f32(tbl, "height")?,
        padding_x: opt_f32(tbl, "padding_x")?,
        title_align: parse_opt_enum(tbl, "title_align", plugin_id, parse_titlebar_align)?,
        button_side: parse_opt_enum(tbl, "button_side", plugin_id, parse_button_side)?,
        buttons: parse_titlebar_buttons(plugin_id, tbl)?,
        button_style: parse_opt_enum(tbl, "button_style", plugin_id, parse_button_style)?,
        button_size: opt_f32(tbl, "button_size")?,
        button_gap: opt_f32(tbl, "button_gap")?,
        background: parse_opt_background(plugin_id, tbl)?,
        divider: parse_opt_enum(tbl, "divider", plugin_id, parse_divider)?,
        show_icon: tbl.get("show_icon")?,
        show_focus_dot: tbl.get("show_focus_dot")?,
        show_title: tbl.get("show_title")?,
    }
    .sanitized())
}

fn parse_tab_strip_patch(plugin_id: &str, tbl: &Table) -> mlua::Result<TabStripPatch> {
    Ok(TabStripPatch {
        enabled: tbl.get("enabled")?,
        height: opt_f32(tbl, "height")?,
        padding_x: opt_f32(tbl, "padding_x")?,
        padding_y: opt_f32(tbl, "padding_y")?,
        gap: opt_f32(tbl, "gap")?,
        style: parse_opt_enum(tbl, "style", plugin_id, parse_tab_style)?,
        close_visibility: parse_opt_enum(
            tbl,
            "close_visibility",
            plugin_id,
            parse_tab_close_visibility,
        )?,
        close_size: opt_f32(tbl, "close_size")?,
        indicator_height: opt_f32(tbl, "indicator_height")?,
        compact_indicator_thickness: opt_u32(tbl, "compact_indicator_thickness")?,
        background: parse_opt_background(plugin_id, tbl)?,
        divider: parse_opt_enum(tbl, "divider", plugin_id, parse_divider)?,
        active_background: parse_opt_color(plugin_id, tbl, "active_background")?,
        active_indicator: parse_opt_color(plugin_id, tbl, "active_indicator")?,
        urgent_indicator: parse_opt_color(plugin_id, tbl, "urgent_indicator")?,
        hover_background: parse_opt_color(plugin_id, tbl, "hover_background")?,
        show_icon: tbl.get("show_icon")?,
        show_title: tbl.get("show_title")?,
        truncate: parse_opt_enum(tbl, "truncate", plugin_id, parse_tab_truncation)?,
    }
    .sanitized())
}

fn parse_opt_enum<T>(
    tbl: &Table,
    key: &str,
    plugin_id: &str,
    parse: fn(&str, &str) -> mlua::Result<T>,
) -> mlua::Result<Option<T>> {
    match tbl.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::String(s) => Ok(Some(parse(plugin_id, &s.to_str()?)?)),
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: `{key}` expects string, got {}",
            other.type_name()
        ))),
    }
}

fn parse_titlebar_align(plugin_id: &str, raw: &str) -> mlua::Result<TitlebarAlign> {
    match raw {
        "left" => Ok(TitlebarAlign::Left),
        "center" => Ok(TitlebarAlign::Center),
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: unknown title_align `{other}`"
        ))),
    }
}

fn parse_button_side(plugin_id: &str, raw: &str) -> mlua::Result<ButtonSide> {
    match raw {
        "left" => Ok(ButtonSide::Left),
        "right" => Ok(ButtonSide::Right),
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: unknown button_side `{other}`"
        ))),
    }
}

fn parse_button_style(plugin_id: &str, raw: &str) -> mlua::Result<ButtonStyle> {
    match raw {
        "icons" => Ok(ButtonStyle::Icons),
        "dots" => Ok(ButtonStyle::Dots),
        "pills" => Ok(ButtonStyle::Pills),
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: unknown button_style `{other}`"
        ))),
    }
}

fn parse_titlebar_buttons(
    plugin_id: &str,
    tbl: &Table,
) -> mlua::Result<Option<Vec<TitlebarButton>>> {
    let Some(list) = tbl.get::<Option<Table>>("buttons")? else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for item in list.sequence_values::<String>() {
        if out.len() >= MAX_TITLEBAR_BUTTONS {
            break;
        }
        let raw = item?;
        let btn = match raw.as_str() {
            "close" => TitlebarButton::Close,
            "maximize" => TitlebarButton::Maximize,
            "minimize" => TitlebarButton::Minimize,
            "pin" => TitlebarButton::Pin,
            "icon" => TitlebarButton::Icon,
            other => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}`: unknown titlebar button `{other}`"
                )));
            }
        };
        out.push(btn);
    }
    Ok(Some(out))
}

fn parse_divider(plugin_id: &str, raw: &str) -> mlua::Result<ChromeDivider> {
    match raw {
        "subtle" => Ok(ChromeDivider::Subtle),
        "base" => Ok(ChromeDivider::Base),
        "accent" => Ok(ChromeDivider::Accent),
        "none" => Ok(ChromeDivider::None),
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: unknown divider `{other}`"
        ))),
    }
}

fn parse_tab_style(plugin_id: &str, raw: &str) -> mlua::Result<TabStyle> {
    match raw {
        "pills" => Ok(TabStyle::Pills),
        "folders" => Ok(TabStyle::Folders),
        "underline" => Ok(TabStyle::Underline),
        "compact" => Ok(TabStyle::Compact),
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: unknown tab_strip.style `{other}`"
        ))),
    }
}

fn parse_tab_close_visibility(plugin_id: &str, raw: &str) -> mlua::Result<TabCloseVisibility> {
    match raw {
        "always" => Ok(TabCloseVisibility::Always),
        "active" => Ok(TabCloseVisibility::Active),
        "hover" => Ok(TabCloseVisibility::Hover),
        "never" => Ok(TabCloseVisibility::Never),
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: unknown tab_strip.close_visibility `{other}`"
        ))),
    }
}

fn parse_tab_truncation(plugin_id: &str, raw: &str) -> mlua::Result<TabTruncation> {
    match raw {
        "ellipsis" => Ok(TabTruncation::Ellipsis),
        "clip" => Ok(TabTruncation::Clip),
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}`: unknown tab_strip.truncate `{other}`"
        ))),
    }
}

fn parse_opt_background(plugin_id: &str, tbl: &Table) -> mlua::Result<Option<ChromeBackground>> {
    match tbl.get::<Value>("background")? {
        Value::Nil => Ok(None),
        Value::String(s) => {
            let text = s.to_str()?;
            let trimmed = text.trim();
            match trimmed {
                "bar" => Ok(Some(ChromeBackground::Bar)),
                "raised" => Ok(Some(ChromeBackground::Raised)),
                "base" => Ok(Some(ChromeBackground::Base)),
                "transparent" => Ok(Some(ChromeBackground::Transparent)),
                _ => Ok(Some(ChromeBackground::Color(parse_color_ref(
                    plugin_id,
                    Value::String(s),
                )?))),
            }
        }
        other => Ok(Some(ChromeBackground::Color(parse_color_ref(
            plugin_id, other,
        )?))),
    }
}

fn parse_opt_color(plugin_id: &str, tbl: &Table, key: &str) -> mlua::Result<Option<ColorRef>> {
    match tbl.get::<Value>(key)? {
        Value::Nil => Ok(None),
        val => Ok(Some(parse_color_ref(plugin_id, val)?)),
    }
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

fn opt_u32(tbl: &Table, key: &str) -> mlua::Result<Option<u32>> {
    match tbl.get::<Value>(key)? {
        Value::Nil => Ok(None),
        Value::Integer(i) if i >= 0 => Ok(Some(u32::try_from(i).unwrap_or(u32::MAX))),
        Value::Number(n) if n.is_finite() && n >= 0.0 => Ok(Some(n.round() as u32)),
        other => Err(mlua::Error::RuntimeError(format!(
            "expected non-negative integer field `{key}`, got {}",
            other.type_name()
        ))),
    }
}
