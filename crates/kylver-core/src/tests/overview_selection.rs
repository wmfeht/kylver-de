// SPDX-License-Identifier: MIT

use super::*;

fn tiled_workspace(layout_id: &str) -> (CompositorState, [WindowId; 3]) {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![
                DEFAULT_LAYOUT_ID.to_owned(),
                DWINDLE_LAYOUT_ID.to_owned(),
                "kylver.scroll".to_owned(),
                FLOATING_LAYOUT_ID.to_owned(),
            ],
            default_layout: layout_id.to_owned(),
        },
    );
    let windows @ [w1, _, _] = add_windows(&mut state);
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    assert_eq!(state.active_workspace_window_order(), windows);
    (state, windows)
}

#[test]
fn confirm_focuses_in_place_but_pull_promotes_and_shifts_other_tiles() {
    for layout_id in [DEFAULT_LAYOUT_ID, DWINDLE_LAYOUT_ID] {
        let (mut state, [w1, w2, w3]) = tiled_workspace(layout_id);
        let initial_primary_rect = state.window(w1).expect("w1").desired_pose.rect;
        let initial_w2_rect = state.window(w2).expect("w2").desired_pose.rect;
        let initial_w3_rect = state.window(w3).expect("w3").desired_pose.rect;
        assert_ne!(initial_primary_rect, initial_w3_rect);

        // Overview v2: Confirm (Enter) focuses w3 IN PLACE without rearranging slot 0.
        let _ = select_in_overview(&mut state, w3, CloseOverviewMode::Confirm);
        assert!(!state.is_overview_active());
        assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w1, w2, w3],
            "{layout_id}: Confirm must focus w3 in place without promoting slot 0"
        );

        // PullToCurrent (Shift+Enter) inserts w3 at tiled[0], shifting old slot 0 (w1) -> slot 1
        // and preserving relative order of remaining tiled windows (w2 -> slot 2).
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
        let pull_fx = select_in_overview(&mut state, w3, CloseOverviewMode::PullToCurrent);
        assert!(!state.is_overview_active());
        assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w1, w2],
            "{layout_id}: PullToCurrent on w3 must insert it at tiled[0] shifting w1 -> slot 1"
        );
        let slots = [w3, w1, w2].map(|id| state.window(id).expect("tile").desired_pose.rect);
        assert_eq!(
            slots,
            [initial_primary_rect, initial_w2_rect, initial_w3_rect],
            "{layout_id}"
        );
        assert!(
            pull_fx.iter().any(|e| matches!(
                e,
                Effect::ConfigureWindow {
                    id,
                    activated: true,
                    ..
                } if *id == w3
            )),
            "{layout_id}: promoted w3 must receive ConfigureWindow"
        );
    }
}

#[test]
fn pulling_primary_or_cancelling_preserves_promoted_order_without_configures() {
    for layout_id in [DEFAULT_LAYOUT_ID, DWINDLE_LAYOUT_ID] {
        let (mut state, [w1, w2, w3]) = tiled_workspace(layout_id);
        let _ = select_in_overview(&mut state, w3, CloseOverviewMode::PullToCurrent);
        let noop_fx = select_in_overview(&mut state, w3, CloseOverviewMode::PullToCurrent);
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w1, w2],
            "{layout_id}: pulling already-primary window must not change order"
        );
        assert_no_configure(&noop_fx);
        let cancel_fx = select_in_overview(&mut state, w1, CloseOverviewMode::Cancel);
        assert_eq!(state.focused_window(), Some(w3), "{layout_id}");
        assert_eq!(
            state.active_workspace_window_order(),
            vec![w3, w1, w2],
            "{layout_id}: cancelled overview must not reorder windows"
        );
        assert_no_configure(&cancel_fx);
    }
}

#[test]
fn cross_workspace_confirm_preserves_both_workspaces_order() {
    for layout_id in [DEFAULT_LAYOUT_ID, DWINDLE_LAYOUT_ID] {
        let (mut state, [w1, w2, w3]) = tiled_workspace(layout_id);
        let _ = select_in_overview(&mut state, w3, CloseOverviewMode::PullToCurrent);
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let [ws2_a, ws2_b] = add_windows(&mut state);
        let _ = reduce(&mut state, Action::FocusWindow { id: ws2_a });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        let _ = reduce(&mut state, Action::OverviewSelectWindow(ws2_b));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert_eq!(state.active_workspace(), 2, "{layout_id}");
        assert_eq!(state.focused_window(), Some(ws2_b), "{layout_id}");
        let target = state.workspace_window_order(2);
        assert_eq!(target, [ws2_a, ws2_b], "{layout_id}");
        assert_eq!(
            state.workspace_window_order(1),
            vec![w3, w1, w2],
            "{layout_id}: origin workspace 1 order must remain untouched"
        );
    }
}

fn settle(reconciler: &mut SpringReconciler, state: &CompositorState) {
    for _ in 0..240 {
        if !reconciler.reconcile(state, 1.0 / 60.0) {
            break;
        }
    }
}

#[test]
fn pulling_stack_tile_animates_into_primary_slot_and_restores_unit_scale() {
    let (mut state, [w1, w2]) = desktop(Size::new(1280, 720));
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let primary_rect = state.window(w1).expect("w1").desired_pose.rect;
    let stack_rect = state.window(w2).expect("w2").desired_pose.rect;

    let mut reconciler = SpringReconciler::new(SpringConfig::default());
    settle(&mut reconciler, &state);
    let _ = reduce(&mut state, Action::OpenOverview);
    settle(&mut reconciler, &state);
    let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::PullToCurrent,
        },
    );
    assert!(reconciler.reconcile(&state, 1.0 / 60.0));
    settle(&mut reconciler, &state);
    assert!(!reconciler.is_animating());
    for (id, rect) in [(w2, primary_rect), (w1, stack_rect)] {
        let pose = reconciler.visual_pose(id).expect("settled tile");
        assert_eq!(pose.rect, rect);
        assert_eq!(pose.scale, 1.0);
    }
}

fn tiled_order(state: &CompositorState) -> Vec<WindowId> {
    state
        .active_workspace_window_order()
        .into_iter()
        .filter(|id| !state.window(*id).expect("w").floating)
        .collect()
}

#[test]
fn confirming_float_preserves_tiles_while_pull_promotes_within_tiled_layer() {
    for layout_id in [DEFAULT_LAYOUT_ID, DWINDLE_LAYOUT_ID] {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec![DEFAULT_LAYOUT_ID.to_owned(), DWINDLE_LAYOUT_ID.to_owned()],
                default_layout: layout_id.to_owned(),
            },
        );
        let [f1, w1, w2] = add_windows(&mut state);
        let _ = reduce(&mut state, Action::ToggleFloating { id: f1 });
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
        assert_eq!(state.active_workspace_window_order(), vec![f1, w1, w2]);

        // Confirming floating f1 keeps tiled order [w1, w2] intact.
        let _ = select_in_overview(&mut state, f1, CloseOverviewMode::Confirm);
        assert_eq!(state.focused_window(), Some(f1), "{layout_id}");
        assert!(state.window(f1).expect("f1").floating, "{layout_id}");
        assert_eq!(tiled_order(&state), [w1, w2], "{layout_id}");
        let _ = select_in_overview(&mut state, w2, CloseOverviewMode::PullToCurrent);
        assert_eq!(state.focused_window(), Some(w2), "{layout_id}");
        assert_eq!(tiled_order(&state), [w2, w1], "{layout_id}");
    }
}

#[test]
fn scroll_confirm_preserves_window_order() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![
                DEFAULT_LAYOUT_ID.to_owned(),
                "kylver.scroll".to_owned(),
                FLOATING_LAYOUT_ID.to_owned(),
            ],
            default_layout: "kylver.scroll".to_owned(),
        },
    );
    let [w1, w2, w3] = add_windows(&mut state);
    let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
    let _ = select_in_overview(&mut state, w3, CloseOverviewMode::Confirm);
    assert_eq!(state.focused_window(), Some(w3));
    assert_eq!(
        state.active_workspace_window_order(),
        vec![w1, w2, w3],
        "kylver.scroll must preserve window order on confirm"
    );
}

#[test]
fn cross_workspace_confirm_respects_scroll_target_order() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let _ = reduce(
        &mut state,
        Action::SetAvailableLayouts {
            layouts: vec![DEFAULT_LAYOUT_ID.to_owned(), "kylver.scroll".to_owned()],
            default_layout: DEFAULT_LAYOUT_ID.to_owned(),
        },
    );
    let ws1_a = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: ws1_a });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(
        &mut state,
        Action::SetWorkspaceLayout("kylver.scroll".to_owned()),
    );
    let ws2_a = state.allocate_window_id();
    let ws2_b = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: ws2_a });
    let _ = reduce(&mut state, Action::WindowAdded { id: ws2_b });
    let _ = reduce(&mut state, Action::FocusWindow { id: ws2_a });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    let _ = reduce(&mut state, Action::OverviewSelectWindow(ws2_b));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(ws2_b));
    assert_eq!(state.workspace_window_order(2), vec![ws2_a, ws2_b]);
}
