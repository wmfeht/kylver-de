// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn wallpaper_picker_modal_renders_carousel_and_applies_selection() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    let load_errors = mgr.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "bundled extensions must load cleanly: {load_errors:?}"
    );

    assert_eq!(
        mgr.resolve_modal_id("picker.wallpaper").as_deref(),
        Some("kylver.wallpaper-picker")
    );

    open_wallpaper_carousel(&mut mgr);
    apply_second_wallpaper(&mut mgr);
    assert_wallpaper_applied(&bridge);
}

fn wallpaper_context() -> ModalCtx {
    ModalCtx {
        corner_radius: 8.0,
        ..default_test_modal_ctx()
    }
}

fn open_wallpaper_carousel(mgr: &mut ExtensionManager) {
    let modal_ctx = wallpaper_context();

    let open = mgr
        .on_modal_open("kylver.wallpaper-picker", json!({}), &modal_ctx)
        .expect("wallpaper picker on_open");
    assert!(!open.cancel);

    let modal_tree = mgr
        .render_modal("kylver.wallpaper-picker", &modal_ctx)
        .expect("wallpaper picker render_modal");
    assert!(count_nodes(&modal_tree) >= 4);
}

fn apply_second_wallpaper(mgr: &mut ExtensionManager) {
    // ArrowRight moves selection to the second wallpaper, Enter applies it & closes modal.
    assert!(mgr.on_modal_key("kylver.wallpaper-picker", json!({ "key": "ArrowRight" })));
    assert!(mgr.on_modal_key("kylver.wallpaper-picker", json!({ "key": "Enter" })));
}

fn assert_wallpaper_applied(bridge: &RealisticMockHostBridge) {
    let state = bridge.lock_state();
    assert!(
        state.service_calls.iter().any(|(ext, dom, method, _)| {
            ext == "kylver.wallpaper-picker"
                && *dom == ServiceDomain::Theme
                && method == "set_background"
        }),
        "Enter must invoke shell.theme.set_background; calls={:?}",
        state.service_calls
    );
    assert!(
        state.ui_commands.iter().any(|(ext, cmd)| {
            ext == "kylver.wallpaper-picker"
                && matches!(cmd, UiCommand::CloseModal { modal_id, .. } if modal_id.as_deref() == Some("kylver.wallpaper-picker"))
        }),
        "Enter must close modal; ui_commands={:?}",
        state.ui_commands
    );
}

#[test]
fn wallpaper_picker_timer_failure_activates_immediate_direct_fallback() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    bridge
        .fail_timers
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let mut mgr = bundled_manager(bridge.clone());
    let load_errors = mgr.discover_and_load();
    assert!(
        load_errors.is_empty(),
        "bundled extensions must load cleanly: {load_errors:?}"
    );
    let modal_ctx = wallpaper_context();

    // Must not throw `attempt to call a nil value` when `shell.timer.after_ms` fails on open,
    // and must immediately enable direct image fallback for the >1 MiB unthumbnailed wallpaper.
    let open = mgr
        .on_modal_open("kylver.wallpaper-picker", json!({}), &modal_ctx)
        .expect("wallpaper picker on_open must succeed even when timer scheduling fails");
    assert!(!open.cancel);

    let modal_tree = mgr
        .render_modal("kylver.wallpaper-picker", &modal_ctx)
        .expect("wallpaper picker render_modal");
    let mut sources = Vec::new();
    collect_image_sources(&modal_tree, &mut sources);
    assert!(
        sources.contains(&"/home/tester/.config/kylver/wallpapers/02-ridge.webp"),
        "timer-failure fallback must immediately render >1 MiB wallpaper directly, got sources={sources:?}"
    );
}

#[test]
fn wallpaper_picker_renders_mode_switch_and_targets_opened_monitor() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());

    let modal_ctx = ModalCtx {
        monitor_name: "DP-2".to_owned(),
        corner_radius: 8.0,
        ..default_test_modal_ctx()
    };
    let open = mgr
        .on_modal_open("kylver.wallpaper-picker", json!({}), &modal_ctx)
        .expect("open picker");
    assert!(!open.cancel);

    let tree = mgr
        .render_modal("kylver.wallpaper-picker", &modal_ctx)
        .expect("render picker");
    let mut keys = Vec::new();
    collect_node_keys(&tree, &mut keys);
    assert!(keys.contains(&"wp-mode:same"), "keys={keys:?}");
    assert!(keys.contains(&"wp-mode:per-monitor"), "keys={keys:?}");
    assert!(keys.contains(&"wp-mode:span"), "keys={keys:?}");

    mgr.on_action(
        "kylver.wallpaper-picker",
        "set_mode",
        json!({ "mode": "per-monitor" }),
    )
    .expect("set_mode action");
    assert!(mgr.on_modal_key("kylver.wallpaper-picker", json!({ "key": "Enter" })));

    let state = bridge.lock_state();
    assert!(
        state
            .service_calls
            .iter()
            .any(|(ext, dom, method, params)| {
                ext == "kylver.wallpaper-picker"
                    && *dom == ServiceDomain::Theme
                    && method == "set_wallpaper_mode"
                    && params.to_string().contains("per-monitor")
            })
    );
    assert!(
        state
            .service_calls
            .iter()
            .any(|(ext, dom, method, params)| {
                ext == "kylver.wallpaper-picker"
                    && *dom == ServiceDomain::Theme
                    && method == "set_background"
                    && params.to_string().contains("DP-2")
                    && params.to_string().contains("per-monitor")
            })
    );
}

fn collect_node_keys<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    let key = match node {
        ViewNode::Box { props, .. }
        | ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Button { props, .. } => props.events.key.as_deref(),
        _ => None,
    };
    if let Some(k) = key {
        out.push(k);
    }
    match node {
        ViewNode::Box { children, .. }
        | ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. } => {
            for child in children {
                collect_node_keys(child, out);
            }
        }
        _ => {}
    }
}

fn collect_image_sources<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Image { source, .. } => out.push(source.as_str()),
        ViewNode::Box { children, .. }
        | ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. } => {
            for child in children {
                collect_image_sources(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn clipboard_modal_lifecycle_search_pin_delete_clear_keys_and_ipc() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());
    open_clipboard(&mut mgr);
    edit_clipboard_and_copy(&mut mgr, &bridge);
    // Clear unpinned via IPC / event sync and close cleanly.
    let ipc_res = mgr
        .on_ipc("kylver.clipboard", "status", Vec::new())
        .expect("clipboard ipc status");
    assert!(ipc_res.is_object());

    let entries = Value::Array(bridge.lock_state().clipboard_entries.clone());
    let _ = mgr.deliver_event("clipboard.changed", entries);
    mgr.on_modal_close("kylver.clipboard", "applied");
    assert_eq!(
        mgr.diagnostics("kylver.clipboard")
            .expect("clipboard diag")
            .errors,
        0
    );
}

fn open_clipboard(mgr: &mut ExtensionManager) {
    assert_eq!(
        mgr.resolve_modal_id("clipboard").as_deref(),
        Some("kylver.clipboard")
    );

    let modal_ctx = default_test_modal_ctx();
    let open = mgr
        .on_modal_open("kylver.clipboard", json!({}), &modal_ctx)
        .expect("clipboard on_modal_open");
    assert!(!open.cancel);

    let modal_tree = mgr
        .render_modal("kylver.clipboard", &modal_ctx)
        .expect("clipboard render_modal");
    assert_not_error_badge("kylver.clipboard", &modal_tree);
    let texts = texts_in(&modal_tree);
    assert!(
        texts.iter().any(|t| t.contains("cargo test --workspace"))
            && texts
                .iter()
                .any(|t| t.contains("https://kylver.dev/docs/extensions")),
        "expected pinned and unpinned text entries in clipboard modal, got {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains("1920")),
        "expected PNG image dimensions in clipboard modal, got {texts:?}"
    );
}

fn edit_clipboard_and_copy(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    // Keyboard navigation + pin toggle + copy-and-close via Enter.
    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "ArrowDown" })));
    mgr.dispatch_action(
        "kylver.clipboard",
        "toggle_pin",
        json!({ "id": "clip-txt-2" }),
    )
    .expect("toggle_pin");
    mgr.dispatch_action(
        "kylver.clipboard",
        "delete_entry",
        json!({ "id": "clip-img-3" }),
    )
    .expect("delete_entry");
    assert_eq!(bridge.lock_state().clipboard_entries.len(), 2);

    assert!(mgr.on_modal_key("kylver.clipboard", json!({ "key": "Enter" })));
    assert!(
        bridge
            .lock_state()
            .service_calls
            .iter()
            .any(|(ext, dom, m, _)| {
                ext == "kylver.clipboard" && *dom == ServiceDomain::Clipboard && m == "paste"
            }),
        "Enter in clipboard modal must paste selected entry"
    );
}

#[test]
fn theme_picker_and_emojis_modals_lifecycle_preview_revert_delete_and_recents() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge.clone());
    assert!(mgr.discover_and_load().is_empty());

    let modal_ctx = default_test_modal_ctx();
    open_theme_picker(&mut mgr, &modal_ctx);
    cancel_theme_preview(&mut mgr, &bridge);
    apply_theme(&mut mgr, &bridge, &modal_ctx);
    delete_custom_theme(&mut mgr, &bridge, &modal_ctx);
    select_rocket(&mut mgr, &modal_ctx);
    assert_emoji_copied_and_saved(&bridge);

    assert_eq!(
        mgr.diagnostics("kylver.theme-picker")
            .expect("theme-picker diag")
            .errors,
        0
    );
    assert_eq!(
        mgr.diagnostics("kylver.emojis")
            .expect("emojis diag")
            .errors,
        0
    );
}

fn open_theme_picker(mgr: &mut ExtensionManager, modal_ctx: &ModalCtx) {
    assert_eq!(
        mgr.resolve_modal_id("picker.theme").as_deref(),
        Some("kylver.theme-picker")
    );
    let tp_open = mgr
        .on_modal_open("kylver.theme-picker", json!({}), modal_ctx)
        .expect("theme-picker on_open");
    assert!(!tp_open.cancel);

    let tp_tree = mgr
        .render_modal("kylver.theme-picker", modal_ctx)
        .expect("theme-picker render_modal");
    assert_not_error_badge("kylver.theme-picker", &tp_tree);
    let tp_texts = texts_in(&tp_tree);
    assert!(
        tp_texts.iter().any(|t| t.contains("Tokyo Night")),
        "expected Tokyo Night in theme-picker modal, got {tp_texts:?}"
    );
}

fn cancel_theme_preview(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge) {
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert_eq!(
        bridge.lock_state().preview_theme.as_deref(),
        Some("everforest-light")
    );

    // Escape cancels and reverts preview back to active theme without mutating active_theme.
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Escape" })));
    mgr.on_modal_close("kylver.theme-picker", "escape");
    assert_eq!(bridge.lock_state().preview_theme, None);
    assert_eq!(bridge.lock_state().active_theme, "tokyo-night");
}

fn apply_theme(mgr: &mut ExtensionManager, bridge: &RealisticMockHostBridge, modal_ctx: &ModalCtx) {
    // Reopen, move to Everforest Light, press Enter to apply permanently.
    let _ = mgr
        .on_modal_open("kylver.theme-picker", json!({}), modal_ctx)
        .expect("theme-picker reopen");
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Enter" })));
    mgr.on_modal_close("kylver.theme-picker", "apply");
    assert_eq!(bridge.lock_state().active_theme, "everforest-light");
}

fn delete_custom_theme(
    mgr: &mut ExtensionManager,
    bridge: &RealisticMockHostBridge,
    modal_ctx: &ModalCtx,
) {
    // Reopen, move to custom deletable theme `my-neon`, confirm delete removes it.
    let _ = mgr
        .on_modal_open("kylver.theme-picker", json!({}), modal_ctx)
        .expect("theme-picker reopen for delete");
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "ArrowRight" })));
    assert!(mgr.on_modal_key("kylver.theme-picker", json!({ "key": "Delete" })));
    mgr.dispatch_action("kylver.theme-picker", "confirm_delete_apply", Value::Null)
        .expect("confirm_delete_apply");
    assert!(
        !bridge
            .lock_state()
            .themes
            .iter()
            .any(|t| t.get("slug").and_then(Value::as_str) == Some("my-neon")),
        "custom theme my-neon must be removed after confirm_delete_apply"
    );
    mgr.on_modal_close("kylver.theme-picker", "closed");
}

fn select_rocket(mgr: &mut ExtensionManager, modal_ctx: &ModalCtx) {
    // 2. kylver.emojis: loads real data/emojis/emojis.json via fs_exists/fs_read, filters by typing,
    //    copies selected emoji and persists recents via fs_write_atomic.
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
