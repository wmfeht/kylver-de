// SPDX-License-Identifier: MIT

use super::*;

fn parse_workspace_target(plugin_id: &str, value: Value) -> mlua::Result<WorkspaceTarget> {
    match value {
        Value::Integer(n) => Ok(WorkspaceTarget::Id(u32::try_from(n).unwrap_or(1).max(1))),
        Value::Number(n) if n.is_finite() && n >= 1.0 => Ok(WorkspaceTarget::Id(n.round() as u32)),
        Value::String(s) => match s.to_str()?.to_ascii_lowercase().as_str() {
            "up" => Ok(WorkspaceTarget::Up),
            "down" => Ok(WorkspaceTarget::Down),
            other => Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` returned invalid workspace target `{other}`"
            ))),
        },
        other => Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}` returned invalid workspace target type `{}`",
            other.type_name()
        ))),
    }
}

pub(super) fn parse_layout_effects(plugin_id: &str, value: Value) -> mlua::Result<LayoutEffects> {
    let Value::Table(tbl) = value else {
        return Ok(LayoutEffects::default());
    };

    let handled = tbl.get::<Option<bool>>("handled")?.unwrap_or(false);
    let focus = tbl.get::<Option<u64>>("focus")?.map(WindowId);

    let close = match tbl.get::<Option<Table>>("close")? {
        Some(list) => window_ids(&list)?,
        None => Vec::new(),
    };
    let toggle_floating = tbl.get::<Option<u64>>("toggle_floating")?.map(WindowId);

    let set_fullscreen = if let Some(fs_tbl) = tbl.get::<Option<Table>>("set_fullscreen")? {
        let id: u64 = fs_tbl.get("id")?;
        let fullscreen: bool = fs_tbl.get("fullscreen")?;
        Some((WindowId(id), fullscreen))
    } else {
        None
    };

    let move_to_workspace = tbl
        .get::<Option<Table>>("move_to_workspace")?
        .map(|mv| parse_move(plugin_id, &mv))
        .transpose()?;
    let switch_workspace = match tbl.get::<Value>("switch_workspace")? {
        Value::Nil => None,
        val => Some(parse_workspace_target(plugin_id, val)?),
    };

    let snap_springs = tbl.get::<Option<bool>>("snap_springs")?.unwrap_or(false);

    let drop_preview = if let Some(rect_tbl) = tbl.get::<Option<Table>>("drop_preview")? {
        let x = read_finite_f32(&rect_tbl, "x", 0.0)?;
        let y = read_finite_f32(&rect_tbl, "y", 0.0)?;
        let width = read_finite_f32(&rect_tbl, "width", 1.0)?.max(1.0);
        let height = read_finite_f32(&rect_tbl, "height", 1.0)?.max(1.0);
        Some(Rect::new(x, y, width, height))
    } else {
        None
    };

    Ok(LayoutEffects {
        handled,
        focus,
        close,
        toggle_floating,
        set_fullscreen,
        move_to_workspace,
        switch_workspace,
        snap_springs,
        drop_preview,
    })
}

fn window_ids(tbl: &Table) -> mlua::Result<Vec<WindowId>> {
    let mut ids = Vec::new();
    for item in tbl.sequence_values::<u64>() {
        ids.push(WindowId(item?));
    }
    Ok(ids)
}

fn parse_move(plugin_id: &str, mv_tbl: &Table) -> mlua::Result<WorkspaceMoveRequest> {
    let wins_tbl: Table = mv_tbl.get("windows")?;
    let wins = window_ids(&wins_tbl)?;
    let target_val: Value = mv_tbl.get("target")?;
    let target = parse_workspace_target(plugin_id, target_val)?;
    let metadata = match mv_tbl.get::<Value>("metadata")? {
        Value::Nil => None,
        val => Some(lua_to_layout_value(val, 0)?),
    };
    Ok(WorkspaceMoveRequest {
        windows: wins,
        target,
        metadata,
    })
}

pub(super) fn parse_layout_output(
    plugin_id: &str,
    table: &Table,
    input: &LayoutInput,
    default_hover_focusable: bool,
) -> mlua::Result<LayoutOutput> {
    let mut out = LayoutOutput::new();
    for win in &input.windows {
        let pose_val: Value = table.get(win.id.0)?;
        match pose_val {
            Value::Table(pose_tbl) => {
                out.insert(
                    win.id,
                    parse_window_pose(plugin_id, &pose_tbl, default_hover_focusable)?,
                );
            }
            Value::Nil if win.floating => {
                // Allow custom/legacy tiling plugins to omit poses for pinned floating windows;
                // `kylver-core` applies its floating fallback only for omitted floating windows.
            }
            _ => {
                return Err(mlua::Error::RuntimeError(format!(
                    "plugin `{plugin_id}` omitted pose table for window {}",
                    win.id.0
                )));
            }
        }
    }
    Ok(out)
}

pub(super) fn parse_overview_result(
    plugin_id: &str,
    table: &Table,
    input: &OverviewLayoutInput,
) -> mlua::Result<OverviewLayout> {
    let poses_tbl: Table = table.get("poses")?;
    let camera_x = read_opt_f32(table, "camera_x", input.camera_x)?;
    let mut poses = BTreeMap::new();

    for pair in poses_tbl.pairs::<Value, Value>() {
        let (key, val) = pair?;
        let id = overview_window_id(plugin_id, key)?;
        let Value::Table(pose_tbl) = val else {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` compute_overview pose for window {} must be a table",
                id.0
            )));
        };
        let rect_tbl: Table = pose_tbl.get("rect")?;
        let _ = read_strict_finite_f32(plugin_id, &rect_tbl, "x")?;
        let _ = read_strict_finite_f32(plugin_id, &rect_tbl, "y")?;
        if let Some(raw_scale) = pose_tbl.get::<Option<f64>>("scale")?
            && !(raw_scale as f32).is_finite()
        {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` compute_overview returned non-finite `scale` for window {}",
                id.0
            )));
        }
        poses.insert(id, parse_window_pose(plugin_id, &pose_tbl, false)?);
    }

    Ok(OverviewLayout {
        poses,
        cards: Vec::new(),
        camera_x,
    })
}

fn positive_integer(n: f64) -> bool {
    n.is_finite() && n >= 1.0 && n.fract() == 0.0
}

fn overview_window_id(plugin_id: &str, key: Value) -> mlua::Result<WindowId> {
    let id = match key {
        Value::Integer(n) if n > 0 => WindowId(n as u64),
        Value::Number(n) if positive_integer(n) => WindowId(n as u64),
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` compute_overview returned invalid window ID key `{}`",
                other.type_name()
            )));
        }
    };
    Ok(id)
}

fn parse_window_pose(
    plugin_id: &str,
    pose_tbl: &Table,
    default_hover_focusable: bool,
) -> mlua::Result<WindowPose> {
    let rect_tbl: Table = pose_tbl.get("rect")?;
    let x = read_finite_f32(&rect_tbl, "x", 0.0)?;
    let y = read_finite_f32(&rect_tbl, "y", 0.0)?;
    let width = read_finite_f32(&rect_tbl, "width", 1.0)?.max(1.0);
    let height = read_finite_f32(&rect_tbl, "height", 1.0)?.max(1.0);

    let scale = read_opt_f32(pose_tbl, "scale", 1.0)?.clamp(0.05, 4.0);
    let scale_x = read_opt_f32(pose_tbl, "scale_x", 1.0)?.clamp(0.05, 4.0);
    let scale_y = read_opt_f32(pose_tbl, "scale_y", 1.0)?.clamp(0.05, 4.0);
    let rotation = read_opt_f32(pose_tbl, "rotation", 0.0)?;
    let rotate_x = read_opt_f32(pose_tbl, "rotate_x", 0.0)?;
    let rotate_y = read_opt_f32(pose_tbl, "rotate_y", 0.0)?;
    let perspective = read_opt_f32(pose_tbl, "perspective", 0.0)?.max(0.0);
    let z_index: i32 = pose_tbl.get::<Option<i32>>("z_index")?.unwrap_or(0);
    let opacity = read_opt_f32(pose_tbl, "opacity", 1.0)?.clamp(0.0, 1.0);
    let hidden = pose_tbl.get::<Option<bool>>("hidden")?.unwrap_or(false);
    let hover_focusable = pose_tbl
        .get::<Option<bool>>("hover_focusable")?
        .unwrap_or(default_hover_focusable);

    let anchor = match pose_tbl.get::<Option<Table>>("anchor")? {
        Some(anchor_tbl) => Anchor {
            x: read_opt_f32(&anchor_tbl, "x", 0.5)?.clamp(0.0, 1.0),
            y: read_opt_f32(&anchor_tbl, "y", 0.5)?.clamp(0.0, 1.0),
        },
        None => Anchor::default(),
    };

    let decorations = match pose_tbl.get::<Option<String>>("decorations")?.as_deref() {
        Some("none") => DecorationStyle::None,
        Some("tab_strip") => DecorationStyle::TabStrip,
        Some("floating_titlebar") => DecorationStyle::FloatingTitlebar,
        Some("tiling_border") | None => DecorationStyle::TilingBorder,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` returned unknown decoration style `{other}`"
            )));
        }
    };

    let tab_strip = match pose_tbl.get::<Option<Table>>("tab_strip")? {
        Some(strip_tbl) => Some(parse_tab_strip(plugin_id, &strip_tbl)?),
        None => None,
    };

    Ok(WindowPose {
        rect: Rect::new(x, y, width, height),
        scale,
        scale_x,
        scale_y,
        anchor,
        rotation,
        rotate_x,
        rotate_y,
        perspective,
        z_index,
        opacity,
        decorations,
        hidden,
        hover_focusable,
        tab_strip,
    })
}

fn parse_tab_strip(plugin_id: &str, tbl: &Table) -> mlua::Result<TabStripSpec> {
    let position = match tbl.get::<Option<String>>("position")?.as_deref() {
        Some("left") | None => TabPosition::Left,
        Some("right") => TabPosition::Right,
        Some("top") => TabPosition::Top,
        Some("bottom") => TabPosition::Bottom,
        Some(other) => {
            return Err(mlua::Error::RuntimeError(format!(
                "plugin `{plugin_id}` returned unknown tab_strip position `{other}`"
            )));
        }
    };
    let place_within_column = tbl
        .get::<Option<bool>>("place_within_column")?
        .unwrap_or(false);
    let mut tabs = Vec::new();
    if let Some(tabs_tbl) = tbl.get::<Option<Table>>("tabs")? {
        for item in tabs_tbl.sequence_values::<Table>() {
            let entry = item?;
            let id: u64 = entry.get("id")?;
            let active = entry.get::<Option<bool>>("active")?.unwrap_or(false);
            let urgent = entry.get::<Option<bool>>("urgent")?.unwrap_or(false);
            tabs.push(TabEntrySpec {
                id: WindowId(id),
                active,
                urgent,
            });
        }
    }
    Ok(TabStripSpec {
        position,
        place_within_column,
        tabs,
    })
}

fn read_strict_finite_f32(plugin_id: &str, table: &Table, key: &str) -> mlua::Result<f32> {
    let val: f64 = table.get(key)?;
    let cast = val as f32;
    if !cast.is_finite() {
        return Err(mlua::Error::RuntimeError(format!(
            "plugin `{plugin_id}` compute_overview returned non-finite `{key}`"
        )));
    }
    Ok(cast)
}

fn read_finite_f32(table: &Table, key: &str, fallback: f32) -> mlua::Result<f32> {
    let val: f64 = table.get(key)?;
    let cast = val as f32;
    if !cast.is_finite() {
        return Ok(fallback);
    }
    Ok(cast)
}

fn read_opt_f32(table: &Table, key: &str, default: f32) -> mlua::Result<f32> {
    let Some(val) = table.get::<Option<f64>>(key)? else {
        return Ok(default);
    };
    let cast = val as f32;
    if !cast.is_finite() {
        return Ok(default);
    }
    Ok(cast)
}
