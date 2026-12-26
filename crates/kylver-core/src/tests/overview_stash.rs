// SPDX-License-Identifier: MIT

use super::*;

fn setup_named_desktop() -> (CompositorState, [WindowId; 4]) {
    let (mut state, [browser, notes, terminal]) = desktop(Size::new(1280, 720));
    let git_stash = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: git_stash });
    for (id, app, title) in [
        (browser, "firefox", "Browser"),
        (notes, "org.example.notes", "Notes"),
        (terminal, "foot", "Terminal"),
        (git_stash, "editor", "Git stash guide"),
    ] {
        let _ = reduce(&mut state, metadata(id, app, title));
    }
    let _ = reduce(
        &mut state,
        Action::SyncAppCatalog(vec![AppCatalogEntry {
            desktop_id: "org.example.stashapp".to_owned(),
            name: "Stash App".to_owned(),
            app_id: "stashapp".to_owned(),
            exec_basename: "stashapp".to_owned(),
            ..AppCatalogEntry::default()
        }]),
    );
    (state, [browser, notes, terminal, git_stash])
}

fn assert_zero_stash_filter(state: &mut CompositorState) {
    let _ = reduce(state, Action::OpenOverview);
    let _ = reduce(state, Action::OverviewToggleStashFilter);
    assert!(state.overview().stash_only);
    assert!(state.overview().filtered_items.is_empty());
    assert_eq!(state.overview().selected_item, None);
    let _ = reduce(state, Action::OverviewSetStashFilter(false));
    assert!(!state.overview().stash_only);
    let _ = reduce(
        state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
}

fn restore_named_from_stash(state: &mut CompositorState, query: &str, expected: WindowId) {
    let _ = reduce(state, Action::OverviewSetFilter(query.to_owned()));
    assert_eq!(state.overview().items, vec![expected]);
    let _ = reduce(
        state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Confirm,
        },
    );
    assert!(!state.is_window_stashed(expected));
    assert_eq!(state.focused_window(), Some(expected));
}

#[test]
fn overview_stash_filter_isolates_stashed_windows_and_preserves_literal_title_search() {
    let (mut state, [browser, notes, terminal, git_stash]) = setup_named_desktop();
    assert_zero_stash_filter(&mut state);

    let _ = reduce(&mut state, Action::FocusWindow { id: browser });
    let _ = reduce(&mut state, Action::StashFocused);
    let _ = reduce(&mut state, Action::FocusWindow { id: notes });
    let _ = reduce(&mut state, Action::StashFocused);
    let _ = reduce(&mut state, Action::FocusWindow { id: terminal });
    let _ = reduce(&mut state, Action::FocusWindow { id: git_stash });
    assert_eq!(state.stash_len(), 2);
    assert_eq!(state.workspace_summaries(3)[0].window_count, 2);

    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("stash".to_owned()));
    assert_eq!(state.overview().items, vec![git_stash]);
    let _ = reduce(&mut state, Action::OverviewFilterClear);

    let _ = reduce(&mut state, Action::OverviewToggleStashFilter);
    assert!(state.overview().stash_only);
    assert_eq!(state.overview().items, vec![browser, notes]);
    assert!(
        state
            .overview()
            .filtered_items
            .iter()
            .all(|item| item.ghost_app_id().is_none())
    );
    restore_named_from_stash(&mut state, "notes", notes);
    assert!(state.is_window_stashed(browser));
    assert_eq!(state.stash_len(), 1);

    let _ = reduce(&mut state, Action::FocusWindow { id: terminal });
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetStashFilter(true));
    assert_eq!(state.overview().items, vec![browser]);
    restore_named_from_stash(&mut state, "brow", browser);
    assert_eq!(state.stash_len(), 0);
}

#[test]
fn overview_stash_filter_clears_on_workspace_switch_and_cancel() {
    let (mut state, [w1, _, _]) = desktop(Size::new(1280, 720));
    let _ = reduce(&mut state, Action::StashWindow(w1));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetStashFilter(true));
    assert!(state.overview().stash_only);
    let _ = reduce(&mut state, Action::SwitchWorkspace(2));
    assert!(!state.overview().stash_only);
    let _ = reduce(&mut state, Action::OverviewSetStashFilter(true));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert!(!state.overview().stash_only);
}
