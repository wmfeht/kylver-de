// SPDX-License-Identifier: MIT

use kylver_protocol::automation::ErrorCode;
use kylver_protocol::automation::command::{
    DesktopAction, Event as InputEvent, KeyAction, Modifier, WindowAction,
};
use kylver_protocol::ipc::broker::live::{
    LiveActionResult, LiveDesktopAction, LiveDesktopSnapshot, LiveInputEvent, LivePointerButton,
    LiveWindowAction,
};
use serde_json::{Value, json};

use super::refs::LiveRefs;

pub fn translate_window_action(
    action: &WindowAction,
    refs: &LiveRefs,
) -> Result<(u64, LiveWindowAction), ErrorCode> {
    match action {
        WindowAction::Focus { window } => {
            Ok((require_window(refs, window)?, LiveWindowAction::Focus))
        }
        WindowAction::Close { window } => {
            Ok((require_window(refs, window)?, LiveWindowAction::Close))
        }
        WindowAction::ToggleFloat { window } => {
            Ok((require_window(refs, window)?, LiveWindowAction::ToggleFloat))
        }
        WindowAction::Stash { window } => {
            Ok((require_window(refs, window)?, LiveWindowAction::Stash))
        }
        WindowAction::Unstash { window } => {
            Ok((require_window(refs, window)?, LiveWindowAction::Unstash))
        }
        WindowAction::MoveWorkspace { window, workspace } => Ok((
            require_window(refs, window)?,
            LiveWindowAction::MoveWorkspace {
                workspace: workspace.get(),
            },
        )),
        WindowAction::MoveOutput { window, output } => Ok((
            require_window(refs, window)?,
            LiveWindowAction::MoveOutput {
                output_id: require_output(refs, output)?,
            },
        )),
    }
}

pub fn translate_desktop_action(
    action: &DesktopAction,
    refs: &LiveRefs,
) -> Result<LiveDesktopAction, ErrorCode> {
    Ok(match action {
        DesktopAction::SwitchWorkspace { output, workspace } => {
            LiveDesktopAction::SwitchWorkspace {
                output_id: require_output(refs, output)?,
                workspace: workspace.get(),
            }
        }
        DesktopAction::SetLayout { output, layout } => LiveDesktopAction::SetLayout {
            output_id: require_output(refs, output)?,
            layout: layout.clone(),
        },
        DesktopAction::CycleLayout { output } => LiveDesktopAction::CycleLayout {
            output_id: require_output(refs, output)?,
        },
        DesktopAction::OverviewOpen {} => LiveDesktopAction::OverviewOpen,
        DesktopAction::OverviewClose {} => LiveDesktopAction::OverviewClose { confirm: false },
        DesktopAction::OverviewToggle {} => LiveDesktopAction::OverviewToggle,
        DesktopAction::OverviewFilter { filter } => LiveDesktopAction::OverviewSetFilter {
            filter: filter.clone(),
        },
        DesktopAction::OverviewMove { direction } => LiveDesktopAction::OverviewMoveSelection {
            direction: direction.clone(),
        },
        DesktopAction::OverviewConfirm {} => LiveDesktopAction::OverviewClose { confirm: true },
        DesktopAction::LauncherOpen {} => LiveDesktopAction::LauncherShow,
        DesktopAction::LauncherClose {} => LiveDesktopAction::LauncherClose,
        DesktopAction::LauncherToggle {} => LiveDesktopAction::LauncherToggle,
    })
}

pub fn translate_input_events(
    events: &[InputEvent],
    default_point: Option<[f64; 2]>,
) -> Result<Vec<LiveInputEvent>, ErrorCode> {
    let mut out = Vec::with_capacity(events.len());
    for event in events {
        out.push(translate_one_event(event, default_point)?);
    }
    Ok(out)
}

fn translate_one_event(
    event: &InputEvent,
    default_point: Option<[f64; 2]>,
) -> Result<LiveInputEvent, ErrorCode> {
    match event {
        InputEvent::Text { text } => Ok(LiveInputEvent::Text { text: text.clone() }),
        InputEvent::Key { key, mods, action } => Ok(translate_key(key, mods, *action)),
        InputEvent::Click { .. } => {
            let [x, y] = default_point.ok_or(ErrorCode::InvalidArgument)?;
            Ok(LiveInputEvent::PointerClick {
                x,
                y,
                button: LivePointerButton::Primary,
                count: 1,
            })
        }
        InputEvent::ClickPx { click_px: [x, y] } => Ok(LiveInputEvent::PointerClick {
            x: f64::from(*x),
            y: f64::from(*y),
            button: LivePointerButton::Primary,
            count: 1,
        }),
        InputEvent::Move { point: [x, y] } => Ok(LiveInputEvent::PointerMove {
            x: f64::from(*x),
            y: f64::from(*y),
        }),
        InputEvent::Down { down } => {
            let [x, y] = default_point.unwrap_or([0.0, 0.0]);
            Ok(LiveInputEvent::PointerDown {
                x,
                y,
                button: pointer_button(*down)?,
            })
        }
        InputEvent::Up { up } => {
            let [x, y] = default_point.unwrap_or([0.0, 0.0]);
            Ok(LiveInputEvent::PointerUp {
                x,
                y,
                button: pointer_button(*up)?,
            })
        }
        InputEvent::Wheel { wheel: [dx, dy] } => {
            let [x, y] = default_point.unwrap_or([0.0, 0.0]);
            Ok(LiveInputEvent::PointerScroll {
                x,
                y,
                dx: f64::from(*dx),
                dy: f64::from(*dy),
            })
        }
        InputEvent::Drag { drag: [from, to] } => Ok(LiveInputEvent::PointerDrag {
            from: [f64::from(from[0]), f64::from(from[1])],
            to: [f64::from(to[0]), f64::from(to[1])],
            button: LivePointerButton::Primary,
        }),
        _ => Err(ErrorCode::Unsupported),
    }
}

fn translate_key(key: &str, mods: &[Modifier], action: Option<KeyAction>) -> LiveInputEvent {
    let mods = mods
        .iter()
        .map(|m| match m {
            Modifier::Ctrl => "ctrl".to_owned(),
            Modifier::Alt => "alt".to_owned(),
            Modifier::Shift => "shift".to_owned(),
            Modifier::Super => "super".to_owned(),
        })
        .collect();
    match action.unwrap_or(KeyAction::Press) {
        KeyAction::Press => LiveInputEvent::Key {
            key: key.to_owned(),
            mods,
        },
        KeyAction::Down => LiveInputEvent::KeyDown {
            key: key.to_owned(),
            mods,
        },
        KeyAction::Up => LiveInputEvent::KeyUp {
            key: key.to_owned(),
            mods,
        },
    }
}

fn pointer_button(button: u32) -> Result<LivePointerButton, ErrorCode> {
    match button {
        1 | 272 => Ok(LivePointerButton::Primary),
        2 | 273 => Ok(LivePointerButton::Secondary),
        3 | 274 => Ok(LivePointerButton::Middle),
        _ => Err(ErrorCode::InvalidArgument),
    }
}

fn require_window(refs: &LiveRefs, token: &str) -> Result<u64, ErrorCode> {
    refs.resolve_window(token)
        .map(|entry| entry.info.id)
        .ok_or(ErrorCode::StaleTarget)
}

fn require_output(refs: &LiveRefs, token: &str) -> Result<u64, ErrorCode> {
    refs.resolve_output(token)
        .map(|entry| entry.id)
        .ok_or(ErrorCode::StaleTarget)
}

pub fn snapshot_to_json(
    snapshot: &LiveDesktopSnapshot,
    refs: &LiveRefs,
    max_items: Option<usize>,
) -> Value {
    let limit = max_items.unwrap_or(128).min(128);
    let outputs: Vec<Value> = snapshot
        .outputs
        .iter()
        .take(limit)
        .filter_map(|output| output_to_json(output, refs))
        .collect();
    let windows: Vec<Value> = snapshot
        .windows
        .iter()
        .take(limit)
        .filter_map(|win| window_to_json(win, refs))
        .collect();
    let focused_window = snapshot.focused_window.and_then(|id| refs.window_ref(id));
    let keyboard_owner = target_owner_json(snapshot.keyboard_owner, refs);
    let pointer_target = target_owner_json(snapshot.pointer_target, refs);
    let blocking_modal = snapshot
        .blocking_modal
        .and_then(|id| refs.window_ref(id))
        .map(|token| json!({ "ref": token, "protected": false }));
    let overview_state = snapshot
        .overview_state
        .as_ref()
        .map(|overview| overview_to_json(overview, refs));
    json!({
        "structural_revision": snapshot.structural_revision,
        "output_epoch": snapshot.output_epoch,
        "outputs": outputs,
        "windows": windows,
        "focused_window": focused_window,
        "keyboard_owner": keyboard_owner,
        "pointer_target": pointer_target,
        "blocking_modal": blocking_modal,
        "overview_state": overview_state,
    })
}

fn output_to_json(
    output: &kylver_protocol::ipc::broker::live::LiveOutputInfo,
    refs: &LiveRefs,
) -> Option<Value> {
    let token = refs.output_ref(output.id)?;
    Some(json!({
        "ref": token,
        "name": output.name,
        "bounds_logical": output.bounds_logical,
        "usable_bounds_logical": output.usable_bounds_logical,
        "scale_120": output.scale_120,
        "transform": output.transform,
        "active_workspace": output.active_workspace,
        "layout": output.layout,
    }))
}

fn window_to_json(
    win: &kylver_protocol::ipc::broker::live::LiveWindowInfo,
    refs: &LiveRefs,
) -> Option<Value> {
    let token = refs.window_ref(win.id)?;
    let output_ref = refs.output_ref(win.output_id);
    let modal_parent = win.modal_parent.and_then(|pid| refs.window_ref(pid));
    Some(json!({
        "ref": token,
        "output": output_ref,
        "pid": win.pid,
        "app_id": win.app_id,
        "title": win.title,
        "workspace": win.workspace,
        "bounds_logical": win.bounds_logical,
        "visual_bounds_logical": win.visual_bounds_logical,
        "floating": win.floating,
        "stashed": win.stashed,
        "focused": win.focused,
        "modal_parent": modal_parent,
        "xwayland": win.xwayland,
    }))
}

fn target_owner_json(window_id: Option<u64>, refs: &LiveRefs) -> Option<Value> {
    let token = refs.window_ref(window_id?)?;
    Some(json!({ "kind": "window", "ref": token }))
}

fn overview_to_json(
    overview: &kylver_protocol::ipc::broker::live::LiveOverviewInfo,
    refs: &LiveRefs,
) -> Value {
    let visible: Vec<&str> = overview
        .visible_windows
        .iter()
        .filter_map(|id| refs.window_ref(*id))
        .collect();
    let selected = overview.selected_window.and_then(|id| refs.window_ref(id));
    json!({
        "filter": overview.filter,
        "visible_windows": visible,
        "selected_window": selected,
    })
}

pub fn action_result_to_json(result: &LiveActionResult, refs: &LiveRefs) -> Value {
    let window = result.window_id.and_then(|id| refs.window_ref(id));
    let output = result.output_id.and_then(|id| refs.output_ref(id));
    let overview_selected = result.overview_selected.and_then(|id| refs.window_ref(id));
    json!({
        "structural_revision": result.structural_revision,
        "window": window,
        "workspace": result.workspace,
        "output": output,
        "floating": result.floating,
        "stashed": result.stashed,
        "close_requested": result.close_requested,
        "layout": result.layout,
        "overview_active": result.overview_active,
        "overview_filter": result.overview_filter,
        "overview_selected": overview_selected,
        "delivered_events": result.delivered_events,
    })
}
