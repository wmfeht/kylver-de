// SPDX-License-Identifier: MIT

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
    format!("clipboard-{name}")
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
        let center_y = |r: [f32; 4]| r[1] + r[3] * 0.5;
        assert!(
            (center_y(outer) - center_y(text.rect)).abs() < 1.0,
            "{label} vertical center mismatch"
        );
        // For buttons with a leading icon, the icon + gap + text group is centered.
        let center_x = |r: [f32; 4]| r[0] + r[2] * 0.5;
        assert!(
            (center_x(outer) - center_x(text.rect)).abs() < 14.0,
            "{label} horizontal center drifted too far"
        );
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

fn element(h: &HeadlessHarness, name: &str) -> ElementInfo {
    let target = key(name);
    h.elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(target.as_str()))
        .unwrap_or_else(|| panic!("missing {name}"))
}

fn fill_of(h: &HeadlessHarness, name: &str) -> rune::Color {
    element(h, name).fill
}

#[test]
fn clear_confirmation_leaves_room_for_search_and_count() {
    for scale in [1.0, 2.0] {
        let mut h = clipboard(FixtureProfile::Rich, scale, (1440.0, 900.0));
        assert!(h.click_key(&key("clear-btn")));
        check_buttons(
            &h,
            "clear-confirm-bar",
            &[
                ("clear-cancel-btn", "Cancel"),
                ("clear-btn", "Clear 2 unpinned"),
                ("clear-all-btn", "Delete all 3, including 1 pin"),
            ],
        );
        let safe_fill = fill_of(&h, "clear-btn");
        let danger_fill = fill_of(&h, "clear-all-btn");
        assert_ne!(safe_fill, danger_fill);
        assert!(
            danger_fill.r > danger_fill.g && danger_fill.r > danger_fill.b,
            "expected red danger fill on clear-all-btn, got {danger_fill:?}"
        );
        let search = rect(&h, "search-bar");
        assert!(inside(rect(&h, "match-count"), search));
        assert!(rect(&h, "search-query")[2] > 180.0);
        assert!(inside(rect(&h, "footer-hint"), rect(&h, "footer")));
        let footer_text = label_in(&h, rect(&h, "footer-hint")).text.expect("hint");
        assert_eq!(
            footer_text,
            "Enter: Clear 2 unpinned · Red deletes all 3 (1 pin) · Esc: Cancel"
        );
        let count = h.hub().clipboard().list().len();
        assert!(h.click_key(&key("clear-cancel-btn")));
        assert!(h.element_rect(&key("clear-cancel-btn")).is_none());
        assert!(h.element_rect(&key("clear-all-btn")).is_none());
        check_buttons(&h, "header", &[("clear-btn", "Clear history")]);
        assert_eq!(h.hub().clipboard().list().len(), count);
        assert!(h.click_key(&key("preview-delete-btn")));
        assert_eq!(h.hub().clipboard().list().len(), count - 1);
    }
}

#[test]
fn clear_confirmation_scope_actions_for_zero_one_and_several_pins() {
    // One pin + two unpinned (exact #387 reproduction case).
    let mut h = clipboard(FixtureProfile::Minimal, 1.0, (1440.0, 900.0));
    let _ = h.hub().clipboard().record_text("pinned", &["text/plain"]);
    let pinned_id = h.hub().clipboard().list()[0].id.clone();
    let _ = h.hub().clipboard().set_pinned(&pinned_id, true);
    let _ = h.hub().clipboard().record_text("alpha", &["text/plain"]);
    let _ = h.hub().clipboard().record_text("beta", &["text/plain"]);
    h.trigger_event("clipboard.changed", serde_json::Value::Null);
    assert!(h.click_key(&key("clear-btn")));
    check_buttons(
        &h,
        "clear-confirm-bar",
        &[
            ("clear-cancel-btn", "Cancel"),
            ("clear-btn", "Clear 2 unpinned"),
            ("clear-all-btn", "Delete all 3, including 1 pin"),
        ],
    );
    // Escape preserves everything and keeps the modal open.
    h.press_key(Key::Escape);
    assert!(h.element_rect(CARD).is_some());
    assert_eq!(h.hub().clipboard().list().len(), 3);
    // Enter executes the narrower scope (preserves the pinned item).
    assert!(h.click_key(&key("clear-btn")));
    h.press_key(Key::Enter);
    let remaining = h.hub().clipboard().list();
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].pinned);

    // Zero pins: single danger confirmation deletes all.
    let _ = h.hub().clipboard().clear_with_options(true);
    let _ = h.hub().clipboard().record_text("a", &["text/plain"]);
    let _ = h.hub().clipboard().record_text("b", &["text/plain"]);
    h.trigger_event("clipboard.changed", serde_json::Value::Null);
    assert!(h.click_key(&key("clear-btn")));
    check_buttons(
        &h,
        "clear-confirm-bar",
        &[
            ("clear-cancel-btn", "Cancel"),
            ("clear-btn", "Delete all 2"),
        ],
    );
    let danger_only = fill_of(&h, "clear-btn");
    assert!(danger_only.r > danger_only.g && danger_only.r > danger_only.b);
    assert!(h.click_key(&key("clear-btn")));
    assert!(h.hub().clipboard().list().is_empty());

    // Several pins: pointer click on danger button deletes all including pins.
    for (text, pinned) in [("p1", true), ("p2", true), ("u1", false), ("u2", false)] {
        let entry = h
            .hub()
            .clipboard()
            .record_text(text, &["text/plain"])
            .expect("record fixture text")
            .expect("fixture entry");
        if pinned {
            let _ = h.hub().clipboard().set_pinned(&entry.id, true);
        }
    }
    h.trigger_event("clipboard.changed", serde_json::Value::Null);
    assert!(h.click_key(&key("clear-btn")));
    check_buttons(
        &h,
        "clear-confirm-bar",
        &[
            ("clear-cancel-btn", "Cancel"),
            ("clear-btn", "Clear 2 unpinned"),
            ("clear-all-btn", "Delete all 4, including 2 pins"),
        ],
    );
    assert!(h.click_key(&key("clear-all-btn")));
    assert!(h.hub().clipboard().list().is_empty());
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
        assert_eq!(
            label_in(&h, rect(&h, "clear-btn")).text.as_deref(),
            Some("Clear 2 unpinned")
        );
        assert_eq!(
            label_in(&h, rect(&h, "clear-all-btn")).text.as_deref(),
            Some("Delete all 3, including 1 pin")
        );
        let safe = rect(&h, "clear-btn");
        let danger = rect(&h, "clear-all-btn");
        let separate = safe[0] + safe[2] <= danger[0] + 0.5
            || danger[0] + danger[2] <= safe[0] + 0.5
            || safe[1] + safe[3] <= danger[1] + 0.5
            || danger[1] + danger[3] <= safe[1] + 0.5;
        assert!(separate, "clear buttons overlap: {safe:?} vs {danger:?}");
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
    let _ = h.hub().clipboard().clear_with_options(true);
    let _ = h
        .hub()
        .clipboard()
        .record_text(&"second entry ".repeat(90), &["text/plain"]);
    let _ = h
        .hub()
        .clipboard()
        .record_text(&"w".repeat(1100), &["text/plain"]);
    h.settle();
    h.press_key(Key::Home);
    let [x, y, w, height] = preview_viewport(&h);
    let body = rect(&h, "preview-text-body");
    assert!(
        body[2] <= w && body[3] > height,
        "body={body:?} viewport=[{x}, {y}, {w}, {height}]"
    );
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

fn paste_actions(h: &HeadlessHarness) -> Vec<(u64, String)> {
    h.telemetry()["dispatched_actions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| a.get("kind").and_then(serde_json::Value::as_str) == Some("PasteToWindow"))
        .map(|a| {
            let wid = a
                .get("window_id")
                .and_then(serde_json::Value::as_u64)
                .expect("window_id");
            let eid = a
                .get("entry_id")
                .and_then(serde_json::Value::as_str)
                .expect("entry_id")
                .to_owned();
            (wid, eid)
        })
        .collect()
}

fn seed_ten_entries(h: &mut HeadlessHarness) -> Vec<(String, String)> {
    let _ = h.hub().clipboard().clear_with_options(true);
    let mut out = Vec::new();
    for i in 1..=10 {
        let text = match i {
            3 => "https://kylver.dev/docs/extensions".to_owned(),
            8 => "http://localhost:8080/status".to_owned(),
            _ => format!("fixture entry {i:02}"),
        };
        let entry = h
            .hub()
            .clipboard()
            .record_text(&text, &["text/plain"])
            .expect("record")
            .expect("entry");
        out.push((entry.id, text));
    }
    h.trigger_event("clipboard.changed", serde_json::Value::Null);
    out
}

fn second_http_row_and_text(h: &HeadlessHarness) -> (String, String) {
    let rows_prefix = key("row:");
    let mut row_keys: Vec<String> = h
        .elements()
        .into_iter()
        .filter_map(|el| {
            let k = el.key?;
            (!el.exiting && k.starts_with(&rows_prefix)).then_some(k)
        })
        .collect();
    row_keys.sort();
    assert_eq!(row_keys.len(), 2);
    let second_key = row_keys[1].clone();
    let second_id = second_key
        .split_once("clipboard-row:")
        .and_then(|(_, rest)| rest.split_once(':'))
        .map(|(_, id)| id.to_owned())
        .expect("row id");
    let expected_text = h
        .hub()
        .clipboard()
        .list()
        .into_iter()
        .find(|e| e.id == second_id)
        .and_then(|e| e.text)
        .expect("second text");
    (second_key, expected_text)
}

#[test]
fn filtered_row_click_pastes_clicked_entry_once_and_clear_restores_ten() {
    let mut h = clipboard(FixtureProfile::Rich, 1.0, (1440.0, 900.0));
    let seeded = seed_ten_entries(&mut h);
    let target_window = h
        .hub()
        .snapshot()
        .compositor
        .raw()
        .focused_window_id
        .expect("focused fixture window");
    assert_eq!(
        seeded
            .iter()
            .filter(|(_, text)| text.contains("http"))
            .count(),
        2
    );

    // Filter to the two http entries, highlight the second via arrow, then clear & restore all 10.
    h.press_key(Key::Text("http".to_owned()));
    assert_eq!(
        label_in(&h, rect(&h, "match-count")).text.as_deref(),
        Some("2 matches")
    );
    h.press_key(Key::Down);
    assert!(paste_actions(&h).is_empty(), "arrow must not paste");
    assert!(h.click_key(&key("search-clear")));
    assert_eq!(
        label_in(&h, rect(&h, "match-count")).text.as_deref(),
        Some("10 items")
    );

    // Non-pasting actions: Copy, Pin, Remove, Clear arm+cancel.
    assert!(h.click_key(&key("preview-copy-btn")));
    assert!(h.element_rect(CARD).is_some(), "Copy keeps picker open");
    assert!(h.click_key(&key("preview-pin-btn")));
    assert!(h.click_key(&key("clear-btn")));
    assert!(h.click_key(&key("clear-cancel-btn")));
    assert!(
        paste_actions(&h).is_empty(),
        "Copy, Pin, and Clear cancel must never paste"
    );

    // Filter again, highlight first row, click DIFFERENT row (second) -> pastes clicked row once.
    h.press_key(Key::Text("http".to_owned()));
    let (second_key, expected_text) = second_http_row_and_text(&h);

    let mut receiving_field: Vec<String> = Vec::new();
    assert!(h.click_key(&second_key));
    for (wid, eid) in paste_actions(&h) {
        if wid == target_window {
            let text = h
                .hub()
                .clipboard()
                .list()
                .into_iter()
                .find(|e| e.id == eid)
                .and_then(|e| e.text)
                .expect("pasted entry text");
            receiving_field.push(text);
        }
    }
    assert_eq!(receiving_field, vec![expected_text]);
    assert!(
        h.element_rect(CARD).is_none(),
        "clicking a result row closes picker"
    );
}

#[test]
fn disappeared_target_window_cancels_paste_cleanly() {
    let mut h = clipboard(FixtureProfile::Rich, 1.0, (1440.0, 900.0));
    let mut comp = h.hub().snapshot().compositor.raw().clone();
    let original_id = comp.focused_window_id.expect("focused window");
    comp.windows.retain(|w| w.id != original_id);
    comp.focused_window_id = comp.windows.first().map(|w| w.id);
    h.hub().update_compositor_snapshot(comp);

    let first_row = h
        .elements()
        .into_iter()
        .find_map(|el| {
            let k = el.key?;
            (!el.exiting && k.starts_with(&key("row:1:"))).then_some(k)
        })
        .expect("first row");
    assert!(h.click_key(&first_row));
    assert!(
        paste_actions(&h).is_empty(),
        "paste must be cancelled when original target window disappears"
    );
    assert!(h.element_rect(CARD).is_none());
}

#[test]
fn rounded_inter_and_square_firacode_keep_controls_aligned_without_clipping() {
    let mut h = clipboard(FixtureProfile::Rich, 1.0, (1440.0, 900.0));
    h.hub()
        .apply_theme_toml("roundness = 1.0\n")
        .expect("rounded mode");
    h.advance(std::time::Duration::from_millis(50));
    h.press_key(Key::Text("http".to_owned()));
    let card = h.element_rect(CARD).expect("card");
    for name in [
        "header",
        "search-focus",
        "search-bar",
        "preview-pane",
        "preview-actions",
        "footer",
    ] {
        assert!(inside(rect(&h, name), card), "rounded: {name} outside card");
    }
    assert!(
        element(&h, "search-bar").radius > 0.0,
        "rounded theme should have positive corner radius"
    );

    // Switch to square corners and FiraCode Nerd Font Propo.
    let _ = h.hub().apply_theme_toml(
        "roundness = 0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\n",
    );
    h.set_font_families("FiraCode Nerd Font Propo", "FiraCode Nerd Font Propo");
    h.advance(std::time::Duration::from_millis(50));
    let card_sq = h.element_rect(CARD).expect("square card");
    for name in [
        "header",
        "search-focus",
        "search-bar",
        "preview-pane",
        "preview-actions",
        "footer",
    ] {
        assert!(
            inside(rect(&h, name), card_sq),
            "square: {name} outside card"
        );
    }
    assert_eq!(
        element(&h, "search-bar").radius,
        0.0,
        "square mode must report 0 radius on search bar"
    );
    assert_eq!(
        element(&h, "preview-copy-btn").radius,
        0.0,
        "square mode must report 0 radius on Copy button"
    );
}
