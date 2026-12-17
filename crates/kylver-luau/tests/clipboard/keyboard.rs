// SPDX-License-Identifier: MIT

use super::*;

#[track_caller]
fn press_key(mgr: &mut ExtensionManager, key: &str) {
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": key })));
}

#[test]
fn pinned_first_ordering_fuzzy_search_ranking_and_utf8_detail_capping() {
    let long_multibyte = format!("{}🦀END", "あ".repeat(1300));
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("subseq", "k_y_l_v_e_r fuzzy", false),
        text_entry("substr", "hello kylver workspace", false),
        text_entry("prefix", "kylver shell config", false),
        text_entry("exact", "kylver", false),
        text_entry("pinned_prefix", "kylver pinned note", true),
        text_entry("pinned_other", "alpha\x07\r\nsecond\tline\nthird", true),
        text_entry("long_utf8", &long_multibyte, false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);

    check_pinned_first(&mut mgr, &ctx);

    // Inspect long UTF-8 entry in detail pane: must truncate cleanly at 1200 chars + ellipsis.
    press_key(&mut mgr, "End");
    let end_tree = render_modal(&mut mgr, &ctx);
    let Some(detail_body) = text_at_key(&end_tree, "clipboard-preview-text-body") else {
        panic!("expected detail preview text body");
    };
    assert!(
        detail_body.ends_with('…'),
        "long detail text must end with ellipsis"
    );
    assert_eq!(
        detail_body.chars().count(),
        1201,
        "detail text must be capped to 1200 UTF-8 chars plus ellipsis"
    );

    // Type "kylver" to verify fuzzy search ranking:
    // exact (220) > pinned_prefix (160+25=185) > prefix (160) > substr (140-7=133) > subseq (<40).
    for ch in "kylver".chars() {
        assert!(mgr.on_modal_key(
            "kylver.clipboard",
            json!({ "key": ch.to_string(), "text": ch.to_string() })
        ));
    }
    let search_tree = render_modal(&mut mgr, &ctx);
    let ranked = rendered_row_ids(&search_tree);
    assert_eq!(
        ranked,
        vec!["exact", "pinned_prefix", "prefix", "substr", "subseq"],
        "fuzzy search must rank exact > pinned+prefix > prefix > contiguous substring > subsequence"
    );
    assert_eq!(
        text_at_key(&search_tree, "clipboard-match-count"),
        Some("5 / 7")
    );
}

fn check_pinned_first(mgr: &mut ExtensionManager, ctx: &ModalCtx) {
    // Empty query: pinned entries strictly come first in stable order.
    let tree = render_modal(mgr, ctx);
    let ids = rendered_row_ids(&tree);
    assert_eq!(
        ids,
        vec![
            "pinned_prefix",
            "pinned_other",
            "subseq",
            "substr",
            "prefix",
            "exact",
            "long_utf8",
        ],
        "empty query must preserve pinned-first ordering"
    );
    assert_eq!(text_at_key(&tree, "clipboard-match-count"), Some("7 / 7"));
    check_pin_badge(&tree, "clipboard-row-pin-badge:pinned_prefix");
    assert_eq!(
        text_at_key(&tree, "clipboard-row-preview:pinned_other"),
        Some("alpha ↵ second line"),
        "control chars and newlines must collapse into clean 2-line preview"
    );
}

fn check_pin_badge(tree: &ViewNode, key: &str) {
    assert_eq!(text_at_key(tree, key), Some("󰐃"));
}

#[test]
fn pin_unpin_and_delete_via_keyboard_and_inline_buttons() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("e1", "first item", false),
        text_entry("e2", "second item", false),
        text_entry("e3", "third item", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = open_modal(&mut mgr);
    bridge.clear_logs();

    // Navigate with Ctrl+J to e2, then Ctrl+P to pin it.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "j", "ctrl": true })));
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "p", "ctrl": true })));

    let calls = bridge.service_calls();
    assert!(
        calls.iter().any(|(dom, m, p)| {
            *dom == ServiceDomain::Clipboard && m == "toggle_pin" && p == &json!({ "id": "e2" })
        }),
        "Ctrl+P must call shell.clipboard.toggle_pin('e2'), got {calls:?}"
    );

    let after_pin = render_modal(&mut mgr, &ctx);
    assert_eq!(rendered_row_ids(&after_pin), vec!["e2", "e1", "e3"]);
    check_pin_badge(&after_pin, "clipboard-row-pin-badge:e2");

    // Inline button toggle_pin on e3 pins e3 as well.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "toggle_pin", json!({ "id": "e3" })) {
        panic!("toggle_pin action failed: {err}");
    }
    let after_btn_pin = render_modal(&mut mgr, &ctx);
    assert_eq!(rendered_row_ids(&after_btn_pin), vec!["e2", "e3", "e1"]);

    // Navigate to e2 (Home), press Delete to remove it.
    press_key(&mut mgr, "Home");
    press_key(&mut mgr, "Delete");
    let after_del = render_modal(&mut mgr, &ctx);
    assert_eq!(rendered_row_ids(&after_del), vec!["e3", "e1"]);
    assert!(
        bridge.service_calls().iter().any(|(dom, m, p)| {
            *dom == ServiceDomain::Clipboard && m == "delete" && p == &json!("e2")
        }),
        "Delete key must call shell.clipboard.delete('e2')"
    );

    // Inline delete button removes e1.
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "delete_entry", json!({ "id": "e1" }))
    {
        panic!("delete_entry action failed: {err}");
    }
    let after_btn_del = render_modal(&mut mgr, &ctx);
    assert_eq!(rendered_row_ids(&after_btn_del), vec!["e3"]);
}

#[test]
fn enter_copy_and_close_utf8_backspace_and_escape_state_machine() {
    let bridge = Arc::new(ClipboardMockBridge::new(vec![
        text_entry("a1", "alpha note", false),
        text_entry("b2", "café🦀 latte", false),
    ]));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let _ctx = open_modal(&mut mgr);
    bridge.clear_logs();

    check_utf8_backspace(&mut mgr);
    check_escape_sequence(&mut mgr, &bridge);
    check_copy_on_enter(&mut mgr, &bridge);
}

fn check_utf8_backspace(mgr: &mut ExtensionManager) {
    // Type multi-byte UTF-8 text and test UTF-8-safe Backspace.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "c", "text": "café🦀" })));
    assert_eq!(
        ipc_status(mgr, "kylver.clipboard")["query"],
        json!("café🦀")
    );
    press_key(mgr, "Backspace");
    assert_eq!(ipc_status(mgr, "kylver.clipboard")["query"], json!("café"));
    press_key(mgr, "Backspace");
    assert_eq!(ipc_status(mgr, "kylver.clipboard")["query"], json!("caf"));
}

fn check_escape_sequence(mgr: &mut ExtensionManager, bridge: &ClipboardMockBridge) {
    // Arm clear_confirm while query is non-empty -> 3-step Escape:
    // 1st Escape: disarms clear_confirm
    // 2nd Escape: clears query
    // 3rd Escape: closes modal with reason "escape"
    if let Err(err) = mgr.dispatch_action("kylver.clipboard", "clear", Value::Null) {
        panic!("clear arm failed: {err}");
    }
    press_key(mgr, "Escape");
    assert_eq!(
        ipc_status(mgr, "kylver.clipboard")["clear_confirm"],
        json!(false)
    );
    assert_eq!(ipc_status(mgr, "kylver.clipboard")["query"], json!("caf"));
    assert!(bridge.ui_commands().is_empty());

    press_key(mgr, "Escape");
    assert_eq!(ipc_status(mgr, "kylver.clipboard")["query"], json!(""));
    assert!(bridge.ui_commands().is_empty());

    press_key(mgr, "Escape");
    assert!(
        bridge.ui_commands().iter().any(|cmd| matches!(
            cmd,
            UiCommand::CloseModal { modal_id, reason }
                if modal_id.as_deref() == Some("kylver.clipboard")
                    && reason.as_deref() == Some("escape")
        )),
        "clean Escape must close modal with reason 'escape', got {:?}",
        bridge.ui_commands()
    );
}

fn check_copy_on_enter(mgr: &mut ExtensionManager, bridge: &ClipboardMockBridge) {
    // Re-open, select b2, press Enter -> copy_entry("b2") + close_modal("kylver.clipboard", "apply").
    bridge.clear_logs();
    let _ctx2 = open_modal(mgr);
    press_key(mgr, "ArrowDown");
    press_key(mgr, "Enter");

    assert!(
        bridge.service_calls().iter().any(|(d, m, p)| {
            *d == ServiceDomain::Clipboard && m == "copy" && p == &json!("b2")
        }),
        "Enter must invoke shell.clipboard.copy_entry('b2'), calls={:?}",
        bridge.service_calls()
    );
    assert!(
        bridge.ui_commands().iter().any(|cmd| matches!(
            cmd,
            UiCommand::CloseModal { modal_id, reason }
                if modal_id.as_deref() == Some("kylver.clipboard")
                    && reason.as_deref() == Some("apply")
        )),
        "Enter must close modal with reason 'apply', cmds={:?}",
        bridge.ui_commands()
    );
}
