// SPDX-License-Identifier: MIT

//! Local compositor transitions. A missing target can suppress snapshot publication.

use kylver_protocol::ipc::{
    CompositorSnapshot, KeyboardLayoutSnapshot, OutputSummary, WorkspaceSnapshot, XkbLayoutEntry,
};
use kylver_services::ServiceHub;
use kylver_shell_core::ShellAction;

pub(super) fn apply(comp: &mut CompositorSnapshot, action: ShellAction, hub: &ServiceHub) {
    match action {
        ShellAction::SwitchWorkspace(id) => switch_workspace(comp, None, id),
        ShellAction::SwitchWorkspaceOnOutput {
            output_name,
            workspace_id,
        } => switch_workspace(comp, Some(&output_name), workspace_id),
        ShellAction::CycleLayout => {
            let Some(next) = next_layout(comp, None) else {
                return;
            };
            set_layout(comp, None, next);
        }
        ShellAction::CycleLayoutOnOutput(output_name) => {
            let Some(next) = next_layout(comp, Some(&output_name)) else {
                return;
            };
            set_layout(comp, Some(&output_name), next);
        }
        ShellAction::SetLayout(layout) => set_layout(comp, None, layout),
        ShellAction::SetLayoutOnOutput {
            output_name,
            layout_id,
        } => set_layout(comp, Some(&output_name), layout_id),
        ShellAction::RetryResumeWindow(_) => {}
        ShellAction::FocusWindow(id) => {
            if !focus_window(comp, id) {
                return;
            }
        }
        ShellAction::CloseWindow(id) => close_window(comp, id),
        ShellAction::ToggleFloat(id) => {
            for win in comp.windows.iter_mut().filter(|win| win.id == id) {
                win.floating = !win.floating;
            }
        }
        ShellAction::SwitchKeyboardLayout(delta) => {
            let keyboard = &mut comp.input.keyboard;
            if !cycle_keyboard_layout(keyboard, delta) {
                return;
            }
        }
        ShellAction::SetKeyboardLayoutIndex(index) => {
            let keyboard = &mut comp.input.keyboard;
            let entry = keyboard
                .layouts
                .iter()
                .find(|entry| entry.index == index)
                .or_else(|| keyboard.layouts.get(index as usize))
                .cloned();
            if !select_keyboard_layout(keyboard, entry) {
                return;
            }
        }
        _ => return,
    }
    hub.update_compositor_snapshot(comp.clone());
}

fn focus_window(comp: &mut CompositorSnapshot, id: u64) -> bool {
    let Some(target_ws) = comp
        .windows
        .iter()
        .find(|win| win.id == id)
        .map(|w| w.workspace_id)
    else {
        return false;
    };
    if let Some(out) = focused_output_mut(comp, None) {
        out.active_workspace = target_ws;
        for ws in &mut out.workspaces {
            ws.active = ws.id == target_ws;
        }
    }
    set_focus(comp, Some(id));
    true
}

fn focused_output_ref<'a>(
    comp: &'a CompositorSnapshot,
    output_name: Option<&str>,
) -> Option<&'a OutputSummary> {
    if let Some(name) = output_name {
        return comp.outputs.iter().find(|o| o.name == name);
    }
    comp.outputs
        .iter()
        .find(|o| o.focused)
        .or_else(|| comp.outputs.first())
}

fn focused_output_mut<'a>(
    comp: &'a mut CompositorSnapshot,
    output_name: Option<&str>,
) -> Option<&'a mut OutputSummary> {
    let idx = if let Some(name) = output_name {
        comp.outputs.iter().position(|o| o.name == name)?
    } else {
        comp.outputs
            .iter()
            .position(|o| o.focused)
            .or_else(|| (!comp.outputs.is_empty()).then_some(0))?
    };
    comp.outputs.get_mut(idx)
}

fn cycle_keyboard_layout(keyboard: &mut KeyboardLayoutSnapshot, delta: i32) -> bool {
    if keyboard.layouts.is_empty() {
        return false;
    }
    let next = (i64::from(keyboard.active_index) + i64::from(delta))
        .rem_euclid(keyboard.layouts.len() as i64);
    let entry = keyboard.layouts.get(next as usize).cloned();
    select_keyboard_layout(keyboard, entry)
}

fn select_keyboard_layout(
    keyboard: &mut KeyboardLayoutSnapshot,
    entry: Option<XkbLayoutEntry>,
) -> bool {
    let Some(entry) = entry else {
        return false;
    };
    keyboard.active_index = entry.index;
    keyboard.active_name = entry.name;
    keyboard.active_short_code = entry.short_code;
    true
}

fn switch_workspace(comp: &mut CompositorSnapshot, output_name: Option<&str>, id: u32) {
    if let Some(out) = focused_output_mut(comp, output_name) {
        out.active_workspace = id;
        let mut found = false;
        for ws in &mut out.workspaces {
            ws.active = ws.id == id;
            if !ws.active {
                continue;
            }
            found = true;
            ws.urgent = false;
            if !ws.layout_id.is_empty() {
                out.active_layout = ws.layout_id.clone();
            }
        }
        if !found {
            out.workspaces.push(WorkspaceSnapshot {
                id,
                name: id.to_string(),
                layout_id: out.active_layout.clone(),
                window_count: 0,
                active: true,
                urgent: false,
            });
        }
    }
    set_focus(comp, first_active_window(comp));
}

fn first_active_window(comp: &CompositorSnapshot) -> Option<u64> {
    let active_ws = focused_output_ref(comp, None).map_or(1, |o| o.active_workspace);
    comp.windows
        .iter()
        .find(|win| win.workspace_id == active_ws)
        .map(|win| win.id)
}

fn set_focus(comp: &mut CompositorSnapshot, focused: Option<u64>) {
    comp.focused_window_id = focused;
    for win in &mut comp.windows {
        win.focused = Some(win.id) == focused;
    }
}

fn close_window(comp: &mut CompositorSnapshot, id: u64) {
    comp.windows.retain(|win| win.id != id);
    if comp.focused_window_id == Some(id) {
        comp.focused_window_id = first_active_window(comp);
    }
    let windows = &comp.windows;
    for out in &mut comp.outputs {
        for ws in &mut out.workspaces {
            ws.window_count = windows.iter().filter(|w| w.workspace_id == ws.id).count();
        }
    }
}

fn next_layout(comp: &CompositorSnapshot, output_name: Option<&str>) -> Option<String> {
    let layouts = &comp.available_layouts;
    if layouts.is_empty() {
        return None;
    }
    let active_layout =
        focused_output_ref(comp, output_name).map_or("", |o| o.active_layout.as_str());
    let current = layouts.iter().position(|l| l == active_layout).unwrap_or(0);
    Some(layouts[(current + 1) % layouts.len()].clone())
}

fn set_layout(comp: &mut CompositorSnapshot, output_name: Option<&str>, layout: String) {
    if let Some(out) = focused_output_mut(comp, output_name) {
        out.active_layout = layout.clone();
        for ws in &mut out.workspaces {
            if ws.id == out.active_workspace || ws.active {
                ws.layout_id = layout.clone();
            }
        }
    }
}
