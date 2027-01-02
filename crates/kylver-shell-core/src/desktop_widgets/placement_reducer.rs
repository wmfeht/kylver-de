// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use kylver_core::Rect;
use kylver_core::desktop_widgets::placement::{
    SNAP_THRESHOLD_PX, SnapAxis, SnapGuide, WidgetAnchor, resolve_widget_rect, snap_widget_rect,
};

use super::config::{
    ConfigAnchor, DesktopWidgetPlacement, DesktopWidgetsConfig, is_finite_pair,
    is_positive_finite_size, validate_config,
};
use super::config_merge::detect_conflicting_ids;
use super::placement_types::{
    ActiveGesture, DraftSnapshot, DragGestureKind, ExternalConflictPrompt, LogicalOutput,
    PlacementEditorAction, PlacementEditorEffect, PlacementEditorState,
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
        PlacementEditorAction::ReplaceWidget(widget) => {
            replace_widget(&mut state, widget, &mut effects);
        }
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
        PlacementEditorAction::SetOffset { id, offset } => set_offset(state, &id, offset, effects),
        PlacementEditorAction::SetSize { id, size } => set_size(state, &id, size, effects),
        PlacementEditorAction::SetOpacity { id, opacity } => {
            set_opacity(state, &id, opacity, effects);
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
            set_workspace(state, &id, workspace, effects);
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
            finish_save_succeeded(state, saved_digest, effects);
        }
        PlacementEditorAction::SaveFailed { error } => state.last_error = Some(error),
        PlacementEditorAction::Cancel => cancel_draft(state, effects),
        PlacementEditorAction::ExternalConfigChanged {
            disk_digest,
            external_config,
        } => handle_external_change(state, disk_digest, external_config),
        PlacementEditorAction::ResolveConflictReload => reload_from_conflict(state, effects),
        PlacementEditorAction::ResolveConflictKeepDraft => state.conflict_prompt = None,
        _ => {}
    }
}

fn finish_save_succeeded(
    state: &mut PlacementEditorState,
    saved_digest: String,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    // Only tear down live grants/policy/IPC once the draft is durably committed.
    let kept: BTreeSet<&str> = state
        .draft_config
        .widgets
        .iter()
        .map(|w| w.id.as_str())
        .collect();
    let mut revoke_ids = std::mem::take(&mut state.replaced_ids);
    for old in &state.live_config.widgets {
        let removed = !kept.contains(old.id.as_str());
        let replaced_plugin = state
            .draft_config
            .widgets
            .iter()
            .find(|w| w.id == old.id)
            .is_some_and(|w| w.plugin != old.plugin);
        if removed || replaced_plugin {
            revoke_ids.insert(old.id.clone());
        }
    }
    for placement_id in revoke_ids {
        effects.push(PlacementEditorEffect::RemoveGrantsForPlacement { placement_id });
    }
    state.live_config = state.draft_config.clone();
    state.last_base_digest = saved_digest;
    state.editing = false;
    state.active_gesture = None;
    state.snap_guides.clear();
    state.conflict_prompt = None;
    state.replaced_ids.clear();
    state.last_error = None;
    state.validate_selection();
    effects.push(PlacementEditorEffect::RecomputeLayout);
    effects.push(PlacementEditorEffect::EditorClosed { committed: true });
}

fn enter_editor(state: &mut PlacementEditorState) {
    if state.editing {
        return;
    }
    state.editing = true;
    state.draft_config = state.live_config.clone();
    state.undo_stack.clear();
    state.redo_stack.clear();
    state.replaced_ids.clear();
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

fn replace_widget(
    state: &mut PlacementEditorState,
    widget: DesktopWidgetPlacement,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    if !state.editing {
        enter_editor(state);
    }
    state.push_undo();
    if let Some(existing) = state
        .draft_config
        .widgets
        .iter_mut()
        .find(|w| w.id == widget.id)
    {
        state.replaced_ids.insert(widget.id.clone());
        *existing = widget.clone();
    } else {
        state.draft_config.widgets.push(widget.clone());
    }
    state.selected_id = Some(widget.id);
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
    state.validate_selection();
    if state
        .active_gesture
        .as_ref()
        .is_some_and(|g| g.widget_id == id)
    {
        state.active_gesture = None;
        state.snap_guides.clear();
    }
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
    effects.push(PlacementEditorEffect::ZeroGrantsForPlacement {
        placement_id: new_id,
    });
    effects.push(PlacementEditorEffect::RecomputeLayout);
}

fn alloc_duplicate_id(base: &str, existing: &BTreeSet<String>, seq: &mut u64) -> String {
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

fn update_validated(
    (state, id): (&mut PlacementEditorState, &str),
    effects: &mut Vec<PlacementEditorEffect>,
    valid: (bool, &'static str),
    apply: impl FnOnce(&mut DesktopWidgetPlacement),
) {
    if !valid.0 {
        state.last_error = Some(valid.1.to_owned());
        return;
    }
    update_field(state, id, effects, apply);
}

fn set_offset(
    state: &mut PlacementEditorState,
    id: &str,
    offset: [f32; 2],
    effects: &mut Vec<PlacementEditorEffect>,
) {
    update_validated(
        (state, id),
        effects,
        (is_finite_pair(offset), "offset must be finite"),
        |w| w.offset = offset,
    );
}

fn set_size(
    state: &mut PlacementEditorState,
    id: &str,
    size: [f32; 2],
    effects: &mut Vec<PlacementEditorEffect>,
) {
    update_validated(
        (state, id),
        effects,
        (
            is_positive_finite_size(size),
            "size must be finite and positive",
        ),
        |w| w.size = size,
    );
}

fn set_opacity(
    state: &mut PlacementEditorState,
    id: &str,
    opacity: f32,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    update_validated(
        (state, id),
        effects,
        (opacity.is_finite(), "opacity must be finite"),
        |w| w.opacity = opacity.clamp(0.0, 1.0),
    );
}

fn set_workspace(
    state: &mut PlacementEditorState,
    id: &str,
    workspace: String,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    let trimmed = workspace.trim().to_owned();
    if trimmed.is_empty() {
        state.last_error = Some("workspace must not be empty".to_owned());
        return;
    }
    update_field(state, id, effects, |w| w.workspace = trimmed);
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
    if !state.editing || !state.draft_config.widgets.iter().any(|w| w.id == id) {
        return;
    }
    state.push_undo();
    if let Some(widget) = state.draft_widget_mut(id) {
        apply(widget);
    }
    state.last_error = None;
    effects.push(PlacementEditorEffect::RecomputeLayout);
}

fn can_begin_drag(state: &PlacementEditorState, id: &str, pointer: [f32; 2]) -> bool {
    if !state.editing || !is_finite_pair(pointer) {
        return false;
    }
    state.draft_config.widgets.iter().any(|w| w.id == id)
}

fn begin_drag(
    state: &mut PlacementEditorState,
    id: &str,
    kind: DragGestureKind,
    pointer: [f32; 2],
) {
    if !can_begin_drag(state, id, pointer) {
        return;
    }
    state.selected_id = Some(id.to_owned());
    state.active_gesture = Some(ActiveGesture {
        widget_id: id.to_owned(),
        kind,
        start_pointer: pointer,
        pre_drag_config: state.draft_config.clone(),
        pre_drag_replaced_ids: state.replaced_ids.clone(),
        undo_pushed: false,
        saved_redo_stack: Vec::new(),
    });
    state.snap_guides.clear();
}

fn update_drag(
    state: &mut PlacementEditorState,
    pointer: [f32; 2],
    alt_held: bool,
    effects: &mut Vec<PlacementEditorEffect>,
) {
    if !is_finite_pair(pointer) {
        return;
    }
    let Some(gesture) = state.active_gesture.clone() else {
        return;
    };
    let dx = pointer[0] - gesture.start_pointer[0];
    let dy = pointer[1] - gesture.start_pointer[1];
    if dx.abs() < f32::EPSILON && dy.abs() < f32::EPSILON {
        return;
    }
    ensure_drag_undo_pushed(state);
    let drag = DragUpdate {
        id: &gesture.widget_id,
        delta: (dx, dy),
        alt_held,
    };
    match gesture.kind {
        DragGestureKind::Move { start_offset } => apply_move_drag(state, drag, start_offset),
        DragGestureKind::Resize {
            start_size,
            min_size,
        } => apply_resize_drag(state, drag, start_size, min_size),
    }
    effects.push(PlacementEditorEffect::RecomputeLayout);
}

fn ensure_drag_undo_pushed(state: &mut PlacementEditorState) {
    if let Some(active) = state.active_gesture.as_mut()
        && !active.undo_pushed
    {
        let snapshot = DraftSnapshot {
            config: active.pre_drag_config.clone(),
            replaced_ids: active.pre_drag_replaced_ids.clone(),
        };
        active.undo_pushed = true;
        active.saved_redo_stack = std::mem::take(&mut state.redo_stack);
        state.undo_stack.push(snapshot);
    }
}

struct DragUpdate<'a> {
    id: &'a str,
    delta: (f32, f32),
    alt_held: bool,
}

fn apply_move_drag(state: &mut PlacementEditorState, drag: DragUpdate<'_>, start_offset: [f32; 2]) {
    let raw_offset = [
        start_offset[0] + drag.delta.0,
        start_offset[1] + drag.delta.1,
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
    let (ax, ay) = anchor.fractions();
    let base_x = output.usable_rect.x + ax * (output.usable_rect.width - widget.size[0]);
    let base_y = output.usable_rect.y + ay * (output.usable_rect.height - widget.size[1]);
    // Snap from the unclamped candidate so saved offsets preserve out-of-bounds intent.
    let candidate = Rect::new(
        base_x + raw_offset[0],
        base_y + raw_offset[1],
        widget.size[0],
        widget.size[1],
    );
    let neighbors = state.neighbor_rects(drag.id, &output.identity);
    let snapped = snap_widget_rect(candidate, output.usable_rect, &neighbors, drag.alt_held);
    if let Some(w) = state.draft_widget_mut(drag.id) {
        w.offset = [snapped.x - base_x, snapped.y - base_y];
    }
    state.snap_guides = snapped.guides;
}

fn apply_resize_drag(
    state: &mut PlacementEditorState,
    drag: DragUpdate<'_>,
    start_size: [f32; 2],
    min_size: [f32; 2],
) {
    let min_w = if min_size[0].is_finite() {
        min_size[0].max(1.0)
    } else {
        1.0
    };
    let min_h = if min_size[1].is_finite() {
        min_size[1].max(1.0)
    } else {
        1.0
    };
    let mut nw = (start_size[0] + drag.delta.0).max(min_w);
    let mut nh = (start_size[1] + drag.delta.1).max(min_h);
    let mut guides = Vec::new();
    if let Some((snapped_w, snapped_h)) =
        try_snap_resize(state, &drag, ((nw, nh), (min_w, min_h)), &mut guides)
    {
        nw = snapped_w;
        nh = snapped_h;
    }
    if let Some(w) = state.draft_widget_mut(drag.id) {
        w.size = [nw, nh];
    }
    state.snap_guides = guides;
}

fn try_snap_resize(
    state: &PlacementEditorState,
    drag: &DragUpdate<'_>,
    (size, min_size): ((f32, f32), (f32, f32)),
    guides: &mut Vec<SnapGuide>,
) -> Option<(f32, f32)> {
    if drag.alt_held {
        return None;
    }
    let w = state
        .draft_config
        .widgets
        .iter()
        .find(|w| w.id == drag.id)?;
    let output = resolve_widget_output(state, w)?;
    let origin = candidate_rect_on_output(w, output);
    let neighbors = state.neighbor_rects(drag.id, &output.identity);
    let (x_targets, y_targets) = collect_edge_targets(output.usable_rect, &neighbors);
    let nw = snap_resize_edge(
        ResizeSnapSpec {
            origin: origin.x,
            size: size.0,
            min_size: min_size.0,
            axis: SnapAxis::Vertical,
        },
        &x_targets,
        guides,
    );
    let nh = snap_resize_edge(
        ResizeSnapSpec {
            origin: origin.y,
            size: size.1,
            min_size: min_size.1,
            axis: SnapAxis::Horizontal,
        },
        &y_targets,
        guides,
    );
    Some((nw, nh))
}

struct ResizeSnapSpec {
    origin: f32,
    size: f32,
    min_size: f32,
    axis: SnapAxis,
}

fn collect_edge_targets(usable: Rect, neighbors: &[Rect]) -> (Vec<f32>, Vec<f32>) {
    let mut xs = vec![
        usable.x,
        usable.x + usable.width * 0.5,
        usable.x + usable.width,
    ];
    let mut ys = vec![
        usable.y,
        usable.y + usable.height * 0.5,
        usable.y + usable.height,
    ];
    for n in neighbors {
        xs.extend([n.x, n.x + n.width * 0.5, n.x + n.width]);
        ys.extend([n.y, n.y + n.height * 0.5, n.y + n.height]);
    }
    (xs, ys)
}

fn snap_resize_edge(spec: ResizeSnapSpec, targets: &[f32], guides: &mut Vec<SnapGuide>) -> f32 {
    let edge = spec.origin + spec.size;
    let best = targets
        .iter()
        .copied()
        .map(|t| (t, (t - edge).abs()))
        .filter(|&(t, dist)| dist <= SNAP_THRESHOLD_PX && t - spec.origin >= spec.min_size)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((target, _)) = best {
        guides.push(SnapGuide {
            axis: spec.axis,
            position: target,
        });
        target - spec.origin
    } else {
        spec.size
    }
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

fn step_history(
    state: &mut PlacementEditorState,
    effects: &mut Vec<PlacementEditorEffect>,
    redo: bool,
) {
    if !state.editing {
        return;
    }
    state.active_gesture = None;
    state.snap_guides.clear();
    let target = if redo {
        state.redo_stack.pop()
    } else {
        state.undo_stack.pop()
    };
    if let Some(target) = target {
        let current = state.restore_snapshot(target);
        if redo {
            state.undo_stack.push(current);
        } else {
            state.redo_stack.push(current);
        }
        state.validate_selection();
        effects.push(PlacementEditorEffect::RecomputeLayout);
    }
}

fn apply_undo(state: &mut PlacementEditorState, effects: &mut Vec<PlacementEditorEffect>) {
    step_history(state, effects, false);
}

fn apply_redo(state: &mut PlacementEditorState, effects: &mut Vec<PlacementEditorEffect>) {
    step_history(state, effects, true);
}

fn handle_escape(state: &mut PlacementEditorState, effects: &mut Vec<PlacementEditorEffect>) {
    if let Some(gesture) = state.active_gesture.take() {
        state.snap_guides.clear();
        state.draft_config = gesture.pre_drag_config;
        state.replaced_ids = gesture.pre_drag_replaced_ids;
        if gesture.undo_pushed {
            state.undo_stack.pop();
            state.redo_stack = gesture.saved_redo_stack;
        }
        state.validate_selection();
        effects.push(PlacementEditorEffect::RecomputeLayout);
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
    state.replaced_ids.clear();
    state.last_error = None;
    state.validate_selection();
    effects.push(PlacementEditorEffect::RestoreLiveArrangement);
    effects.push(PlacementEditorEffect::EditorClosed { committed: false });
}

fn handle_external_change(
    state: &mut PlacementEditorState,
    disk_digest: String,
    external_config: DesktopWidgetsConfig,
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
    state.replaced_ids.clear();
    state.active_gesture = None;
    state.snap_guides.clear();
    state.last_error = None;
    state.validate_selection();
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
