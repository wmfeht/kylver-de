// SPDX-License-Identifier: MIT

use super::*;
use kylver_core::CloseOverviewMode;

fn select(desk: &mut Desktop<'_>, id: WindowId, mode: CloseOverviewMode) {
    desk.apply(Action::OpenOverview);
    desk.apply(Action::OverviewSelectWindow(id));
    desk.apply(Action::CloseOverview { mode });
}

#[test]
fn bundled_layouts_overview_pull_promotes_primary_while_confirm_focuses_in_place() {
    let mut layouts = Layouts::discover(None);
    let available = &layouts.available;
    for required in [
        DEFAULT_MASTER_LAYOUT_ID,
        DEFAULT_DWINDLE_LAYOUT_ID,
        DEFAULT_SCROLL_LAYOUT_ID,
        DEFAULT_FLOATING_LAYOUT_ID,
    ] {
        assert!(
            available.iter().any(|id| id == required),
            "expected bundled layout `{required}` to load, got {available:?}"
        );
    }

    for layout_id in SPLIT {
        let desk = layouts.fresh_workspace(layout_id, HD);
        assert_split_overview(desk, layout_id);
    }

    for layout_id in [DEFAULT_SCROLL_LAYOUT_ID, DEFAULT_FLOATING_LAYOUT_ID] {
        let mut desk = layouts.fresh_workspace(layout_id, HD);
        let [w1, w2, w3] = desk.add_windows();
        desk.apply(Action::FocusWindow { id: w1 });

        select(&mut desk, w3, CloseOverviewMode::Confirm);
        assert!(!desk.state.is_overview_active(), "{layout_id}");
        assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");
        assert_eq!(
            desk.state.active_workspace_window_order(),
            vec![w1, w2, w3],
            "{layout_id}: overview confirm must not reorder windows"
        );
    }
}

fn assert_split_overview(mut desk: Desktop<'_>, layout_id: &str) {
    let ids = desk.add_windows();
    let [w1, w2, w3] = ids;
    desk.apply(Action::FocusWindow { id: w1 });

    let primary_rect = desk.rect(w1);
    let slot1_rect = desk.rect(w2);
    let secondary_rect = desk.rect(w3);
    assert!(
        primary_rect.width * primary_rect.height > secondary_rect.width * secondary_rect.height,
        "{layout_id}: primary slot must be strictly larger than 3rd tiled slot"
    );

    // Confirming w3 from overview focuses w3 in place without rearranging slot 0.
    select(&mut desk, w3, CloseOverviewMode::Confirm);
    assert!(!desk.state.is_overview_active(), "{layout_id}");
    assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");
    assert_eq!(
        desk.state.active_workspace_window_order(),
        vec![w1, w2, w3],
        "{layout_id}: Confirm must preserve tiled order"
    );

    // PullToCurrent on w3 promotes w3 to primary slot (0), shifting w1 -> 1, w2 -> 2.
    desk.apply(Action::FocusWindow { id: w1 });
    select(&mut desk, w3, CloseOverviewMode::PullToCurrent);
    assert!(!desk.state.is_overview_active(), "{layout_id}");
    assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");
    assert_eq!(
        desk.state.active_workspace_window_order(),
        vec![w3, w1, w2],
        "{layout_id}: w3 must be inserted at tiled[0]"
    );

    assert_promoted_slots(
        &desk,
        ids,
        [primary_rect, slot1_rect, secondary_rect],
        layout_id,
    );
    // Pulling already-primary w3 is a no-op on slot order and rect.
    select(&mut desk, w3, CloseOverviewMode::PullToCurrent);
    assert_eq!(
        desk.state.active_workspace_window_order(),
        vec![w3, w1, w2],
        "{layout_id}: already-primary pull must keep order"
    );
    assert_eq!(desk.rect(w3), primary_rect, "{layout_id}");

    // Cancelling overview after selecting w1 does not promote w1.
    select(&mut desk, w1, CloseOverviewMode::Cancel);
    assert_eq!(desk.state.focused_window(), Some(w3), "{layout_id}");
    assert_eq!(
        desk.state.active_workspace_window_order(),
        vec![w3, w1, w2],
        "{layout_id}: cancel must preserve order"
    );

    // Confirming a floating window leaves tiled primary slot untouched.
    let [f1] = desk.add_windows();
    desk.apply(Action::ToggleFloating { id: f1 });
    desk.apply(Action::FocusWindow { id: w3 });
    select(&mut desk, f1, CloseOverviewMode::Confirm);
    assert_eq!(desk.state.focused_window(), Some(f1), "{layout_id}");
    assert!(desk.window(f1).floating, "{layout_id}");
    assert_eq!(
        desk.rect(w3),
        primary_rect,
        "{layout_id}: confirming floating window must keep w3 in primary slot"
    );
}

fn assert_promoted_slots(
    desk: &Desktop<'_>,
    [w1, w2, w3]: [WindowId; 3],
    [primary_rect, slot1_rect, secondary_rect]: [Rect; 3],
    layout_id: &str,
) {
    assert_eq!(
        desk.rect(w3),
        primary_rect,
        "{layout_id}: w3 must receive the Luau primary slot rect"
    );
    assert_eq!(
        desk.rect(w1),
        slot1_rect,
        "{layout_id}: former primary w1 must shift to slot 1 rect"
    );
    assert_eq!(
        desk.rect(w2),
        secondary_rect,
        "{layout_id}: former slot 1 w2 must shift to slot 2 rect"
    );
}
