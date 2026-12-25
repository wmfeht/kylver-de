// SPDX-License-Identifier: MIT

use super::*;

fn step_overview_until_settled(state: &mut KylverState) {
    for _ in 0..120 {
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, true);
        let (sx, sy) = state.reconciler.overview_scroll_offset();
        let ov = state.core.overview();
        if (sx - ov.camera_x).abs() <= 0.5 && (sy - ov.camera_y).abs() <= 0.5 {
            break;
        }
    }
}

struct GuardedScene {
    _display: Display<KylverState>,
    state: KylverState,
    _client: DesktopClient,
    shell: DesktopShell,
    _windows: Vec<ClientWindow>,
}

impl GuardedScene {
    fn new(name: &str) -> Self {
        let (_display, mut state, _client) = desktop(name, Size::new(1280, 720));
        let shell = _client.shell(6, 6);
        state.dispatch(Action::SetTopInset(32));
        Self {
            _display,
            state,
            _client,
            shell,
            _windows: Vec::new(),
        }
    }

    fn map(&mut self, app: &str, title: &str) -> WindowId {
        let win = self.shell.window();
        let id = self._client.map(&mut self._display, &mut self.state, &win);
        self.state.dispatch(Action::WindowMetadataChanged {
            id,
            app_id: app.to_owned(),
            title: title.to_owned(),
        });
        self._windows.push(win);
        id
    }

    fn grid() -> (Self, WindowId, WindowId) {
        let mut scene = Self::new("kylver-overview-guard-grid");
        let browser = scene.map("firefox", "Browser");
        scene.state.dispatch(Action::SwitchWorkspace(2));
        let _ws2 = scene.map("org.example.notes", "Notes");
        scene.state.dispatch(Action::SwitchWorkspace(1));
        let music = scene.map("music", "Music queue");
        scene.state.dispatch(Action::StashWindow(music));
        scene.state.dispatch(Action::OpenOverview);
        scene.state.dispatch(Action::OverviewSelectWindow(browser));
        step_overview_until_settled(&mut scene.state);
        (scene, browser, music)
    }

    fn filtered() -> (Self, WindowId, WindowId) {
        let mut scene = Self::new("kylver-overview-guard-filtered");
        let mut terms = Vec::new();
        for i in 1..=12 {
            terms.push(scene.map("foot", &format!("Project {i}")));
        }
        scene.state.dispatch(Action::OpenOverview);
        scene
            .state
            .dispatch(Action::OverviewSetFilter("foot".to_owned()));
        scene.state.dispatch(Action::OverviewSelectWindow(terms[0]));
        step_overview_until_settled(&mut scene.state);
        (scene, terms[0], terms[11])
    }
}

#[test]
fn guarded_grid_stash_reveals_ignores_repeats_and_stashes_fresh() {
    const EV_LEFTMETA: u32 = 125;
    const EV_S: u32 = 31;

    let (mut scene, browser, music) = GuardedScene::grid();
    let state = &mut scene.state;
    state.handle_overview_scroll_axis(0.0, 600.0);
    step_overview_until_settled(state);
    state.dispatch(Action::OverviewHoverWindow(Some(music)));
    assert_eq!(state.core.overview().selected, Some(browser));
    assert_eq!(state.core.overview().hovered, Some(music));
    assert!(!state.is_overview_selected_target_ready());

    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 11);
    assert!(!state.core.is_window_stashed(browser));
    assert!(state.core.is_window_stashed(music));
    assert_eq!(
        state.core.overview().reveal_action,
        Some(kylver_core::OverviewTargetAction::Stash)
    );

    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, true);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 20);
    assert!(!state.core.is_window_stashed(browser));
    assert!(state.core.is_window_stashed(music));

    step_overview_until_settled(state);
    assert!(state.is_overview_selected_target_ready());
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 30);
    assert!(!state.core.is_window_stashed(browser));
    assert!(state.core.is_window_stashed(music));

    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 35);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 40);
    state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 41);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 42);
    assert!(state.core.is_window_stashed(browser));
    assert!(state.core.is_window_stashed(music));
}

#[test]
fn guarded_grid_delete_reveals_ignores_repeats_and_closes_fresh() {
    const EV_DELETE: u32 = 111;

    let (mut scene, browser, music) = GuardedScene::grid();
    let del_state = &mut scene.state;
    del_state.handle_overview_scroll_axis(0.0, 600.0);
    step_overview_until_settled(del_state);
    del_state.dispatch(Action::OverviewHoverWindow(Some(music)));
    assert!(del_state.recent_overview_close_requests.is_empty());

    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Pressed, 50);
    assert!(del_state.recent_overview_close_requests.is_empty());
    assert_eq!(
        del_state.core.overview().reveal_action,
        Some(kylver_core::OverviewTargetAction::Close)
    );
    let _ = del_state
        .reconciler
        .reconcile_with_animations(&del_state.core, 0.016, true);
    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Pressed, 55);
    assert!(del_state.recent_overview_close_requests.is_empty());
    step_overview_until_settled(del_state);
    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Pressed, 60);
    assert!(del_state.recent_overview_close_requests.is_empty());
    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Released, 65);
    del_state.handle_key_event(Keycode::new(EV_DELETE + 8), KeyState::Pressed, 70);
    assert_eq!(del_state.core.overview().selected, Some(browser));
    assert_eq!(del_state.core.overview().reveal_action, None);
    assert!(
        del_state
            .recent_overview_close_requests
            .contains_key(&browser)
    );
    assert!(
        !del_state
            .recent_overview_close_requests
            .contains_key(&music)
    );
}

#[test]
fn guarded_filtered_pan_blocks_mod_w_and_mod_s_until_reveal_settles_and_fresh_press() {
    const EV_LEFTMETA: u32 = 125;
    const EV_W: u32 = 17;
    const EV_S: u32 = 31;

    let (mut scene, proj1, proj12) = GuardedScene::filtered();
    let state = &mut scene.state;
    state.handle_overview_scroll_axis(1600.0, 0.0);
    step_overview_until_settled(state);
    state.dispatch(Action::OverviewHoverWindow(Some(proj12)));
    assert_eq!(state.core.overview().selected, Some(proj1));
    assert_eq!(state.core.overview().hovered, Some(proj12));
    assert!(!state.is_overview_selected_target_ready());
    let cam_panned = state.core.overview().camera_x;
    assert!(cam_panned > 1000.0);

    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Pressed, 11);
    assert!(state.recent_overview_close_requests.is_empty());
    assert_eq!(
        state.core.overview().reveal_action,
        Some(kylver_core::OverviewTargetAction::Close)
    );
    assert!(state.core.overview().camera_x < cam_panned);

    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, true);
    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Pressed, 15);
    assert!(state.recent_overview_close_requests.is_empty());
    step_overview_until_settled(state);
    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Pressed, 25);
    assert!(state.recent_overview_close_requests.is_empty());

    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Released, 30);
    assert!(state.is_overview_selected_target_ready());
    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Pressed, 35);
    assert_eq!(state.core.overview().reveal_action, None);
    assert!(state.recent_overview_close_requests.contains_key(&proj1));
    assert!(!state.recent_overview_close_requests.contains_key(&proj12));
    state.handle_key_event(Keycode::new(EV_W + 8), KeyState::Released, 36);
    state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 37);

    let (mut stash_scene, proj1, proj12) = GuardedScene::filtered();
    let stash_state = &mut stash_scene.state;
    stash_state.handle_overview_scroll_axis(1600.0, 0.0);
    step_overview_until_settled(stash_state);
    stash_state.dispatch(Action::OverviewHoverWindow(Some(proj12)));
    stash_state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 11);
    assert!(!stash_state.core.is_window_stashed(proj1));
    assert!(!stash_state.core.is_window_stashed(proj12));
    let _ = stash_state
        .reconciler
        .reconcile_with_animations(&stash_state.core, 0.016, true);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 12);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 13);
    assert!(!stash_state.core.is_window_stashed(proj1));
    assert!(!stash_state.core.is_window_stashed(proj12));
    step_overview_until_settled(stash_state);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Released, 20);
    stash_state.handle_key_event(Keycode::new(EV_S + 8), KeyState::Pressed, 21);
    assert!(stash_state.core.is_window_stashed(proj1));
    assert!(!stash_state.core.is_window_stashed(proj12));
}
