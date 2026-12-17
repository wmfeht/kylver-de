// SPDX-License-Identifier: MIT

use super::*;

fn searchable_windows() -> (CompositorState, [WindowId; 3], [(f32, f32); 3]) {
    let (mut state, windows @ [w1, w2, w3]) = desktop(Size::new(1600, 900));
    for action in [
        metadata(w1, "foot", "Terminal"),
        metadata(w2, "org.mozilla.firefox", "GitHub PRs"),
        metadata(w3, "code-oss", "overview.rs"),
    ] {
        let _ = reduce(&mut state, action);
    }
    let sizes = window_sizes(&state, windows);
    let _ = reduce(&mut state, Action::OpenOverview);
    assert_eq!(state.overview().all_items, vec![w1, w2, w3]);
    assert_eq!(state.overview().items, vec![w1, w2, w3]);
    assert!(state.overview().filter_query.is_empty());
    (state, windows, sizes)
}

fn assert_dismissed(pose: &WindowPose, previous_scale: f32) {
    assert_eq!((pose.opacity, pose.z_index), (0.0, -10));
    assert!(!pose.hidden && !pose.hover_focusable);
    assert!(pose.tab_strip.is_none());
    let expected = (previous_scale * 0.88).max(0.20);
    assert!(
        (pose.scale - expected).abs() < 1e-4,
        "dismissed scale {} should match {expected}",
        pose.scale
    );
}

#[test]
fn sanitized_filter_resets_camera_and_fades_nonmatches_without_reflow() {
    let (mut state, windows @ [w1, w2, w3], orig_sizes) = searchable_windows();
    // Unfiltered OverviewPanCamera is ignored; OverviewScrollY sets manual_scroll, which
    // filter mutations must clear.
    let _ = reduce(&mut state, Action::OverviewPanCamera(120.0));
    assert!(!state.overview().manual_pan);
    let _ = reduce(&mut state, Action::OverviewScrollY(60.0));
    assert!(state.overview().manual_scroll);

    // Leading whitespace when empty is ignored.
    let fx = reduce(&mut state, Action::OverviewFilterAppend("   ".to_owned()));
    assert!(fx.is_empty());
    assert!(state.overview().filter_query.is_empty());

    let prev_w1_scale = state.window(w1).expect("w1").desired_pose.scale;
    // Leading whitespace + control chars stripped; filters down to code-oss only.
    let fx = reduce(
        &mut state,
        Action::OverviewFilterAppend("  \x07code\n".to_owned()),
    );
    assert_no_configure(&fx);
    assert_eq!(state.overview().filter_query, "code");
    assert!(!state.overview().manual_scroll);
    assert!(!state.overview().manual_pan);
    // Horizontal pan works while filtered and is reset by subsequent filter edits.
    let _ = reduce(&mut state, Action::OverviewPanCamera(120.0));
    assert!(state.overview().manual_pan);
    assert_eq!(state.overview().all_items, vec![w1, w2, w3]);
    let filtered = state.overview();
    assert_eq!(filtered.items, [w3]);
    assert_eq!(filtered.selected, Some(w3));
    assert_dismissed(
        &state.window(w1).expect("terminal").desired_pose,
        prev_w1_scale,
    );
    assert_eq!(window_sizes(&state, windows), orig_sizes);
}

#[test]
fn filter_append_pop_and_word_deletion_restore_all_items() {
    let (mut state, [w1, w2, w3], _) = searchable_windows();
    let fx = reduce(
        &mut state,
        Action::OverviewFilterAppend("  \x07code\n".to_owned()),
    );
    assert_no_configure(&fx);
    let _ = reduce(&mut state, Action::OverviewPanCamera(120.0));
    assert!(state.overview().manual_pan);
    let fx = reduce(&mut state, Action::OverviewFilterAppend(" oss".to_owned()));
    assert_no_configure(&fx);
    assert_eq!(state.overview().filter_query, "code oss");
    assert_eq!(state.overview().items, vec![w3]);

    // Pop single char, then pop word twice back to empty.
    let _ = reduce(&mut state, Action::OverviewFilterPop);
    assert_eq!(state.overview().filter_query, "code os");
    let _ = reduce(&mut state, Action::OverviewFilterPopWord);
    assert_eq!(state.overview().filter_query, "code ");
    let _ = reduce(&mut state, Action::OverviewFilterPopWord);
    assert_eq!(state.overview().filter_query, "");
    assert_eq!(state.overview().items, vec![w1, w2, w3]);
}

#[test]
fn set_filter_trims_whitespace_and_caps_unicode_scalar_count() {
    let (mut state, [w1, w2, w3], _) = searchable_windows();
    // OverviewSetFilter strips leading whitespace & control chars, so whitespace-only IPC
    // queries normalize to "" without activating the filter HUD.
    let _ = reduce(&mut state, Action::OverviewSetFilter("   \t ".to_owned()));
    assert_eq!(state.overview().filter_query, "");
    assert_eq!(state.overview().items, vec![w1, w2, w3]);

    let _ = reduce(&mut state, Action::OverviewSetFilter("   code".to_owned()));
    assert_eq!(state.overview().filter_query, "code");
    assert_eq!(state.overview().items, vec![w3]);

    // OverviewSetFilter strips control chars and caps Unicode scalar count at MAX_OVERVIEW_FILTER_CHARS.
    let long_unicode = format!("\t{}\n", "é".repeat(MAX_OVERVIEW_FILTER_CHARS + 20));
    let fx = reduce(&mut state, Action::OverviewSetFilter(long_unicode));
    assert_no_configure(&fx);
    assert_eq!(
        state.overview().filter_query.chars().count(),
        MAX_OVERVIEW_FILTER_CHARS
    );
    assert!(state.overview().items.is_empty());
    let ov = state.overview();
    assert_eq!((ov.selected, ov.hovered), (None, None));
    // Clear restores all items.
    let _ = reduce(&mut state, Action::OverviewFilterClear);
    assert!(state.overview().filter_query.is_empty());
    assert_eq!(state.overview().items, vec![w1, w2, w3]);
}

#[test]
fn workspace_switch_and_cancel_reset_filter() {
    let (mut state, _, _) = searchable_windows();
    // Workspace switch in overview clears filter_query (locked decision #1).
    let _ = reduce(&mut state, Action::OverviewSetFilter("code".to_owned()));
    assert_eq!(state.overview().filter_query, "code");
    let fx = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
    assert_no_configure(&fx);
    assert!(state.is_overview_active());
    assert_eq!(state.overview().workspace, 2);
    assert!(state.overview().filter_query.is_empty());

    // Close clears filter_query as well.
    let _ = reduce(&mut state, Action::OverviewSetFilter("abc".to_owned()));
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert!(!state.is_overview_active());
    assert!(state.overview().filter_query.is_empty());
}

fn assert_no_matches(state: &CompositorState, remaining: &[WindowId]) {
    assert!(state.is_overview_active());
    let ov = state.overview();
    assert_eq!(ov.all_items, remaining);
    assert!(ov.items.is_empty());
    assert_eq!(ov.selected, None);
}

#[test]
fn metadata_refilters_after_removal_and_empty_overview_stays_open() {
    let (mut state, [w1, w2]) = desktop(Size::new(1600, 900));
    let _ = reduce(&mut state, metadata(w1, "foot", "Terminal"));
    let _ = reduce(&mut state, metadata(w2, "org.mozilla.firefox", "Firefox"));
    let _ = reduce(&mut state, Action::OpenOverview);
    let _ = reduce(&mut state, Action::OverviewSetFilter("fire".to_owned()));
    assert_eq!(state.overview().all_items, vec![w1, w2]);
    assert_eq!(state.overview().items, vec![w2]);
    assert_eq!(state.overview().selected, Some(w2));

    // Removing the ONLY matching window while `all_items` still has `w1` keeps overview open!
    let fx = reduce(&mut state, Action::WindowRemoved { id: w2 });
    assert_no_configure(&fx);
    assert_no_matches(&state, &[w1]);
    let fx = reduce(&mut state, metadata(w1, "firefox", "Firefox Dev"));
    assert_no_configure(&fx);
    assert_eq!(state.overview().items, vec![w1]);
    assert_eq!(state.overview().selected, Some(w1));

    // Adding a non-matching window updates `all_items` without breaking filtered `items`.
    let w3 = state.allocate_window_id();
    let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
    assert_eq!(state.overview().all_items, vec![w1, w3]);
    assert_eq!(state.overview().items, vec![w1]);
    assert_eq!(state.overview().selected, Some(w1));

    // Removing all remaining windows empties `all_items` while keeping overview open cleanly.
    let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
    assert!(state.is_overview_active());
    let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
    assert_no_matches(&state, &[]);
    let _ = reduce(
        &mut state,
        Action::CloseOverview {
            mode: CloseOverviewMode::Cancel,
        },
    );
    assert!(!state.is_overview_active());
    assert!(state.overview().filter_query.is_empty());
}
