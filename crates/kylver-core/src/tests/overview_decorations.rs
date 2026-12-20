// SPDX-License-Identifier: MIT

use super::*;

fn assert_configuration(effects: &[Effect], id: WindowId, size: Size, activated: bool) {
    assert!(
        effects.contains(&Effect::ConfigureWindow {
            id,
            size,
            activated,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false
        }),
        "{effects:?}"
    );
}

#[test]
fn overview_workspace_switch_emits_zero_configure_windows_until_confirmed() {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    let w1_size = state.window(w1).expect("w1").configured_size;
    let w2_size = state.window(w2).expect("w2").configured_size;
    assert!(state.window(w1).expect("w1").activated);
    assert!(!state.window(w2).expect("w2").activated);

    // Open overview and switch to ws 2: zero ConfigureWindow events emitted.
    let open_fx = reduce(&mut state, Action::OpenOverview);
    assert_no_configure(&open_fx);
    let ws_fx = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert_no_configure(&ws_fx);
    assert!(state.window(w1).expect("w1").activated);

    // Cancel overview -> restores ws 1 with zero ConfigureWindow events.
    let cancel_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert_no_configure(&cancel_fx);
    assert!(state.window(w1).expect("w1").activated);
    assert!(!state.window(w2).expect("w2").activated);

    // Re-open overview, switch to ws 2, and confirm -> deactivates w1 and activates w2.
    let _ = reduce(&mut state, Action::OpenOverview);
    let ws_fx2 = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert_no_configure(&ws_fx2);
    let confirm_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(state.focused_window(), Some(w2));
    let activation = [w1, w2].map(|id| state.window(id).expect("tile").activated);
    assert_eq!(activation, [false, true]);
    assert_configuration(&confirm_fx, w1, w1_size, false);
    assert_configuration(&confirm_fx, w2, w2_size, true);
}

fn assert_titlebar_restored(
    state: &CompositorState,
    w1: WindowId,
    w1_size: Size,
    effects: &[Effect],
) {
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::FloatingTitlebar
    );
    assert!(!state.window(w1).expect("w1").activated);
    assert!(effects.contains(&Effect::ConfigureWindow {
        id: w1,
        size: w1_size,
        activated: false,
        tiled: false,
        fullscreen: false,
        maximized: false,
        suspended: false,
    }));
}

fn floating_origin() -> (CompositorState, [WindowId; 2], Size) {
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
    let _ = reduce(
        &mut state,
        Action::SetFloatingRect {
            id: w1,
            rect: Rect::new(120.0, 90.0, 640.0, 420.0),
        },
    );
    let w1_size = state.window(w1).expect("w1").configured_size;
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::FloatingTitlebar
    );
    assert!(state.window(w1).expect("w1").activated);
    assert!(!state.window(w1).expect("w1").configured_tiled);

    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::FloatingTitlebar
    );

    (state, [w1, w2], w1_size)
}

#[test]
fn confirming_remote_tile_restores_inactive_floating_titlebar() {
    let (mut state, [w1, _], w1_size) = floating_origin();
    let open_fx = reduce(&mut state, Action::OpenOverview);
    assert_no_configure(&open_fx);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::TilingBorder
    );
    let ws_fx = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert_no_configure(&ws_fx);
    let confirm_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(!state.is_overview_active());
    assert_eq!(state.active_workspace(), 2);
    assert_titlebar_restored(&state, w1, w1_size, &confirm_fx);
}

#[test]
fn confirming_empty_workspace_after_removal_restores_floating_titlebar() {
    let (mut state, [w1, w2], w1_size) = floating_origin();
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    // Return to ws 1, re-open overview, switch to ws 2, remove w2 (overview stays open with
    // w1 still visible from ws 1), then switch to empty ws 3 and confirm -> w1 restores
    // FloatingTitlebar and deactivates.
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    assert!(state.window(w1).expect("w1").activated);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::FloatingTitlebar
    );
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    let remove_fx = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert!(state.is_overview_active());
    assert_no_configure(&remove_fx);
    let _ = reduce(&mut state, Action::SwitchWorkspace(3));
    assert_eq!(state.overview().selected, None);
    let exit_fx = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(!state.is_overview_active());
    assert_eq!(state.active_workspace(), 3);
    assert_titlebar_restored(&state, w1, w1_size, &exit_fx);
}

struct TabStripLayout;

impl LayoutEngine for TabStripLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<BTreeMap<WindowId, WindowPose>, String> {
        let mut poses = BTreeMap::new();
        for w in &input.windows {
            poses.insert(
                w.id,
                WindowPose {
                    rect: Rect::new(
                        12.0,
                        12.0,
                        (input.output_size.width - 24).max(1) as f32,
                        (input.output_size.height - 24).max(1) as f32,
                    ),
                    decorations: DecorationStyle::TabStrip,
                    ..WindowPose::default()
                },
            );
        }
        Ok(poses)
    }
}

#[test]
fn overview_confirm_restores_off_workspace_tab_strip_decorations() {
    let mut engine = TabStripLayout;
    let mut state = CompositorState::new(Size::new(1280, 720));
    let w1 = state.allocate_window_id();
    let w2 = state.allocate_window_id();
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w1 },
        Some(&mut engine),
    );
    let w1_size = state.window(w1).expect("w1").configured_size;
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::TabStrip
    );

    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
    let _ = reduce_with_layout(
        &mut state,
        Action::WindowAdded { id: w2 },
        Some(&mut engine),
    );
    let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::TabStrip
    );

    let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
    let _ = reduce_with_layout(
        &mut state,
        Action::OverviewSwitchWorkspaceDelta(1),
        Some(&mut engine),
    );
    let confirm_fx = reduce_with_layout(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
        Some(&mut engine),
    );
    assert_eq!(state.active_workspace(), 2);
    assert_eq!(
        state.window(w1).expect("w1").desired_pose.decorations,
        DecorationStyle::TabStrip
    );
    assert!(!state.window(w1).expect("w1").activated);
    assert_configuration(&confirm_fx, w1, w1_size, false);
}
