// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::Rect;
use kylver_core::desktop_widgets::placement::{
    WidgetAnchor, resolve_widget_rect, snap_widget_rect,
};

use super::config::{
    ConfigAnchor, DesktopWidgetPlacement, is_positive_finite_size, validate_config,
};
use super::config_merge::detect_conflicting_ids;
use super::placement_types::{
    ActiveGesture, DragGestureKind, ExternalConflictPrompt, LogicalOutput, PlacementEditorAction,
    PlacementEditorEffect, PlacementEditorState,
};

#[must_use]
pub fn reduce_placement_editor(
    mut state: PlacementEditorState,
    action: PlacementEditorAction,
) -> (PlacementEditorState, Vec<PlacementEditorEffect>) {
    let mut effects = Vec::new();
    match action {
        PlacementEditorAction::UpdateOutputs(outputs) => {
            state.outputs = outputs;
            effects.push(PlacementEditorEffect::RecomputeLayout);
        }
        PlacementEditorAction::EnterEditor => enter_editor(&mut state),
        PlacementEditorAction::Select(id) => state.selected_id = id,
        PlacementEditorAction::AddWidget(widget) => add_widget(&mut state, widget, &mut effects),
        PlacementEditorAction::RemoveWidget { id } => remove_widget(&mut state, &id, &mut effects),
        PlacementEditorAction::DuplicateWidget { source_id } => {
            duplicate_widget(&mut state, &source_id, &mut effects);
        }
        PlacementEditorAction::ResetPlacement { id, preferred_size } => {
            reset_placement(&mut state, &id, preferred_size, &mut effects);
        }
        PlacementEditorAction::MoveToCurrentOutput {
            id,
            output_identity,
        } => {
            update_field(&mut state, &id, &mut effects, |w| {
                w.output = output_identity;
            });
        }
        other => dispatch_property_or_gesture(&mut state, other, &mut effects),
    }
    (state, effects)
}

fn dispatch_property_or_gesture(
    state: &mut PlacementEditorState,
    action: PlacementEditorAction,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    match action {
        PlacementEditorAction::SetAnchor { id, anchor } => {
            update_field(state, &id, effects, |w| w.anchor = anchor);
        }
        PlacementEditorAction::SetOffset { id, offset } => {
            update_field(state, &id, effects, |w| w.offset = offset);
        }
        PlacementEditorAction::SetSize { id, size } => {
            set_size(state, &id, size, effects);
        }
        PlacementEditorAction::SetOpacity { id, opacity } => {
            update_field(state, &id, effects, |w| w.opacity = opacity.clamp(0.0, 1.0));
        }
        PlacementEditorAction::SetInteractive { id, interactive } => {
            update_field(state, &id, effects, |w| w.interactive = interactive);
        }
        PlacementEditorAction::SetPrivate { id, private } => {
            update_field(state, &id, effects, |w| w.private = private);
        }
        PlacementEditorAction::SetEnabled { id, enabled } => {
            update_field(state, &id, effects, |w| w.enabled = enabled);
        }
        PlacementEditorAction::SetWorkspace { id, workspace } => {
            update_field(state, &id, effects, |w| w.workspace = workspace);
        }
        PlacementEditorAction::SetPluginSettings { id, settings } => {
            merge_settings(state, &id, settings, effects);
        }
        PlacementEditorAction::MoveForward { id } => shift_z(state, &id, 1, effects),
        PlacementEditorAction::MoveBack { id } => shift_z(state, &id, -1, effects),
        PlacementEditorAction::Nudge { id, dx, dy, shift } => {
            let step = if shift { 10.0 } else { 1.0 };
            update_field(state, &id, effects, |w| {
                w.offset[0] += dx as f32 * step;
                w.offset[1] += dy as f32 * step;
            });
        }
        other => dispatch_session_action(state, other, effects),
    }
}

fn dispatch_session_action(
    state: &mut PlacementEditorState,
    action: PlacementEditorAction,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    match action {
        PlacementEditorAction::BeginDrag { id, kind, pointer } => {
            begin_drag(state, &id, kind, pointer);
        }
        PlacementEditorAction::UpdateDrag { pointer, alt_held } => {
            update_drag(state, pointer, alt_held, effects);
        }
        PlacementEditorAction::EndDrag => {
            state.active_gesture = None;
            state.snap_guides.clear();
        }
        PlacementEditorAction::Undo => apply_undo(state, effects),
        PlacementEditorAction::Redo => apply_redo(state, effects),
        PlacementEditorAction::Escape => handle_escape(state, effects),
        PlacementEditorAction::Done => commit_draft(state, effects),
        PlacementEditorAction::SaveSucceeded { saved_digest } => {
            state.live_config = state.draft_config.clone();
            state.last_base_digest = saved_digest;
            state.editing = false;
            state.active_gesture = None;
            state.snap_guides.clear();
            state.conflict_prompt = None;
            state.last_error = None;
            effects.push(PlacementEditorEffect::EditorClosed { committed: true });
        }
        PlacementEditorAction::SaveFailed { error } => {
            state.last_error = Some(error);
        }
        PlacementEditorAction::Cancel => cancel_draft(state, effects),
        PlacementEditorAction::ExternalConfigChanged {
            disk_digest,
            external_config,
        } => {
            handle_external_change(state, disk_digest, external_config);
        }
        PlacementEditorAction::ResolveConflictReload => reload_from_conflict(state, effects),
        PlacementEditorAction::ResolveConflictKeepDraft => state.conflict_prompt = None,
        _ => {}
    }
}

fn enter_editor(state: &mut PlacementEditorState) {
    if state.editing {
        return;
    }
    state.editing = true;
    state.draft_config = state.live_config.clone();
    state.undo_stack.clear();
    state.redo_stack.clear();
    state.active_gesture = None;
    state.snap_guides.clear();
    state.last_error = None;
}

fn add_widget(
    state: &mut PlacementEditorState,
    widget: DesktopWidgetPlacement,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    if !state.editing {
        enter_editor(state);
    }
    if state.draft_config.widgets.iter().any(|w| w.id == widget.id) {
        state.last_error = Some(format!("duplicate widget id '{}'", widget.id));
        return;
    }
    state.push_undo();
    state.selected_id = Some(widget.id.clone());
    state.draft_config.widgets.push(widget);
    state.last_error = None;
    effects.push(PlacementEditorEffect::RecomputeLayout);
}

fn remove_widget(
    state: &mut PlacementEditorState,
    id: &str,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    if !state.editing {
        return;
    }
    let before = state.draft_config.widgets.len();
    state.push_undo();
    state.draft_config.widgets.retain(|w| w.id != id);
    if state.draft_config.widgets.len() == before {
        state.undo_stack.pop();
        return;
    }
    if state.selected_id.as_deref() == Some(id) {
        state.selected_id = None;
    }
    if state
        .active_gesture
        .as_ref()
        .is_some_and(|g| g.widget_id == id)
    {
        state.active_gesture = None;
        state.snap_guides.clear();
    }
    effects.push(PlacementEditorEffect::RemoveGrantsForPlacement {
        placement_id: id.to_owned(),
    });
    effects.push(PlacementEditorEffect::RecomputeLayout);
}

fn duplicate_widget(
    state: &mut PlacementEditorState,
    source_id: &str,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    if !state.editing {
        return;
    }
    let Some(source) = state
        .draft_config
        .widgets
        .iter()
        .find(|w| w.id == source_id)
        .cloned()
    else {
        return;
    };
    let existing = state.existing_ids();
    let new_id = alloc_duplicate_id(&source.id, &existing, &mut state.next_duplicate_seq);
    let mut copy = source;
    copy.id = new_id.clone();
    copy.offset[0] += 24.0;
    copy.offset[1] += 24.0;
    state.push_undo();
    state.draft_config.widgets.push(copy);
    state.selected_id = Some(new_id.clone());
    // Duplicating a widget creates a fresh placement with zero inherited grants.
    effects.push(PlacementEditorEffect::ZeroGrantsForPlacement {
        placement_id: new_id,
    });
    effects.push(PlacementEditorEffect::RecomputeLayout);
}

fn alloc_duplicate_id(
    base: &str,
    existing: &std::collections::BTreeSet<String>,
    seq: &mut u64,
) -> String {
    loop {
        let candidate = format!("{base}-copy-{}", *seq);
        *seq = seq.saturating_add(1);
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
}

fn reset_placement(
    state: &mut PlacementEditorState,
    id: &str,
    preferred_size: [f32; 2],
    effects: &mut Vec<PlacementEditorEffect>,
) {
    update_field(state, id, effects, |w| {
        w.anchor = ConfigAnchor::TopLeft;
        w.offset = [0.0, 0.0];
        if is_positive_finite_size(preferred_size) {
            w.size = preferred_size;
        }
        w.opacity = 1.0;
    });
}

fn set_size(
    state: &mut PlacementEditorState,
    id: &str,
    size: [f32; 2],
    effects: &mut Vec<PlacementEditorEffect>,
) {
    if !is_positive_finite_size(size) {
        state.last_error = Some("size must be finite and positive".to_owned());
        return;
    }
    update_field(state, id, effects, |w| w.size = size);
}

fn merge_settings(
    state: &mut PlacementEditorState,
    id: &str,
    settings: BTreeMap<String, toml::Value>,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    update_field(state, id, effects, |w| {
        for (k, v) in settings {
            w.settings.insert(k, v);
        }
    });
}

fn shift_z(
    state: &mut PlacementEditorState,
    id: &str,
    direction: i32,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    update_field(state, id, effects, |w| {
        w.z = w.z.saturating_add(direction);
    });
}

fn update_field(
    state: &mut PlacementEditorState,
    id: &str,
    effects: &mut Vec<PlacementEditorEffect>,
    apply: impl FnOnce(&mut DesktopWidgetPlacement),
) {
    if !state.editing {
        return;
    }
    if !state.draft_config.widgets.iter().any(|w| w.id == id) {
        return;
    }
    state.push_undo();
    if let Some(widget) = state.draft_widget_mut(id) {
        apply(widget);
    }
    state.last_error = None;
    effects.push(PlacementEditorEffect::RecomputeLayout);
}

fn begin_drag(
    state: &mut PlacementEditorState,
    id: &str,
    kind: DragGestureKind,
    pointer: [f32; 2],
) {
    if !state.editing || !state.draft_config.widgets.iter().any(|w| w.id == id) {
        return;
    }
    state.push_undo();
    state.selected_id = Some(id.to_owned());
    state.active_gesture = Some(ActiveGesture {
        widget_id: id.to_owned(),
        kind,
        start_pointer: pointer,
    });
    state.snap_guides.clear();
}

fn update_drag(
    state: &mut PlacementEditorState,
    pointer: [f32; 2],
    alt_held: bool,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    let Some(gesture) = state.active_gesture.clone() else {
        return;
    };
    let dx = pointer[0] - gesture.start_pointer[0];
    let dy = pointer[1] - gesture.start_pointer[1];
    match gesture.kind {
        DragGestureKind::Move { start_offset } => {
            apply_move_drag(
                state,
                MoveDragInput {
                    id: &gesture.widget_id,
                    start_offset,
                    delta: (dx, dy),
                    alt_held,
                },
            );
        }
        DragGestureKind::Resize { start_size } => {
            let nw = (start_size[0] + dx).max(1.0);
            let nh = (start_size[1] + dy).max(1.0);
            if let Some(widget) = state.draft_widget_mut(&gesture.widget_id) {
                widget.size = [nw, nh];
            }
            state.snap_guides.clear();
        }
    }
    effects.push(PlacementEditorEffect::RecomputeLayout);
}

struct MoveDragInput<'a> {
    id: &'a str,
    start_offset: [f32; 2],
    delta: (f32, f32),
    alt_held: bool,
}

fn apply_move_drag(state: &mut PlacementEditorState, drag: MoveDragInput<'_>) {
    let raw_offset = [
        drag.start_offset[0] + drag.delta.0,
        drag.start_offset[1] + drag.delta.1,
    ];
    let Some(widget) = state
        .draft_config
        .widgets
        .iter()
        .find(|w| w.id == drag.id)
        .cloned()
    else {
        return;
    };
    let Some(output) = resolve_widget_output(state, &widget).cloned() else {
        if let Some(w) = state.draft_widget_mut(drag.id) {
            w.offset = raw_offset;
        }
        state.snap_guides.clear();
        return;
    };
    let anchor = WidgetAnchor::from(widget.anchor);
    let candidate = resolve_widget_rect(
        output.usable_rect,
        (widget.size[0], widget.size[1]),
        anchor,
        (raw_offset[0], raw_offset[1]),
    );
    let neighbors = state.neighbor_rects(drag.id, &output.identity);
    let snapped = snap_widget_rect(candidate, output.usable_rect, &neighbors, drag.alt_held);
    let (ax, ay) = anchor.fractions();
    let base_x = output.usable_rect.x + ax * (output.usable_rect.width - widget.size[0]);
    let base_y = output.usable_rect.y + ay * (output.usable_rect.height - widget.size[1]);
    if let Some(w) = state.draft_widget_mut(drag.id) {
        w.offset = [snapped.x - base_x, snapped.y - base_y];
    }
    state.snap_guides = snapped.guides;
}

fn resolve_widget_output<'a>(
    state: &'a PlacementEditorState,
    widget: &DesktopWidgetPlacement,
) -> Option<&'a LogicalOutput> {
    if widget.output == "primary" {
        let primary_id = state.primary_output_identity()?;
        state.outputs.iter().find(|o| o.identity == primary_id)
    } else {
        state.outputs.iter().find(|o| o.identity == widget.output)
    }
}

fn apply_undo(state: &mut PlacementEditorState, effects: &mut Vec<PlacementEditorEffect>) {
    if !state.editing {
        return;
    }
    if let Some(prev) = state.undo_stack.pop() {
        let current = std::mem::replace(&mut state.draft_config, prev);
        state.redo_stack.push(current);
        effects.push(PlacementEditorEffect::RecomputeLayout);
    }
}

fn apply_redo(state: &mut PlacementEditorState, effects: &mut Vec<PlacementEditorEffect>) {
    if !state.editing {
        return;
    }
    if let Some(next) = state.redo_stack.pop() {
        let current = std::mem::replace(&mut state.draft_config, next);
        state.undo_stack.push(current);
        effects.push(PlacementEditorEffect::RecomputeLayout);
    }
}

fn handle_escape(state: &mut PlacementEditorState, effects: &mut Vec<PlacementEditorEffect>) {
    if state.active_gesture.take().is_some() {
        state.snap_guides.clear();
        apply_undo(state, effects);
        return;
    }
    if state.editing {
        cancel_draft(state, effects);
    }
}

fn commit_draft(state: &mut PlacementEditorState, effects: &mut Vec<PlacementEditorEffect>) {
    if !state.editing {
        return;
    }
    if let Err(err) = validate_config(&state.draft_config) {
        state.last_error = Some(err.to_string());
        return;
    }
    effects.push(PlacementEditorEffect::SaveConfig(
        state.draft_config.clone(),
    ));
}

fn cancel_draft(state: &mut PlacementEditorState, effects: &mut Vec<PlacementEditorEffect>) {
    state.editing = false;
    state.draft_config = state.live_config.clone();
    state.active_gesture = None;
    state.snap_guides.clear();
    state.undo_stack.clear();
    state.redo_stack.clear();
    state.conflict_prompt = None;
    state.last_error = None;
    effects.push(PlacementEditorEffect::RestoreLiveArrangement);
    effects.push(PlacementEditorEffect::EditorClosed { committed: false });
}

fn handle_external_change(
    state: &mut PlacementEditorState,
    disk_digest: String,
    external_config: super::config::DesktopWidgetsConfig,
) {
    if !state.editing {
        state.live_config = external_config.clone();
        state.draft_config = external_config;
        state.last_base_digest = disk_digest;
        return;
    }
    let conflicting_ids =
        detect_conflicting_ids(&state.live_config, &external_config, &state.draft_config);
    state.conflict_prompt = Some(ExternalConflictPrompt {
        disk_digest,
        conflicting_ids,
        external_config,
    });
}

fn reload_from_conflict(
    state: &mut PlacementEditorState,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    let Some(prompt) = state.conflict_prompt.take() else {
        return;
    };
    state.live_config = prompt.external_config.clone();
    state.draft_config = prompt.external_config;
    state.last_base_digest = prompt.disk_digest;
    state.undo_stack.clear();
    state.redo_stack.clear();
    state.active_gesture = None;
    state.snap_guides.clear();
    state.last_error = None;
    effects.push(PlacementEditorEffect::RecomputeLayout);
}

#[must_use]
pub fn candidate_rect_on_output(widget: &DesktopWidgetPlacement, output: &LogicalOutput) -> Rect {
    resolve_widget_rect(
        output.usable_rect,
        (widget.size[0], widget.size[1]),
        WidgetAnchor::from(widget.anchor),
        (widget.offset[0], widget.offset[1]),
    )
}
