// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn minimize_keybinds_match_catalog_and_fallback() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
    let bundled = WorkflowRegistry::discover(vec![root]);
    let fallback = WorkflowRegistry::discover(Vec::new());
    let ctx = focused_ctx();
    for (id, chord, action) in [
        (
            "window_minimize",
            "Mod+M",
            Action::SetMinimized {
                id: WindowId(1),
                minimized: true,
            },
        ),
        (
            "window_restore_last_minimized",
            "Mod+Shift+M",
            Action::RestoreLastMinimized,
        ),
    ] {
        let spec = builtin_keybind_by_id(id).expect("catalog entry");
        assert_eq!(spec.default_chord, chord);
        let key = KeyChord::parse(chord).expect("chord");
        for registry in [&bundled, &fallback] {
            assert_eq!(
                registry.dispatch_key(&key, &ctx),
                Some(vec![action.clone()])
            );
            assert_eq!(
                registry.dispatch_key_with_policy(&key, &ctx, true, false),
                None
            );
            assert_eq!(
                registry.dispatch_key_with_policy(&key, &ctx, false, true),
                Some(vec![])
            );
        }
    }
    let minimize = KeyChord::parse("Mod+M").expect("chord");
    for registry in [&bundled, &fallback] {
        assert_eq!(registry.dispatch_key(&minimize, &test_ctx()), Some(vec![]));
    }
}

#[test]
fn restore_keybind_skips_more_recent_windows_on_other_workspaces() {
    use kylver_core::{CompositorState, Size, reduce};

    let mut state = CompositorState::new(Size::new(1280, 720));
    let registry = WorkflowRegistry::discover(Vec::new());
    let restore = KeyChord::parse("Mod+Shift+M").expect("chord");
    let actions = registry
        .dispatch_key(&restore, &test_ctx())
        .expect("restore");
    for (workspace, id) in [(1, WindowId(1)), (1, WindowId(2)), (2, WindowId(3))] {
        let _ = reduce(&mut state, Action::SwitchWorkspace(workspace));
        let _ = reduce(&mut state, Action::WindowAdded { id });
        let _ = reduce(
            &mut state,
            Action::SetMinimized {
                id,
                minimized: true,
            },
        );
    }
    let _ = reduce(&mut state, Action::SwitchWorkspace(1));
    for expected in [WindowId(2), WindowId(1), WindowId(1)] {
        for action in &actions {
            let _ = reduce(&mut state, action.clone());
        }
        assert_eq!(state.focused_window(), Some(expected));
    }
    assert_eq!(state.minimized_window_order(), &[WindowId(3)]);
}
