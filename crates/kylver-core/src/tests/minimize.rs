// SPDX-License-Identifier: MIT

use super::*;

fn set_minimized(state: &mut CompositorState, id: WindowId, minimized: bool) -> Vec<Effect> {
    reduce(state, Action::SetMinimized { id, minimized })
}

#[test]
fn minimizing_deactivates_without_stash_effects() {
    let (mut state, [second]) = desktop(Size::new(1280, 720));
    let effects = set_minimized(&mut state, second, true);
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::EvaluateWindowStashSuspend { .. }))
    );
    assert!(effects.iter().any(|e| matches!(
        e,
        Effect::ConfigureWindow {
            activated: false,
            suspended: false,
            ..
        }
    )));
    assert!(!state.is_window_visible(second));
}

#[test]
fn minimized_windows_leave_layout_but_count_towards_workspace_occupancy() {
    let (mut state, [first, second]) = desktop(Size::new(1280, 720));
    let _ = set_minimized(&mut state, second, true);
    assert_eq!(state.focused_window(), Some(first));
    assert_eq!(state.window_order(), &[first]);
    assert_eq!(state.layout_input().windows.len(), 1);
    let summaries = state.workspace_summaries_for_output(OutputId::DEFAULT, 1);
    assert_eq!(summaries[0].window_count, 2);
}

#[test]
fn repeated_minimize_keeps_order_and_removal_prunes_it() {
    let (mut state, [first, second]) = desktop(Size::new(1280, 720));
    let _ = set_minimized(&mut state, second, true);
    let _ = set_minimized(&mut state, first, true);
    let _ = set_minimized(&mut state, second, true);
    assert_eq!(state.minimized_window_order(), &[second, first]);
    let _ = reduce(&mut state, Action::FocusNext);
    assert_eq!(state.focused_window(), None);
    assert!(state.windows_back_to_front().is_empty());
    assert_eq!(state.window_at(400.0, 300.0), None);
    let _ = reduce(&mut state, Action::WindowRemoved { id: second });
    assert_eq!(state.minimized_window_order(), &[first]);
}

#[test]
fn focus_restores_modal_group_and_preserves_floating_geometry() {
    let (mut state, [parent, child]) = desktop(Size::new(1280, 720));
    let rect = Rect::new(120.0, 140.0, 300.0, 210.0);
    let _ = reduce(&mut state, Action::SetFloatingRect { id: child, rect });
    state.set_modal_parent(child, Some(parent));
    let _ = set_minimized(&mut state, child, true);
    assert_eq!(state.minimized_window_order(), &[parent, child]);
    let _ = reduce(&mut state, Action::StashWindow(parent));
    assert!(state.stashed_window_order().is_empty());
    let _ = reduce(&mut state, Action::FocusWindow { id: parent });
    assert_eq!(state.focused_window(), Some(child));
    let restored = state.window(child).expect("child");
    assert_eq!(restored.floating_rect, Some(rect));
    assert!(state.minimized_window_order().is_empty());
    assert_eq!(state.window_order(), &[parent, child]);
}

#[test]
fn overview_restores_in_place_but_focus_cannot_switch_workspaces() {
    let (mut state, [id]) = desktop(Size::new(1280, 720));
    let _ = set_minimized(&mut state, id, true);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::FocusWindow { id });
    assert_eq!(state.minimized_window_order(), &[id]);
    let _ = select_in_overview(&mut state, id, CloseOverviewMode::Cancel);
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.minimized_window_order(), &[id]);
    let _ = select_in_overview(&mut state, id, CloseOverviewMode::Confirm);
    assert_eq!(state.active_workspace(), 1);
    assert_eq!(state.focused_window(), Some(id));
    assert!(state.is_window_visible(id));
}

#[test]
fn hotplug_migrates_minimized_windows_and_blocks_restore_in_limbo() {
    let (mut state, [id]) = desktop(Size::new(1280, 720));
    let _ = set_minimized(&mut state, id, true);
    let out = make_output(2, "DP-2", Rect::new(1280.0, 0.0, 1280.0, 720.0), 1);
    let _ = reduce(&mut state, Action::OutputAdded(out.clone()));
    let _ = reduce(
        &mut state,
        Action::OutputRemoved {
            id: OutputId::DEFAULT,
        },
    );
    assert_eq!(state.output_for_window(id), Some(out.id));
    assert!(state.window_order().is_empty());
    let _ = reduce(&mut state, Action::OutputRemoved { id: out.id });
    assert!(state.is_zero_output_limbo());
    let _ = set_minimized(&mut state, id, false);
    let _ = reduce(&mut state, Action::FocusWindow { id });
    assert_eq!(state.minimized_window_order(), &[id]);
    let _ = reduce(&mut state, Action::OutputAdded(out));
    let _ = set_minimized(&mut state, id, false);
    assert_eq!(state.focused_window(), Some(id));
    assert!(state.is_window_visible(id));
}

#[test]
fn explicit_restore_on_inactive_workspace_rejoins_layout_without_stealing_focus() {
    let (mut state, [id]) = desktop(Size::new(1280, 720));
    let mut layout = MockStatefulLayout::default();
    let key = state.focused_workspace_key();
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let [active] = add_windows(&mut state);
    for minimized in [true, true, false, false] {
        let _ = reduce_with_layout(
            &mut state,
            Action::SetMinimized { id, minimized },
            Some(&mut layout),
        );
        assert_eq!(state.focused_window(), Some(active));
    }
    let changes: Vec<_> = layout
        .events
        .iter()
        .filter_map(|(ws, event)| match event {
            LayoutEvent::WindowRemoved { id } => Some((*ws, *id, false)),
            LayoutEvent::WindowAdded { id, .. } => Some((*ws, *id, true)),
            _ => None,
        })
        .collect();
    assert_eq!(
        changes,
        [(key.engine_id(), id, false), (key.engine_id(), id, true)]
    );
    assert_eq!(state.workspace_window_order_for_key(key), &[id]);
    assert!(!state.is_window_visible(id));
}

#[test]
fn overview_pull_restores_the_whole_minimized_modal_group() {
    let (mut state, [parent, child]) = desktop(Size::new(1280, 720));
    state.set_modal_parent(child, Some(parent));
    let _ = set_minimized(&mut state, parent, true);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = select_in_overview(&mut state, parent, CloseOverviewMode::PullToCurrent);
    assert_eq!(state.active_workspace(), 2);
    assert!(
        [parent, child]
            .into_iter()
            .all(|id| state.is_window_visible(id))
    );
    assert_eq!(state.focused_window(), Some(child));
}
