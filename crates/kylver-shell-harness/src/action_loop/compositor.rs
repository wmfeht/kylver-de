// SPDX-License-Identifier: MIT

//! Local compositor transitions. A missing target can suppress snapshot publication.

use kylver_protocol::ipc::{
    CompositorSnapshot, KeyboardLayoutSnapshot, WorkspaceSnapshot, XkbLayoutEntry,
};
use kylver_services::ServiceHub;
use kylver_shell_core::ShellAction;

pub(super) fn apply(comp: &mut CompositorSnapshot, action: ShellAction, hub: &ServiceHub) {
    match action {
        ShellAction::SwitchWorkspace(id) => switch_workspace(comp, id),
        ShellAction::CycleLayout => {
            let Some(next) = next_layout(comp) else {
                return;
            };
            set_layout(comp, next);
        }
        ShellAction::SetLayout(layout) => set_layout(comp, layout),
        ShellAction::FocusWindow(id) => {
            let Some(target) = comp.windows.iter().find(|win| win.id == id) else {
                return;
            };
            comp.active_workspace = target.workspace_id;
            for ws in &mut comp.workspaces {
                ws.active = ws.id == comp.active_workspace;
            }
            set_focus(comp, Some(id));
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

fn switch_workspace(comp: &mut CompositorSnapshot, id: u32) {
    comp.active_workspace = id;
    let mut found = false;
    for ws in &mut comp.workspaces {
        ws.active = ws.id == id;
        if !ws.active {
            continue;
        }
        found = true;
        ws.urgent = false;
        if !ws.layout_id.is_empty() {
            comp.active_layout = ws.layout_id.clone();
        }
    }
    if !found {
        comp.workspaces.push(WorkspaceSnapshot {
            id,
            name: id.to_string(),
            layout_id: comp.active_layout.clone(),
            window_count: 0,
            active: true,
            urgent: false,
        });
    }
    set_focus(comp, first_active_window(comp));
}

fn first_active_window(comp: &CompositorSnapshot) -> Option<u64> {
    comp.windows
        .iter()
        .find(|win| win.workspace_id == comp.active_workspace)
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
    for ws in &mut comp.workspaces {
        ws.window_count = comp
            .windows
            .iter()
            .filter(|w| w.workspace_id == ws.id)
            .count();
    }
}

fn next_layout(comp: &CompositorSnapshot) -> Option<String> {
    let layouts = &comp.available_layouts;
    if layouts.is_empty() {
        return None;
    }
    let current = layouts
        .iter()
        .position(|l| l == &comp.active_layout)
        .unwrap_or(0);
    Some(layouts[(current + 1) % layouts.len()].clone())
}

fn set_layout(comp: &mut CompositorSnapshot, layout: String) {
    comp.active_layout = layout;
    for ws in &mut comp.workspaces {
        if ws.id == comp.active_workspace || ws.active {
            ws.layout_id = comp.active_layout.clone();
        }
    }
}
