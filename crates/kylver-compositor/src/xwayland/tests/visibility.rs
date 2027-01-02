// SPDX-License-Identifier: MIT

use kylver_core::{Action, Size, WindowId};
use kylver_protocol::ipc::{CaptureAction, CaptureAudioMode, CaptureTarget, OutputSummary};
use kylver_tokens::ThemeStore;
use smithay::reexports::wayland_server::Display;

use crate::state::KylverState;

#[test]
fn should_hide_x11_window_truth_table_and_transition_dedup() {
    use crate::xwayland::{should_hide_x11_window, x11_hidden_transition};

    // Only hidden when NOT visible, overview NOT active, AND NOT actively captured.
    for (visible, overview, captured, hidden) in [
        (false, false, false, true),
        (true, false, false, false),
        (false, true, false, false),
        (false, false, true, false),
        (true, true, false, false),
        (true, false, true, false),
        (false, true, true, false),
        (true, true, true, false),
    ] {
        assert_eq!(should_hide_x11_window(visible, overview, captured), hidden);
    }
    // Transition deduplication: only emits Some(next) on actual state flips.
    assert_eq!(x11_hidden_transition(false, false), None);
    assert_eq!(x11_hidden_transition(true, true), None);
    assert_eq!(x11_hidden_transition(false, true), Some(true));
    assert_eq!(x11_hidden_transition(true, false), Some(false));
}

#[test]
fn x11_hidden_policy_tracks_workspace_overview_capture_and_multimonitor() {
    let display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-x11-hidden-policy-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;

    // Disable animations so workspace switches settle immediately for the first assertions.
    {
        let mut tokens = state.theme_store.snapshot().tokens.clone();
        tokens.motion.animations_enabled = false;
        state.theme_store = ThemeStore::new(tokens);
    }

    let win_ws1 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAddedOnWorkspace {
        id: win_ws1,
        workspace: 1,
    });
    let win_ws2 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAddedOnWorkspace {
        id: win_ws2,
        workspace: 2,
    });
    let win_ws3 = state.core.allocate_window_id();
    state.dispatch(Action::WindowAddedOnWorkspace {
        id: win_ws3,
        workspace: 3,
    });
    let windows = [win_ws1, win_ws2, win_ws3];
    check_minimized(&mut state, win_ws1);
    check_workspace_switch(&mut state, windows);
    check_overview(&mut state, windows);
    check_capture(&mut state, win_ws2, win_ws3);
    check_secondary_output(&mut state, windows);
    check_slide(&mut state, win_ws2, win_ws3);
    check_stash(&mut state, win_ws1);
}

fn check_minimized(state: &mut KylverState, id: WindowId) {
    state.dispatch(Action::SetMinimized {
        id,
        minimized: true,
    });
    assert!(state.should_hide_x11_window(id));
    state.dispatch(Action::OpenOverview);
    assert!(state.should_hide_x11_window(id));
    state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });
    state.dispatch(Action::SetMinimized {
        id,
        minimized: false,
    });
    assert!(!state.should_hide_x11_window(id));
}

fn check_workspace_switch(state: &mut KylverState, [win_ws1, win_ws2, win_ws3]: [WindowId; 3]) {
    // 1. Single monitor on WS 1: WS 1 visible (unhidden), WS 2 & WS 3 inactive (hidden).
    assert!(!state.should_hide_x11_window(win_ws1));
    assert!(state.should_hide_x11_window(win_ws2));
    assert!(state.should_hide_x11_window(win_ws3));

    // 2. Switching to WS 2 hides WS 1 and immediately unhides WS 2.
    state.dispatch(Action::SwitchWorkspace(2));
    assert!(state.should_hide_x11_window(win_ws1));
    assert!(!state.should_hide_x11_window(win_ws2));
    assert!(state.should_hide_x11_window(win_ws3));

    // 3. Returning to WS 1 immediately unhides WS 1 and hides WS 2.
    state.dispatch(Action::SwitchWorkspace(1));
    assert!(!state.should_hide_x11_window(win_ws1));
    assert!(state.should_hide_x11_window(win_ws2));
}

fn check_overview(state: &mut KylverState, [win_ws1, win_ws2, win_ws3]: [WindowId; 3]) {
    // 4. Opening Overview immediately unhides off-workspace windows so thumbnails render.
    state.dispatch(Action::ToggleOverview);
    assert!(state.core.is_overview_active());
    assert!(!state.should_hide_x11_window(win_ws1));
    assert!(!state.should_hide_x11_window(win_ws2));
    assert!(!state.should_hide_x11_window(win_ws3));

    // Exiting Overview re-hides off-workspace windows.
    state.dispatch(Action::ToggleOverview);
    assert!(!state.core.is_overview_active());
    assert!(!state.should_hide_x11_window(win_ws1));
    assert!(state.should_hide_x11_window(win_ws2));
    assert!(state.should_hide_x11_window(win_ws3));
}

fn check_capture(state: &mut KylverState, win_ws2: WindowId, win_ws3: WindowId) {
    // 5. Actively captured off-workspace window (native single-window recording) MUST stay
    //    unhidden while sibling uncaptured off-workspace windows remain hidden.
    state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::Window { id: win_ws2.0 },
            audio: CaptureAudioMode::None,
            include_cursor: false,
            fps: 30,
            save_path: None,
        })
        .expect("start single-window recording");
    assert!(state.is_window_actively_captured(win_ws2));
    assert!(!state.should_hide_x11_window(win_ws2));
    assert!(state.should_hide_x11_window(win_ws3));

    state
        .execute_capture_action(CaptureAction::RecordStop)
        .expect("stop single-window recording");
    assert!(!state.is_window_actively_captured(win_ws2));
    assert!(state.should_hide_x11_window(win_ws2));
}

fn check_secondary_output(state: &mut KylverState, [win_ws1, win_ws2, win_ws3]: [WindowId; 3]) {
    // 6. Multi-monitor: adding a second monitor displaying WS 2 keeps WS 2 unhidden while
    //    WS 3 (not displayed on any output) remains hidden.
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    state.dispatch(Action::FocusOutput { id: out2 });
    state.dispatch(Action::SwitchWorkspace(3));
    state.dispatch(Action::MoveWindowToOutput {
        window: win_ws3,
        output: out2,
    });
    state.dispatch(Action::SwitchWorkspace(2));
    state.dispatch(Action::MoveWindowToOutput {
        window: win_ws2,
        output: out2,
    });
    assert!(
        !state.should_hide_x11_window(win_ws1),
        "primary output workspace 1 window must remain unhidden"
    );
    assert!(
        !state.should_hide_x11_window(win_ws2),
        "secondary output workspace 2 window must remain unhidden"
    );
    assert!(
        state.should_hide_x11_window(win_ws3),
        "unshown workspace 3 window must remain hidden"
    );
}

fn check_slide(state: &mut KylverState, win_ws2: WindowId, win_ws3: WindowId) {
    // 7. Re-enable animations: during an active workspace slide, windows stay unhidden until
    //    the slide completes.
    {
        let mut tokens = state.theme_store.snapshot().tokens.clone();
        tokens.motion.animations_enabled = true;
        state.theme_store = ThemeStore::new(tokens);
    }
    state.dispatch(Action::SwitchWorkspace(3));
    assert!(state.reconciler.is_workspace_sliding());
    assert!(
        !state.should_hide_x11_window(win_ws2),
        "outgoing window stays unhidden during workspace slide animation"
    );
    assert!(
        !state.should_hide_x11_window(win_ws3),
        "incoming window immediately unhides on switch"
    );
    for _ in 0..120 {
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 1.0 / 60.0, true);
    }
    assert!(!state.reconciler.is_workspace_sliding());
    assert!(
        state.should_hide_x11_window(win_ws2),
        "outgoing window transitions to hidden once slide finishes"
    );
    assert!(!state.should_hide_x11_window(win_ws3));
}

fn check_stash(state: &mut KylverState, win_ws1: WindowId) {
    // 8. Window Stash integration: stashing a visible window hides it while desktop is active,
    //    opening Overview unhides it for live card previews, and unstashing unhides it.
    state.dispatch(Action::StashWindow(win_ws1));
    assert!(state.core.is_window_stashed(win_ws1));
    assert!(
        state.should_hide_x11_window(win_ws1),
        "stashed window must be marked hidden outside overview"
    );
    state.dispatch(Action::ToggleOverview);
    assert!(state.core.is_overview_active());
    assert!(
        !state.should_hide_x11_window(win_ws1),
        "stashed window must unhide when overview opens"
    );
    state.dispatch(Action::ToggleOverview);
    assert!(state.should_hide_x11_window(win_ws1));
    state.dispatch(Action::UnstashWindow {
        id: win_ws1,
        target_workspace: 1,
    });
    assert!(!state.core.is_window_stashed(win_ws1));
    assert!(
        !state.should_hide_x11_window(win_ws1),
        "unstashed window on active workspace must immediately unhide"
    );
}
