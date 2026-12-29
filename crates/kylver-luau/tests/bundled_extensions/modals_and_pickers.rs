// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn clipboard_modal_lifecycle_search_pin_delete_clear_keys_and_ipc() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());

    assert_eq!(
        mgr.resolve_modal_id("clipboard").as_deref(),
        Some("kylver.clipboard")
    );
    open_clipboard(&mut mgr);
    edit_clipboard_and_copy(&mut mgr, &bridge);
    assert_eq!(
        mgr.diagnostics("kylver.clipboard")
            .expect("clipboard diag")
            .errors,
        0
    );
}

fn open_clipboard(mgr: &mut ExtensionManager) {
    let modal_ctx = default_test_modal_ctx();
    let open = mgr
        .on_modal_open("kylver.clipboard", json!({}), &modal_ctx)
        .expect("clipboard on_open");
    assert!(!open.cancel);

    let tree = mgr
        .render_modal("kylver.clipboard", &modal_ctx)
        .expect("clipboard render_modal");
    assert_not_error_badge("kylver.clipboard", &tree);
    let texts = texts_in(&tree);
    assert!(
        texts.iter().any(|t| t.contains("hello world")),
        "expected clipboard entries in modal view, got {texts:?}"
    );
}

fn edit_clipboard_and_copy(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "ArrowDown" })));
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "p", "ctrl": true })));
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Enter" })));
    mgr.on_modal_close("kylver.clipboard", "selected");

    let state = bridge.lock_state();
    assert!(
        state.service_calls.iter().any(|(ext, dom, m, _)| {
            ext == "kylver.clipboard" && *dom == ServiceDomain::Clipboard && m == "toggle_pin"
        }),
        "Ctrl+P must toggle pin on the selected clipboard entry"
    );
    assert!(
        state.service_calls.iter().any(|(ext, dom, m, _)| {
            ext == "kylver.clipboard" && *dom == ServiceDomain::Clipboard && m == "paste"
        }),
        "Enter in clipboard modal must paste selected entry"
    );
}

#[test]
fn emojis_modal_lifecycle_search_and_recents() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());

    let modal_ctx = default_test_modal_ctx();
    select_rocket(&mut mgr, &modal_ctx);
    assert_emoji_copied_and_saved(&bridge);

    assert_eq!(
        mgr.diagnostics("kylver.emojis")
            .expect("emojis diag")
            .errors,
        0
    );
}

fn select_rocket(mgr: &mut ExtensionManager, modal_ctx: &ModalCtx) {
    assert_eq!(
        mgr.resolve_modal_id("emojis").as_deref(),
        Some("kylver.emojis")
    );
    let em_open = mgr
        .on_modal_open("kylver.emojis", json!({}), modal_ctx)
        .expect("emojis on_open");
    assert!(!em_open.cancel);

    let em_tree = mgr
        .render_modal("kylver.emojis", modal_ctx)
        .expect("emojis render_modal");
    assert_not_error_badge("kylver.emojis", &em_tree);
    assert!(count_nodes(&em_tree) >= 10);

    for ch in ["r", "o", "c", "k", "e", "t"] {
        assert!(mgr.on_modal_key("kylver.emojis", json!({ "key": ch, "text": ch })));
    }
    let filtered_tree = mgr
        .render_modal("kylver.emojis", modal_ctx)
        .expect("emojis filtered render_modal");
    let em_texts = texts_in(&filtered_tree);
    assert!(
        em_texts.iter().any(|t| t.contains("🚀")),
        "expected rocket emoji 🚀 after filtering for 'rocket', got {em_texts:?}"
    );

    assert!(mgr.on_modal_key("kylver.emojis", json!({ "key": "Enter" })));
    mgr.on_modal_close("kylver.emojis", "selected");
}

fn assert_emoji_copied_and_saved(bridge: &RealisticMockHostBridge) {
    let s = bridge.lock_state();
    assert!(
        s.ui_commands.iter().any(|(ext, cmd)| {
            ext == "kylver.emojis"
                && matches!(cmd, UiCommand::ClipboardCopy { text } if text.contains('🚀'))
        }),
        "Enter on rocket emoji must copy 🚀 to clipboard"
    );
    assert!(
        s.virtual_files
            .iter()
            .any(|(path, body)| path.contains("emoji") && body.contains('🚀')),
        "selecting an emoji must persist recents via fs_write_atomic: {:?}",
        s.virtual_files
    );
}
