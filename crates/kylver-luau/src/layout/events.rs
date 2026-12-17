// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn build_layout_event(lua: &Lua, event: &LayoutEvent) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;
    match event {
        LayoutEvent::WindowAdded { id, app_id, title } => {
            tbl.set("type", "window_added")?;
            tbl.set("id", id.0)?;
            tbl.set("app_id", app_id.as_str())?;
            tbl.set("title", title.as_str())?;
        }
        LayoutEvent::WindowsMovedIn { windows, metadata } => {
            set_moved_windows(lua, &tbl, windows, metadata.as_ref())?;
        }
        LayoutEvent::WindowRemoved { id } => {
            tbl.set("type", "window_removed")?;
            tbl.set("id", id.0)?;
        }
        LayoutEvent::WindowFocused { id, prev_id } => {
            tbl.set("type", "window_focused")?;
            tbl.set("id", id.map(|w| w.0))?;
            tbl.set("prev_id", prev_id.map(|w| w.0))?;
        }
        LayoutEvent::WindowFloatingChanged { id, floating } => {
            tbl.set("type", "window_floating_changed")?;
            tbl.set("id", id.0)?;
            tbl.set("floating", *floating)?;
        }
        LayoutEvent::FocusDirection { dir } => {
            tbl.set("type", "focus_direction")?;
            tbl.set("dir", direction_str(*dir))?;
        }
        LayoutEvent::MoveDirection { dir } => {
            tbl.set("type", "move_direction")?;
            tbl.set("dir", direction_str(*dir))?;
        }
        LayoutEvent::ResizeFocused { dx, dy } => {
            tbl.set("type", "resize_focused")?;
            tbl.set("dx", f64::from(*dx))?;
            tbl.set("dy", f64::from(*dy))?;
        }
        LayoutEvent::DragBegin { .. }
        | LayoutEvent::DragUpdate { .. }
        | LayoutEvent::DragEnd { .. }
        | LayoutEvent::GestureSwipe { .. }
        | LayoutEvent::ScrollAxis { .. } => set_pointer_event(lua, &tbl, event)?,
        LayoutEvent::WorkspaceActivated => {
            tbl.set("type", "workspace_activated")?;
        }
        LayoutEvent::WorkspaceDeactivated => {
            tbl.set("type", "workspace_deactivated")?;
        }
    }
    Ok(tbl)
}

fn set_pointer_event(lua: &Lua, tbl: &Table, event: &LayoutEvent) -> mlua::Result<()> {
    match event {
        LayoutEvent::DragBegin {
            kind,
            window,
            pointer,
            edges,
        } => {
            tbl.set("type", "drag_begin")?;
            set_drag(tbl, *kind, *window, *pointer)?;
            if let Some(e) = edges {
                set_edges(lua, tbl, e)?;
            }
        }
        LayoutEvent::DragUpdate {
            kind,
            window,
            pointer,
        } => {
            tbl.set("type", "drag_update")?;
            set_drag(tbl, *kind, *window, *pointer)?;
        }
        LayoutEvent::DragEnd {
            kind,
            window,
            pointer,
            cancelled,
        } => {
            tbl.set("type", "drag_end")?;
            set_drag(tbl, *kind, *window, *pointer)?;
            tbl.set("cancelled", *cancelled)?;
        }
        LayoutEvent::GestureSwipe {
            phase,
            fingers,
            dx,
            dy,
            vx,
            vy,
        } => {
            tbl.set("type", "gesture_swipe")?;
            tbl.set("phase", gesture_phase_str(*phase))?;
            tbl.set("fingers", *fingers)?;
            tbl.set("dx", f64::from(*dx))?;
            tbl.set("dy", f64::from(*dy))?;
            tbl.set("vx", f64::from(*vx))?;
            tbl.set("vy", f64::from(*vy))?;
        }
        LayoutEvent::ScrollAxis { dx, dy, modifiers } => {
            tbl.set("type", "scroll_axis")?;
            tbl.set("dx", f64::from(*dx))?;
            tbl.set("dy", f64::from(*dy))?;
            tbl.set("mod_key", modifiers.mod_key)?;
            tbl.set("shift", modifiers.shift)?;
            tbl.set("ctrl", modifiers.ctrl)?;
        }
        _ => unreachable!("only pointer events are forwarded here"),
    }
    Ok(())
}

fn set_moved_windows(
    lua: &Lua,
    tbl: &Table,
    windows: &[kylver_core::MovedWindow],
    metadata: Option<&LayoutValue>,
) -> mlua::Result<()> {
    tbl.set("type", "windows_moved_in")?;
    let wins_tbl = lua.create_table_with_capacity(windows.len(), 0)?;
    for (idx, win) in windows.iter().enumerate() {
        let entry = lua.create_table_with_capacity(0, 3)?;
        entry.set("id", win.id.0)?;
        entry.set("app_id", win.app_id.as_str())?;
        entry.set("title", win.title.as_str())?;
        wins_tbl.set(idx + 1, entry)?;
    }
    tbl.set("windows", wins_tbl)?;
    match metadata {
        Some(val) => tbl.set("metadata", layout_value_to_lua(lua, val)?)?,
        None => tbl.set("metadata", Value::Nil)?,
    }
    Ok(())
}

fn set_drag(
    tbl: &Table,
    kind: DragKind,
    window: WindowId,
    pointer: (f32, f32),
) -> mlua::Result<()> {
    tbl.set("kind", drag_kind_str(kind))?;
    tbl.set("window", window.0)?;
    tbl.set("x", f64::from(pointer.0))?;
    tbl.set("y", f64::from(pointer.1))?;
    Ok(())
}

fn set_edges(lua: &Lua, tbl: &Table, e: &kylver_core::ResizeEdges) -> mlua::Result<()> {
    let edges_tbl = lua.create_table()?;
    edges_tbl.set("left", e.left)?;
    edges_tbl.set("right", e.right)?;
    edges_tbl.set("top", e.top)?;
    edges_tbl.set("bottom", e.bottom)?;
    tbl.set("edges", edges_tbl)?;
    Ok(())
}

const fn direction_str(dir: Direction) -> &'static str {
    match dir {
        Direction::Left => "left",
        Direction::Right => "right",
        Direction::Up => "up",
        Direction::Down => "down",
    }
}

const fn drag_kind_str(kind: DragKind) -> &'static str {
    match kind {
        DragKind::Move => "move",
        DragKind::Resize => "resize",
    }
}

const fn gesture_phase_str(phase: GesturePhase) -> &'static str {
    match phase {
        GesturePhase::Begin => "begin",
        GesturePhase::Update => "update",
        GesturePhase::End => "end",
        GesturePhase::Cancel => "cancel",
    }
}
