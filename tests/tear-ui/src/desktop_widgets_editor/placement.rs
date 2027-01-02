// SPDX-License-Identifier: MIT

use kylver_core::Rect;
use kylver_shell_core::desktop_widgets::{
    ConfigAnchor, DesktopWidgetPlacement, DesktopWidgetsConfig, DragGestureKind,
    MAX_WIDGETS_PER_OUTPUT, MAX_WIDGETS_SESSION_WIDE, ParkReason, PlacementEditorAction,
    PlacementEditorEffect, PlacementEditorState, candidate_rect_on_output, reduce_placement_editor,
    resolve_layout,
};

use super::{
    CheckResult, DesktopWidgetsEditorAction, DesktopWidgetsEditorApp, default_outputs, ensure,
    make_output, make_widget,
};

pub(super) fn apply(
    app: &mut DesktopWidgetsEditorApp,
    action: DesktopWidgetsEditorAction,
) -> CheckResult {
    use DesktopWidgetsEditorAction::*;
    match action {
        PlacementAnchorsAndClamping => check_anchors_and_clamping(),
        PlacementOrderAndCaps => check_order_and_caps(),
        PlacementAddDuplicateRemoveReset => check_add_duplicate_remove_reset(),
        PlacementMoveResizeSnapAlt => check_move_resize_snap_alt(),
        PlacementNudgeAndZOrder => check_nudge_and_z_order(),
        PlacementNonFiniteGuards => check_non_finite_guards(),
        PlacementUndoRedoNoopDrag => check_undo_redo_noop_drag(),
        PlacementEscapePreservesRedo => check_escape_preserves_redo(),
        PlacementCancelPreservesLive => check_cancel_preserves_live(),
        PlacementReplaceRevokeOnlyOnSave => check_replace_revoke_only_on_save(),
        PlacementReplaceUndoClearsPendingRevoke => check_replace_undo_clears_pending_revoke(),
        PlacementOutputDisconnectMirrorWorkspace => check_output_disconnect_mirror_workspace(),
        other => apply_step(app, other),
    }
}

pub(super) fn check_editor_invariants(state: &PlacementEditorState) -> CheckResult {
    for w in &state.draft_config.widgets {
        ensure(
            w.offset[0].is_finite() && w.offset[1].is_finite(),
            "editor-finite-offset",
            format!("widget '{}' has non-finite offset {:?}", w.id, w.offset),
        )?;
        ensure(
            w.size[0].is_finite() && w.size[1].is_finite() && w.size[0] > 0.0 && w.size[1] > 0.0,
            "editor-positive-size",
            format!("widget '{}' has invalid size {:?}", w.id, w.size),
        )?;
        ensure(
            w.opacity.is_finite() && (0.0..=1.0).contains(&w.opacity),
            "editor-unit-opacity",
            format!("widget '{}' has invalid opacity {}", w.id, w.opacity),
        )?;
    }
    Ok(())
}

fn reduce(
    state: PlacementEditorState,
    action: PlacementEditorAction,
) -> (PlacementEditorState, Vec<PlacementEditorEffect>) {
    reduce_placement_editor(state, action)
}

fn editor_with_widgets(widgets: Vec<DesktopWidgetPlacement>) -> PlacementEditorState {
    let cfg = DesktopWidgetsConfig {
        enabled: true,
        widgets,
        ..DesktopWidgetsConfig::default()
    };
    let mut state = PlacementEditorState::new(cfg, "d0".to_owned());
    state.outputs = default_outputs();
    reduce(state, PlacementEditorAction::EnterEditor).0
}

fn apply_step(
    app: &mut DesktopWidgetsEditorApp,
    action: DesktopWidgetsEditorAction,
) -> CheckResult {
    use DesktopWidgetsEditorAction::*;
    let prev = std::mem::take(&mut app.editor);
    match action {
        PlacementStepEnter => {
            app.pre_gesture_redo_snapshot = None;
            app.editor = reduce(prev, PlacementEditorAction::EnterEditor).0;
        }
        PlacementStepOffset { dx, dy, shift } => {
            app.editor = reduce(
                prev,
                PlacementEditorAction::Nudge {
                    id: "desk-a".to_owned(),
                    dx,
                    dy,
                    shift,
                },
            )
            .0;
        }
        PlacementStepUndo => app.editor = reduce(prev, PlacementEditorAction::Undo).0,
        PlacementStepRedo => app.editor = reduce(prev, PlacementEditorAction::Redo).0,
        PlacementStepDragMove {
            delta_x,
            delta_y,
            alt,
        } => apply_step_drag(app, prev, (delta_x, delta_y), alt),
        PlacementStepEscape => apply_step_escape(app, prev)?,
        PlacementStepCancel => {
            app.pre_gesture_redo_snapshot = None;
            let live_before = prev.live_config.clone();
            let (next, effects) = reduce(prev, PlacementEditorAction::Cancel);
            app.editor = next;
            ensure(
                app.editor.live_config == live_before && app.editor.draft_config == live_before,
                "step-cancel-restores-live",
                "Cancel did not preserve live config intact",
            )?;
            ensure(
                !effects
                    .iter()
                    .any(|e| matches!(e, PlacementEditorEffect::RemoveGrantsForPlacement { .. })),
                "step-cancel-preserves-grants",
                "Cancel emitted RemoveGrantsForPlacement",
            )?;
        }
        PlacementStepDone => {
            app.pre_gesture_redo_snapshot = None;
            app.editor = reduce(prev, PlacementEditorAction::Done).0;
        }
        _ => app.editor = prev,
    }
    Ok(())
}

fn apply_step_drag(
    app: &mut DesktopWidgetsEditorApp,
    prev: PlacementEditorState,
    (delta_x, delta_y): (i32, i32),
    alt: bool,
) {
    let start_offset = prev
        .draft_config
        .widgets
        .first()
        .map_or([0.0, 0.0], |w| w.offset);
    let state = if prev.active_gesture.is_none() {
        app.pre_gesture_redo_snapshot = Some(prev.redo_stack.clone());
        reduce(
            prev,
            PlacementEditorAction::BeginDrag {
                id: "desk-a".to_owned(),
                kind: DragGestureKind::Move { start_offset },
                pointer: [100.0, 100.0],
            },
        )
        .0
    } else {
        prev
    };
    app.editor = reduce(
        state,
        PlacementEditorAction::UpdateDrag {
            pointer: [100.0 + delta_x as f32, 100.0 + delta_y as f32],
            alt_held: alt,
        },
    )
    .0;
}

fn apply_step_escape(app: &mut DesktopWidgetsEditorApp, prev: PlacementEditorState) -> CheckResult {
    let had_gesture = prev.active_gesture.is_some();
    let pre_redo = app.pre_gesture_redo_snapshot.take();
    app.editor = reduce(prev, PlacementEditorAction::Escape).0;
    if had_gesture && let Some(expected_redo) = pre_redo {
        ensure(
            app.editor.redo_stack == expected_redo,
            "escape-preserves-redo-stack",
            format!(
                "Escape during gesture mutated redo_stack: expected len {}, got {}",
                expected_redo.len(),
                app.editor.redo_stack.len()
            ),
        )?;
    }
    Ok(())
}

fn check_anchors_and_clamping() -> CheckResult {
    let usable = Rect::new(10.0, 20.0, 1000.0, 600.0);
    let output = make_output("DP-1", true, None, usable);
    let cases = [
        (ConfigAnchor::TopLeft, 10.0, 20.0),
        (ConfigAnchor::TopCenter, 410.0, 20.0),
        (ConfigAnchor::TopRight, 810.0, 20.0),
        (ConfigAnchor::CenterLeft, 10.0, 260.0),
        (ConfigAnchor::Center, 410.0, 260.0),
        (ConfigAnchor::CenterRight, 810.0, 260.0),
        (ConfigAnchor::BottomLeft, 10.0, 500.0),
        (ConfigAnchor::BottomCenter, 410.0, 500.0),
        (ConfigAnchor::BottomRight, 810.0, 500.0),
    ];
    for (anchor, ex, ey) in cases {
        let mut w = make_widget("a", "local.tide", "DP-1");
        w.anchor = anchor;
        w.offset = [0.0, 0.0];
        let rect = candidate_rect_on_output(&w, &output);
        ensure(
            (rect.x - ex).abs() < 0.01 && (rect.y - ey).abs() < 0.01,
            "anchor-origin",
            format!(
                "{anchor:?}: expected ({ex}, {ey}), got ({}, {})",
                rect.x, rect.y
            ),
        )?;
    }

    let mut off = make_widget("oob", "local.tide", "DP-1");
    off.offset = [5000.0, -500.0];
    let cfg = DesktopWidgetsConfig {
        enabled: true,
        widgets: vec![off.clone()],
        ..DesktopWidgetsConfig::default()
    };
    let summary = resolve_layout(&cfg, &[output], 16, 32);
    let clamped = summary.active[0].rect;
    ensure(
        (clamped.x - 810.0).abs() < 0.01 && (clamped.y - 20.0).abs() < 0.01,
        "clamp-usable-rect",
        format!(
            "expected clamped (810, 20), got ({}, {})",
            clamped.x, clamped.y
        ),
    )?;
    ensure(
        cfg.widgets[0].offset == [5000.0, -500.0],
        "clamp-preserves-saved-offset",
        "clamping mutated saved offset",
    )
}

fn check_order_and_caps() -> CheckResult {
    let outputs = default_outputs();
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        ..DesktopWidgetsConfig::default()
    };
    for i in 0..20 {
        let mut w = make_widget(&format!("dp-{i:02}"), "local.tide", "DP-1");
        w.z = if i % 2 == 0 { 10 } else { 5 };
        cfg.widgets.push(w);
    }
    for i in 0..20 {
        let mut w = make_widget(&format!("hd-{i:02}"), "local.tide", "HDMI-1");
        w.z = 20;
        cfg.widgets.push(w);
    }
    let summary = resolve_layout(
        &cfg,
        &outputs,
        MAX_WIDGETS_PER_OUTPUT,
        MAX_WIDGETS_SESSION_WIDE,
    );
    let dp_count = summary
        .active
        .iter()
        .filter(|p| p.output_identity == "DP-1")
        .count();
    ensure(
        dp_count == MAX_WIDGETS_PER_OUTPUT,
        "cap-per-output",
        format!("expected {MAX_WIDGETS_PER_OUTPUT} on DP-1, got {dp_count}"),
    )?;
    ensure(
        summary.active.len() == MAX_WIDGETS_SESSION_WIDE,
        "cap-session-wide",
        format!(
            "expected {MAX_WIDGETS_SESSION_WIDE} active session-wide, got {}",
            summary.active.len()
        ),
    )?;
    ensure(
        summary
            .parked
            .iter()
            .any(|p| matches!(p.reason, ParkReason::PerOutputCapExceeded { .. })),
        "cap-per-output-park-reason",
        "missing PerOutputCapExceeded park reason",
    )?;
    ensure(
        summary
            .parked
            .iter()
            .any(|p| matches!(p.reason, ParkReason::SessionCapExceeded { .. })),
        "cap-session-park-reason",
        "missing SessionCapExceeded park reason",
    )?;
    for pair in summary.active.windows(2) {
        let ord = pair[0]
            .z
            .cmp(&pair[1].z)
            .then_with(|| pair[0].id.cmp(&pair[1].id));
        ensure(
            ord.is_le(),
            "order-z-then-id",
            format!("out of order: {:?} before {:?}", pair[0], pair[1]),
        )?;
    }
    Ok(())
}

fn check_add_duplicate_remove_reset() -> CheckResult {
    let state = editor_with_widgets(Vec::new());
    let (state, _) = reduce(
        state,
        PlacementEditorAction::AddWidget(make_widget("w1", "local.tide", "DP-1")),
    );
    let (state, dup_err) = reduce(
        state,
        PlacementEditorAction::AddWidget(make_widget("w1", "local.tide", "DP-1")),
    );
    ensure(
        state.last_error.is_some() && dup_err.is_empty() && state.draft_config.widgets.len() == 1,
        "reject-duplicate-add",
        "duplicate widget id was accepted",
    )?;
    let (state, dup_id) = duplicate_and_verify(state)?;
    let state = reset_and_verify(state)?;
    let (state, rm_effects) = reduce(state, PlacementEditorAction::RemoveWidget { id: dup_id });
    ensure(
        state.draft_config.widgets.len() == 1,
        "remove-widget",
        "remove did not drop widget",
    )?;
    ensure(
        !rm_effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::RemoveGrantsForPlacement { .. })),
        "remove-defers-grant-teardown",
        "RemoveWidget revoked grants before SaveSucceeded",
    )
}

fn duplicate_and_verify(
    state: PlacementEditorState,
) -> Result<(PlacementEditorState, String), (String, String)> {
    let (state, dup_effects) = reduce(
        state,
        PlacementEditorAction::DuplicateWidget {
            source_id: "w1".to_owned(),
        },
    );
    ensure(
        state.draft_config.widgets.len() == 2 && state.draft_config.widgets[1].id != "w1",
        "duplicate-fresh-id",
        "duplicate did not assign a fresh id",
    )?;
    let dup_id = state.draft_config.widgets[1].id.clone();
    ensure(
        dup_effects.iter().any(|e| matches!(
            e,
            PlacementEditorEffect::ZeroGrantsForPlacement { placement_id } if placement_id == &dup_id
        )),
        "duplicate-zero-grants",
        "duplicate did not emit ZeroGrantsForPlacement",
    )?;
    Ok((state, dup_id))
}

fn reset_and_verify(state: PlacementEditorState) -> Result<PlacementEditorState, (String, String)> {
    let (state, _) = reduce(
        state,
        PlacementEditorAction::SetOpacity {
            id: "w1".to_owned(),
            opacity: 0.4,
        },
    );
    let (state, _) = reduce(
        state,
        PlacementEditorAction::ResetPlacement {
            id: "w1".to_owned(),
            preferred_size: [280.0, 180.0],
        },
    );
    let w1 = &state.draft_config.widgets[0];
    ensure(
        w1.anchor == ConfigAnchor::TopLeft
            && w1.offset == [0.0, 0.0]
            && w1.size == [280.0, 180.0]
            && (w1.opacity - 1.0).abs() < f32::EPSILON,
        "reset-placement",
        format!("unexpected reset placement state: {w1:?}"),
    )?;
    Ok(state)
}

fn run_move_drag(
    state: PlacementEditorState,
    start_offset: [f32; 2],
    end_pointer: [f32; 2],
    alt_held: bool,
) -> PlacementEditorState {
    let (state, _) = reduce(
        state,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Move { start_offset },
            pointer: [10.0, 10.0],
        },
    );
    reduce(
        state,
        PlacementEditorAction::UpdateDrag {
            pointer: end_pointer,
            alt_held,
        },
    )
    .0
}

fn check_move_resize_snap_alt() -> CheckResult {
    let mut a = make_widget("a", "local.tide", "DP-1");
    a.offset = [5.0, 10.0];
    let state = editor_with_widgets(vec![a]);

    let s_snap = run_move_drag(state.clone(), [5.0, 10.0], [11.0, 10.0], false);
    ensure(
        s_snap.draft_config.widgets[0].offset[0].abs() < 0.01 && !s_snap.snap_guides.is_empty(),
        "move-snap-8px",
        format!(
            "expected snapped offset x=0 with guide, got {:?}",
            s_snap.draft_config.widgets[0].offset
        ),
    )?;

    let s_alt = run_move_drag(state.clone(), [5.0, 10.0], [11.0, 10.0], true);
    ensure(
        (s_alt.draft_config.widgets[0].offset[0] - 6.0).abs() < 0.01
            && s_alt.snap_guides.is_empty(),
        "move-alt-bypass-snap",
        format!(
            "expected unsnapped offset x=6 without guides, got {:?}",
            s_alt.draft_config.widgets[0].offset
        ),
    )?;

    let (s_resize, _) = reduce(
        state,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Resize {
                start_size: [200.0, 120.0],
                min_size: [150.0, 100.0],
            },
            pointer: [200.0, 120.0],
        },
    );
    let (s_resize, _) = reduce(
        s_resize,
        PlacementEditorAction::UpdateDrag {
            pointer: [50.0, 50.0],
            alt_held: false,
        },
    );
    ensure(
        s_resize.draft_config.widgets[0].size == [150.0, 100.0],
        "resize-min-size-clamp",
        format!(
            "expected min_size [150, 100], got {:?}",
            s_resize.draft_config.widgets[0].size
        ),
    )
}

fn check_nudge_and_z_order() -> CheckResult {
    let state = editor_with_widgets(vec![make_widget("a", "local.tide", "DP-1")]);
    let (state, _) = reduce(
        state,
        PlacementEditorAction::Nudge {
            id: "a".to_owned(),
            dx: 1,
            dy: -1,
            shift: false,
        },
    );
    ensure(
        state.draft_config.widgets[0].offset == [41.0, 39.0],
        "nudge-1px",
        format!(
            "expected [41, 39], got {:?}",
            state.draft_config.widgets[0].offset
        ),
    )?;
    let (state, _) = reduce(
        state,
        PlacementEditorAction::Nudge {
            id: "a".to_owned(),
            dx: 1,
            dy: 2,
            shift: true,
        },
    );
    ensure(
        state.draft_config.widgets[0].offset == [51.0, 59.0],
        "nudge-shift-10px",
        format!(
            "expected [51, 59], got {:?}",
            state.draft_config.widgets[0].offset
        ),
    )?;
    let (state, _) = reduce(
        state,
        PlacementEditorAction::MoveForward { id: "a".to_owned() },
    );
    let (state, _) = reduce(
        state,
        PlacementEditorAction::MoveForward { id: "a".to_owned() },
    );
    let (state, _) = reduce(
        state,
        PlacementEditorAction::MoveBack { id: "a".to_owned() },
    );
    ensure(
        state.draft_config.widgets[0].z == 11,
        "z-order-forward-back",
        format!("expected z=11, got {}", state.draft_config.widgets[0].z),
    )
}

fn check_non_finite_guards() -> CheckResult {
    let base = editor_with_widgets(vec![make_widget("a", "local.tide", "DP-1")]);
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        check_non_finite_fields(&base, bad)?;
        check_non_finite_drag(&base, bad)?;
    }
    Ok(())
}

fn check_non_finite_fields(base: &PlacementEditorState, bad: f32) -> CheckResult {
    let (s1, _) = reduce(
        base.clone(),
        PlacementEditorAction::SetOpacity {
            id: "a".to_owned(),
            opacity: bad,
        },
    );
    ensure(
        s1.last_error.is_some() && s1.undo_stack.is_empty() && s1.draft_config == base.draft_config,
        "reject-non-finite-opacity",
        format!("non-finite opacity {bad} corrupted state or pushed undo"),
    )?;
    let (s2, _) = reduce(
        base.clone(),
        PlacementEditorAction::SetOffset {
            id: "a".to_owned(),
            offset: [bad, 10.0],
        },
    );
    ensure(
        s2.last_error.is_some() && s2.undo_stack.is_empty() && s2.draft_config == base.draft_config,
        "reject-non-finite-offset",
        format!("non-finite offset {bad} corrupted state or pushed undo"),
    )
}

fn check_non_finite_drag(base: &PlacementEditorState, bad: f32) -> CheckResult {
    let (s3, _) = reduce(
        base.clone(),
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Move {
                start_offset: [40.0, 40.0],
            },
            pointer: [bad, 10.0],
        },
    );
    ensure(
        s3.active_gesture.is_none() && s3.undo_stack.is_empty(),
        "reject-non-finite-begin-pointer",
        format!("non-finite begin pointer {bad} started drag"),
    )?;
    let s4 = run_move_drag(base.clone(), [40.0, 40.0], [bad, 20.0], false);
    ensure(
        s4.undo_stack.is_empty() && s4.draft_config == base.draft_config,
        "reject-non-finite-update-pointer",
        format!("non-finite update pointer {bad} mutated draft or pushed undo"),
    )
}

fn check_undo_redo_noop_drag() -> CheckResult {
    let base = editor_with_widgets(vec![make_widget("a", "local.tide", "DP-1")]);
    let (s, _) = reduce(
        base,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Move {
                start_offset: [40.0, 40.0],
            },
            pointer: [100.0, 100.0],
        },
    );
    let (s, _) = reduce(
        s,
        PlacementEditorAction::UpdateDrag {
            pointer: [100.0, 100.0],
            alt_held: false,
        },
    );
    let (s, _) = reduce(s, PlacementEditorAction::EndDrag);
    ensure(
        s.undo_stack.is_empty() && s.redo_stack.is_empty(),
        "noop-drag-pushes-nothing",
        format!(
            "no-op drag pushed undo={} redo={}",
            s.undo_stack.len(),
            s.redo_stack.len()
        ),
    )
}

fn check_escape_preserves_redo() -> CheckResult {
    let base = editor_with_widgets(vec![make_widget("a", "local.tide", "DP-1")]);
    let (s, _) = reduce(
        base,
        PlacementEditorAction::SetOffset {
            id: "a".to_owned(),
            offset: [120.0, 40.0],
        },
    );
    let (s, _) = reduce(s, PlacementEditorAction::Undo);
    ensure(
        s.redo_stack.len() == 1,
        "escape-redo-precondition",
        "expected redo_stack len 1 after Undo",
    )?;
    let expected_redo = s.redo_stack.clone();
    let (s, _) = reduce(
        s,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Move {
                start_offset: [40.0, 40.0],
            },
            pointer: [50.0, 50.0],
        },
    );
    let (s, _) = reduce(
        s,
        PlacementEditorAction::UpdateDrag {
            pointer: [90.0, 50.0],
            alt_held: true,
        },
    );
    let (s, _) = reduce(s, PlacementEditorAction::Escape);
    ensure(
        s.draft_config.widgets[0].offset == [40.0, 40.0],
        "escape-restores-pre-gesture",
        format!(
            "expected restored offset [40, 40], got {:?}",
            s.draft_config.widgets[0].offset
        ),
    )?;
    ensure(
        s.redo_stack == expected_redo,
        "escape-preserves-redo-stack",
        format!(
            "Escape during drag cleared redo_stack: expected len {}, got {}",
            expected_redo.len(),
            s.redo_stack.len()
        ),
    )
}

fn check_cancel_preserves_live() -> CheckResult {
    let base = editor_with_widgets(vec![make_widget("a", "local.tide", "DP-1")]);
    let live = base.live_config.clone();
    let (s, _) = reduce(
        base,
        PlacementEditorAction::RemoveWidget { id: "a".to_owned() },
    );
    let (s, effects) = reduce(s, PlacementEditorAction::Cancel);
    ensure(
        !s.editing && s.live_config == live && s.draft_config == live,
        "cancel-restores-live",
        "Cancel failed to restore live arrangement",
    )?;
    ensure(
        effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::RestoreLiveArrangement))
            && !effects
                .iter()
                .any(|e| matches!(e, PlacementEditorEffect::RemoveGrantsForPlacement { .. })),
        "cancel-no-grant-revoke",
        "Cancel did not restore live cleanly without revoking grants",
    )
}

fn check_replace_revoke_only_on_save() -> CheckResult {
    let base = editor_with_widgets(vec![make_widget("a", "local.tide", "DP-1")]);
    let mut replacement = make_widget("a", "local.tide", "DP-1");
    replacement.opacity = 0.5;
    let (s, rep_effects) = reduce(base, PlacementEditorAction::ReplaceWidget(replacement));
    ensure(
        !rep_effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::RemoveGrantsForPlacement { .. })),
        "replace-defers-revoke",
        "ReplaceWidget revoked grants before SaveSucceeded",
    )?;
    let (_, cancel_effects) = reduce(s.clone(), PlacementEditorAction::Cancel);
    ensure(
        !cancel_effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::RemoveGrantsForPlacement { .. })),
        "replace-cancel-no-revoke",
        "Cancel after ReplaceWidget revoked grants",
    )?;
    let (_, save_effects) = reduce(
        s,
        PlacementEditorAction::SaveSucceeded {
            saved_digest: "d1".to_owned(),
        },
    );
    ensure(
        save_effects.iter().any(|e| matches!(
            e,
            PlacementEditorEffect::RemoveGrantsForPlacement { placement_id } if placement_id == "a"
        )),
        "replace-save-revokes-grants",
        "SaveSucceeded after same-plugin ReplaceWidget did not revoke old grants",
    )
}

fn check_replace_undo_clears_pending_revoke() -> CheckResult {
    let base = editor_with_widgets(vec![make_widget("a", "local.tide", "DP-1")]);
    let mut replacement = make_widget("a", "local.tide", "DP-1");
    replacement.opacity = 0.5;
    let (s, _) = reduce(base, PlacementEditorAction::ReplaceWidget(replacement));
    let (s, _) = reduce(s, PlacementEditorAction::Undo);
    let (_, save_effects) = reduce(
        s,
        PlacementEditorAction::SaveSucceeded {
            saved_digest: "d1".to_owned(),
        },
    );
    ensure(
        !save_effects
            .iter()
            .any(|e| matches!(e, PlacementEditorEffect::RemoveGrantsForPlacement { .. })),
        "replace-undo-no-stale-revoke",
        "Undo after ReplaceWidget still revoked grants on SaveSucceeded",
    )
}

fn check_output_disconnect_mirror_workspace() -> CheckResult {
    let state = output_lifecycle_fixture();
    verify_initial_parked_reasons(&state)?;
    let (moved, _) = reduce(
        state,
        PlacementEditorAction::MoveToCurrentOutput {
            id: "pin".to_owned(),
            output_identity: "DP-1".to_owned(),
        },
    );
    let moved_layout = resolve_layout(&moved.draft_config, &moved.outputs, 16, 32);
    ensure(
        moved_layout
            .active
            .iter()
            .any(|p| p.id == "pin" && p.output_identity == "DP-1"),
        "move-to-current-output",
        "MoveToCurrentOutput did not activate placement on DP-1",
    )?;
    let (drag, _) = reduce(
        moved,
        PlacementEditorAction::BeginDrag {
            id: "a".to_owned(),
            kind: DragGestureKind::Move {
                start_offset: [245.0, 40.0],
            },
            pointer: [245.0, 40.0],
        },
    );
    let (drag, _) = reduce(
        drag,
        PlacementEditorAction::UpdateDrag {
            pointer: [246.0, 40.0],
            alt_held: false,
        },
    );
    ensure(
        drag.snap_guides.is_empty(),
        "inactive-workspace-excluded-from-snap",
        format!(
            "inactive workspace widget caused snap guides: {:?}",
            drag.snap_guides
        ),
    )
}

fn output_lifecycle_fixture() -> PlacementEditorState {
    let mut pinned = make_widget("pin", "local.tide", "HDMI-2");
    pinned.offset = [123.0, 77.0];
    let mut mirrored = make_widget("mir", "local.tide", "MIRROR-1");
    mirrored.offset = [10.0, 10.0];
    let mut inactive_ws = make_widget("ws2", "local.tide", "DP-1");
    inactive_ws.workspace = "2".to_owned();
    inactive_ws.offset = [250.0, 40.0];
    let mut active_a = make_widget("a", "local.tide", "DP-1");
    active_a.offset = [245.0, 40.0];
    editor_with_widgets(vec![pinned, mirrored, inactive_ws, active_a])
}

fn verify_initial_parked_reasons(state: &PlacementEditorState) -> CheckResult {
    let layout = resolve_layout(&state.draft_config, &state.outputs, 16, 32);
    ensure(
        layout
            .parked
            .iter()
            .any(|p| p.id == "pin" && matches!(p.reason, ParkReason::OutputDisconnected { .. })),
        "missing-output-parks",
        "missing pinned output did not park placement",
    )?;
    ensure(
        state.draft_config.widgets[0].offset == [123.0, 77.0],
        "missing-output-preserves-geometry",
        "parking modified saved geometry",
    )?;
    ensure(
        layout.parked.iter().any(|p| {
            p.id == "mir"
                && matches!(&p.reason, ParkReason::MirroredDisplay { source_output } if source_output == "DP-1")
        }),
        "mirror-dedup-source",
        "mirrored output placement was not parked",
    )?;
    ensure(
        layout
            .parked
            .iter()
            .any(|p| p.id == "ws2" && matches!(p.reason, ParkReason::InactiveWorkspace { .. })),
        "inactive-workspace-parked",
        "inactive workspace placement was not parked",
    )
}
