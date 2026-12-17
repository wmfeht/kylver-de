// SPDX-License-Identifier: MIT

//! Offline clipboard modal geometry, hit targets and keyboard navigation.

use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_shell_harness::{BarMode, HarnessConfig, HarnessMode, HeadlessHarness};
use rune::{ElementInfo, Key};

const CARD: &str = "luau-modal-card:kylver.clipboard";

fn clipboard(profile: FixtureProfile, scale: f32, viewport_size: (f32, f32)) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        mode: HarnessMode::Offline(profile),
        viewport_size,
        scale,
        bar_mode: BarMode::LuauStatusBar,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        open_modal: Some("kylver.clipboard".into()),
        embedded_fonts: true,
        ..HarnessConfig::default()
    })
    .expect("offline clipboard")
}

fn stress(scale: f32) -> HeadlessHarness {
    clipboard(FixtureProfile::Stress, scale, (1280.0, 720.0))
}

fn key(name: &str) -> String {
    format!("luau:kylver.clipboard:clipboard-{name}")
}

fn rect(h: &HeadlessHarness, name: &str) -> [f32; 4] {
    h.element_rect(&key(name))
        .unwrap_or_else(|| panic!("missing {name}"))
}

fn inside([x, y, w, h]: [f32; 4], [left, top, width, height]: [f32; 4]) -> bool {
    x >= left - 0.5 && y >= top - 0.5 && x + w <= left + width + 0.5 && y + h <= top + height + 0.5
}

fn label_in(h: &HeadlessHarness, bounds: [f32; 4]) -> ElementInfo {
    h.elements()
        .into_iter()
        .find(|el| !el.exiting && el.text.is_some() && inside(el.rect, bounds))
        .unwrap_or_else(|| panic!("no text inside {bounds:?}"))
}

fn check_buttons(h: &HeadlessHarness, row: &str, buttons: &[(&str, &str)]) {
    let bounds = rect(h, row);
    assert!(inside(bounds, h.element_rect(CARD).expect("modal card")));
    let mut right = bounds[0];
    for &(button, label) in buttons {
        let outer = rect(h, button);
        assert!(
            inside(outer, bounds) && outer[0] >= right,
            "{button} {outer:?} in {bounds:?}, previous right {right}"
        );
        right = outer[0] + outer[2];
        let text = label_in(h, outer);
        assert_eq!(text.text.as_deref(), Some(label));
        for axis in 0..2 {
            let center = |r: [f32; 4]| r[axis] + r[axis + 2] * 0.5;
            assert!((center(outer) - center(text.rect)).abs() < 1.0, "{label}");
        }
    }
}

#[test]
fn outside_remove_click_dismisses_without_deleting() {
    for scale in [1.0, 2.0] {
        let mut h = clipboard(FixtureProfile::Rich, scale, (1440.0, 900.0));
        check_buttons(
            &h,
            "preview-actions",
            &[
                ("preview-copy-btn", "Copy"),
                ("preview-pin-btn", "Unpin"),
                ("preview-delete-btn", "Remove"),
            ],
        );
        let before = h.hub().clipboard().list();
        assert!(!before.is_empty());
        let [_, y, _, height] = rect(&h, "preview-delete-btn");
        h.click_point(1129.0, y + height / 2.0);
        assert_eq!(h.hub().clipboard().list(), before);
        assert!(h.element_rect(CARD).is_none());
    }
}

#[test]
fn clear_confirmation_leaves_room_for_search_and_count() {
    for scale in [1.0, 2.0] {
        let mut h = clipboard(FixtureProfile::Rich, scale, (1440.0, 900.0));
        assert!(h.click_key(&key("clear-btn")));
        check_buttons(
            &h,
            "header",
            &[
                ("clear-cancel-btn", "Cancel"),
                ("clear-btn", "Confirm Clear?"),
                ("clear-all-btn", "Clear All"),
            ],
        );
        let search = rect(&h, "search-bar");
        assert!(search[0] + search[2] < rect(&h, "clear-cancel-btn")[0]);
        assert!(inside(rect(&h, "match-count"), search));
        assert!(rect(&h, "search-query")[2] > 180.0);
        let count = h.hub().clipboard().list().len();
        assert!(h.click_key(&key("clear-cancel-btn")));
        assert!(h.element_rect(&key("clear-cancel-btn")).is_none());
        assert!(h.element_rect(&key("clear-all-btn")).is_none());
        check_buttons(&h, "header", &[("clear-btn", "Clear")]);
        assert_eq!(h.hub().clipboard().list().len(), count);
        assert!(h.click_key(&key("preview-delete-btn")));
        assert_eq!(h.hub().clipboard().list().len(), count - 1);
    }
}

#[test]
fn constrained_cards_keep_destructive_actions_inside() {
    for viewport in [(640.0, 360.0), (320.0, 720.0)] {
        let mut h = clipboard(FixtureProfile::Rich, 2.0, viewport);
        assert!(h.click_key(&key("clear-btn")));
        h.advance(std::time::Duration::from_millis(600));
        let card = h.element_rect(CARD).expect("modal card");
        for name in ["clear-btn", "clear-all-btn", "preview-delete-btn"] {
            assert!(inside(rect(&h, name), card), "{name} outside {card:?}");
        }
        let before = h.hub().clipboard().list();
        let [_, y, _, height] = rect(&h, "clear-all-btn");
        h.click_point(card[0] + card[2] + 2.0, y + height / 2.0);
        assert!(h.element_rect(CARD).is_none());
        assert_eq!(h.hub().clipboard().list(), before);
    }
}

fn check_selection(h: &HeadlessHarness, index: usize) {
    let prefix = key(&format!("row:{index}:"));
    let row = h
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_ref().is_some_and(|k| k.starts_with(&prefix)))
        .expect("selected row");
    let list = rect(h, "list-scroll");
    assert!(
        inside(row.rect, list),
        "{prefix} {:?} in {list:?}",
        row.rect
    );
    let id = &row.key.as_deref().expect("row key")[prefix.len()..];
    let title = label_in(h, rect(h, &format!("row-preview:{id}")));
    assert_eq!(title.text_style.expect("highlight style").weight, 600.0);
    let body = label_in(h, rect(h, "preview-text-body"));
    assert_eq!(body.text, title.text);
}

#[test]
fn keyboard_reveals_the_highlighted_preview() {
    for scale in [1.0, 2.0] {
        let mut h = stress(scale);
        let rows = key("row:");
        let last = h
            .elements()
            .iter()
            .filter(|el| el.key.as_ref().is_some_and(|k| k.starts_with(&rows)))
            .count();
        assert!(last >= 10);
        for (nav, index) in [
            (Key::End, last),
            (Key::PageUp, last - 6),
            (Key::Up, last - 7),
            (Key::Home, 1),
            (Key::PageDown, 7),
            (Key::Down, 8),
        ] {
            h.press_key(nav);
            check_selection(&h, index);
        }
    }
}

fn preview_viewport(h: &HeadlessHarness) -> [f32; 4] {
    let prefix = key("preview-text-scroll");
    h.elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_ref().is_some_and(|k| k.starts_with(&prefix)))
        .expect("active preview scroller")
        .rect
}

#[test]
fn long_detail_wraps_inside_the_preview() {
    for scale in [1.0, 2.0] {
        let mut h = stress(scale);
        h.press_key(Key::End);
        let viewport = preview_viewport(&h);
        let body = label_in(&h, viewport);
        let text = body.text.expect("detail");
        assert!(text.starts_with("Stress clipboard snippet"));
        assert!(body.rect[3] >= 2.0 * body.text_style.expect("detail style").line_height);
    }
}

#[test]
fn unbroken_detail_scrolls_independently_for_each_entry() {
    let mut h = stress(2.0);
    h.trigger_event(
        "clipboard.changed",
        serde_json::json!({"entries": [
            {"id": "url", "text": "w".repeat(1100)},
            {"id": "next", "text": "second entry ".repeat(90)}
        ]}),
    );
    let [x, y, w, height] = preview_viewport(&h);
    let body = rect(&h, "preview-text-body");
    assert!(body[2] <= w && body[3] > height);
    let actions = rect(&h, "preview-actions");
    assert!(inside(actions, rect(&h, "preview-pane")));
    h.scroll_point(x + w / 2.0, y + height / 2.0, 0.0, -5000.0);
    let [_, top, _, size] = rect(&h, "preview-text-body");
    assert!(top + size <= y + height + 0.5);
    assert_eq!(actions, rect(&h, "preview-actions"));

    h.press_key(Key::Down);
    let next = rect(&h, "preview-text-body");
    let viewport = preview_viewport(&h);
    assert!(next[3] > viewport[3]);
    assert!(
        (next[1] - viewport[1]).abs() < 0.5,
        "{next:?} in {viewport:?}"
    );
    let text = label_in(&h, next).text.expect("second detail");
    assert!(text.starts_with("second entry"));
}

#[test]
fn unmatched_query_stays_in_the_search_field() {
    for scale in [1.0, 2.0] {
        let mut h = stress(scale);
        h.press_key(Key::Text("z".repeat(92)));
        let search = rect(&h, "search-query");
        assert!(inside(search, rect(&h, "search-bar")));
        let query = label_in(&h, search).text.expect("search query");
        assert!(query.starts_with("zzz"));
        let empty = rect(&h, "empty");
        assert!(inside(rect(&h, "empty-label"), empty));
        let message = label_in(&h, rect(&h, "empty-label"));
        assert!(message.text.expect("no matches").starts_with("No "));

        assert!(h.click_key(&key("clear-btn")));
        let bar = rect(&h, "search-bar");
        for name in ["search-query", "search-clear", "match-count"] {
            assert!(inside(rect(&h, name), bar), "{name} outside {bar:?}");
        }
    }
}
