// SPDX-License-Identifier: MIT

use super::*;

const FRAME: f32 = 1.0 / 60.0;

fn stress(state: &mut KylverState, windows: &[WindowId]) {
    for _ in 0..20 {
        state.dispatch(Action::CycleWorkspaceLayout);
        state.dispatch(Action::SetWorkspaceLayout("kylver.master".into()));
        for &id in windows {
            let extra = state.core.allocate_window_id();
            state.dispatch(Action::ToggleFloating { id });
            state.dispatch(Action::WindowAdded { id: extra });
            state.update_window_decorations(FRAME);
            state.dispatch(Action::WindowRemoved { id: extra });
            state.dispatch(Action::ToggleFloating { id });
            state.update_window_decorations(FRAME);
            let removed = state.ssd_engine.compile_window(extra, 300, 200, true);
            assert!(removed.overlay.is_none() && removed.underlay.is_none());
        }
    }
    assert_eq!(state.core.window_order(), windows);
    assert_eq!(state.core.workspace_layouts().len(), 1);
    assert_eq!(
        state.reconciler.visible_windows(&state.core).len(),
        windows.len()
    );
    assert!(state.tab_badge_cache.is_empty());
    assert_eq!(state.core.active_layout_id(), "kylver.master");
    assert!(state.layout_registry.is_plugin_loaded());
}

fn indicator(state: &KylverState, id: WindowId) -> (u64, u64) {
    let r = state.visual_pose(id).expect("visible").rect;
    let compiled = state
        .ssd_engine
        .compile_window(id, r.width as u32, r.height as u32, true);
    (
        compiled.underlay.expect("shadow/glow").mode.cache_key(),
        compiled.overlay.expect("border").mode.cache_key(),
    )
}

fn focus_frames(state: &mut KylverState, windows: &[WindowId]) -> Vec<(u64, u64)> {
    state.dispatch(Action::FocusWindow { id: windows[0] });
    settle(state);
    let mut frames = Vec::new();
    let start = Instant::now();
    for action in [Action::FocusNext, Action::FocusPrev]
        .into_iter()
        .cycle()
        .take(120)
    {
        let old = state.core.focused_window().expect("previous focus");
        state.dispatch(action);
        let new = state.core.focused_window().expect("new focus");
        assert_ne!(old, new);
        let before = indicator(state, new);
        assert!(state.update_window_decorations(FRAME));
        assert_ne!(indicator(state, new), before);
        for _ in 0..120 {
            frames.push(indicator(state, new));
            frames.push(indicator(state, old));
            if !state.ssd_engine.tick(FRAME, true) {
                break;
            }
        }
        assert!(!state.ssd_engine.is_animating());
        assert!(!state.decorations_dirty);
    }
    eprintln!(
        "120 focus transitions: {:?}, {} frame pairs",
        start.elapsed(),
        frames.len() / 2
    );
    frames
}

#[test]
fn master_focus_after_layout_stress_matches_fresh_border_and_glow() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let theme_path = tmp.path().join("theme.toml");
    std::fs::write(&theme_path, "preset = \"tokyo-night\"\n").expect("write bordered theme");
    let (_display, mut state) = layout_state(
        "master-focus-stress",
        Some(theme_path),
        Some("kylver.master"),
    );
    let windows = std::array::from_fn::<_, 6, _>(|_| state.core.allocate_window_id());
    for &id in &windows {
        state.dispatch(Action::WindowAdded { id });
    }
    let fresh = focus_frames(&mut state, &windows);
    stress(&mut state, &windows);
    assert_eq!(focus_frames(&mut state, &windows), fresh);
}
