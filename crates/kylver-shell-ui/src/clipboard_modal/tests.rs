// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kylver_services::{ClipboardEntry, ClipboardEntryType, ClipboardModalConfig, ServiceHub};
use kylver_shell_core::{
    ActiveModal, ActiveModalState, ShellAction, ShellDispatcher, SurfaceContext,
};
use serde_json::json;
use tempfile::TempDir;

use super::overlay::ClipboardModalOverlay;
use super::preview_cache::{PreviewCache, PreviewStatus};
use super::state::{
    ClipboardItemKind, ClipboardModalAction, ClipboardModalEffect, ClipboardModalState,
    build_text_preview, sanitize_detail_text, utf8_truncate,
};
use super::view_panes::split_highlight;
use super::{CLIPBOARD_COMMANDS, CLIPBOARD_MODAL_ID, clipboard_bar_widget, is_clipboard_modal_id};

fn base_entry(id: &str, entry_type: ClipboardEntryType, pinned: bool) -> ClipboardEntry {
    ClipboardEntry {
        id: id.to_owned(),
        entry_type,
        text: None,
        path: None,
        mime: None,
        captured_at: Some("1m ago".to_owned()),
        inode: None,
        generation: None,
        pinned,
        width: None,
        height: None,
        size_bytes: None,
    }
}

fn text_entry(id: &str, text: &str, pinned: bool) -> ClipboardEntry {
    ClipboardEntry {
        text: Some(text.to_owned()),
        mime: Some("text/plain".to_owned()),
        ..base_entry(id, ClipboardEntryType::Text, pinned)
    }
}

fn image_entry(id: &str, path: &str, pinned: bool) -> ClipboardEntry {
    ClipboardEntry {
        path: Some(path.to_owned()),
        mime: Some("image/png".to_owned()),
        width: Some(1280),
        height: Some(720),
        size_bytes: Some(24_576),
        ..base_entry(id, ClipboardEntryType::Image, pinned)
    }
}

#[test]
fn clipboard_modal_id_and_aliases_resolve() {
    for alias in CLIPBOARD_COMMANDS {
        assert!(is_clipboard_modal_id(alias), "expected alias: {alias}");
    }
    assert!(is_clipboard_modal_id("  CLIPBOARD-HISTORY  "));
    assert!(!is_clipboard_modal_id("kylver.emojis"));
    assert_eq!(CLIPBOARD_MODAL_ID, "kylver.clipboard");
}

#[test]
fn search_ranks_pinned_first_and_filters_fuzzy_matches() {
    let mut state = ClipboardModalState::default();
    let _ = state.reduce(ClipboardModalAction::Open {
        query: String::new(),
    });
    let _ = state.reduce(ClipboardModalAction::SyncEntries(vec![
        text_entry("u1", "first unpinned item", false),
        text_entry("p1", "pinned reference note", true),
        text_entry("u2", "https://kylver.dev/docs", false),
        text_entry("p2", "pinned alpha snippet", true),
    ]));
    assert_eq!(state.filtered.len(), 4);
    assert_eq!(state.filtered[0].id, "p1");
    assert_eq!(state.filtered[1].id, "p2");
    assert_eq!(state.filtered[2].id, "u1");
    assert_eq!(state.filtered[3].id, "u2");

    let _ = state.reduce(ClipboardModalAction::TypeText("kylv".to_owned()));
    assert_eq!(state.filtered.len(), 1);
    assert_eq!(state.filtered[0].id, "u2");

    let _ = state.reduce(ClipboardModalAction::ClearQuery);
    assert_eq!(state.filtered.len(), 4);
}

#[test]
fn image_path_sanitization_rejects_traversal_and_unsafe_paths() {
    let mut state = ClipboardModalState::default();
    let _ = state.reduce(ClipboardModalAction::Open {
        query: String::new(),
    });
    let _ = state.reduce(ClipboardModalAction::SyncEntries(vec![
        image_entry("ok", "/tmp/kylver-shot.png", false),
        image_entry("rel", "relative/shot.png", false),
        image_entry("trav", "/tmp/../etc/passwd", false),
        image_entry("ctrl", "/tmp/bad\nname.png", false),
        image_entry("slash", "//server/share/img.png", false),
        image_entry("bs", "/tmp/bad\\img.png", false),
        image_entry("uri", "file:///tmp/img.png", false),
    ]));
    assert_eq!(state.filtered.len(), 1);
    assert_eq!(state.filtered[0].id, "ok");
    assert_eq!(state.filtered[0].kind, ClipboardItemKind::Image);
}

#[test]
fn sync_entries_ignored_while_closed_and_max_visible_windows_selection() {
    let mut state = ClipboardModalState::default();
    let _ = state.reduce(ClipboardModalAction::SyncEntries(vec![text_entry(
        "x", "hello", false,
    )]));
    assert!(state.entries.is_empty());

    let _ = state.reduce(ClipboardModalAction::SyncConfig(ClipboardModalConfig {
        max_visible: 10,
        decode_max_px: 256,
    }));
    let _ = state.reduce(ClipboardModalAction::Open {
        query: String::new(),
    });
    let entries: Vec<_> = (0..30)
        .map(|i| text_entry(&format!("e{i}"), &format!("entry {i}"), false))
        .collect();
    let _ = state.reduce(ClipboardModalAction::SyncEntries(entries));
    assert_eq!(state.visible_window(), (0, 10));

    let _ = state.reduce(ClipboardModalAction::End);
    assert_eq!(state.visible_window(), (20, 30));
}

#[test]
fn deferred_close_keeps_modal_open_when_copy_fails() {
    let mut state = ClipboardModalState::default();
    let _ = state.reduce(ClipboardModalAction::Open {
        query: String::new(),
    });
    let _ = state.reduce(ClipboardModalAction::SyncEntries(vec![text_entry(
        "e1", "alpha", false,
    )]));

    let effects = state.reduce(ClipboardModalAction::ActivateSelected);
    assert_eq!(
        effects,
        vec![ClipboardModalEffect::PasteEntry {
            id: "e1".to_owned()
        }]
    );
    assert!(state.opened);
    assert_eq!(state.pending_paste_id.as_deref(), Some("e1"));

    let fail_eff = state.reduce(ClipboardModalAction::ActionFailed("copy failed".to_owned()));
    assert!(fail_eff.is_empty());
    assert!(state.opened);
    assert!(state.pending_paste_id.is_none());
    assert_eq!(state.last_error.as_deref(), Some("copy failed"));

    let ok_eff = state.reduce(ClipboardModalAction::PasteSucceeded);
    assert_eq!(
        ok_eff,
        vec![ClipboardModalEffect::CloseModal { reason: "apply" }]
    );
    assert!(!state.opened);
}

#[test]
fn failed_overlay_copy_keeps_modal_open_and_sets_error() {
    let (tx, _rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let active = ActiveModalState::new();
    let hub = ServiceHub::offline();
    hub.clipboard()
        .record_text("alpha", &["text/plain"])
        .expect("record alpha");
    let stale_entries = hub.clipboard().list();
    let entry_id = stale_entries[0].id.clone();

    let (_, spec) = crate::resolve_native_modal(CLIPBOARD_MODAL_ID).expect("clipboard spec");
    let _ = active.set(ActiveModal {
        ext_id: CLIPBOARD_MODAL_ID.to_owned(),
        spec,
        args: json!({}),
        monitor: None,
    });
    let close_calls = Arc::new(AtomicUsize::new(0));
    let close_counter = Arc::clone(&close_calls);
    let overlay = ClipboardModalOverlay::new(Some(hub.clone()), active.clone(), dispatcher)
        .with_on_close(Arc::new(move |_, _| {
            close_counter.fetch_add(1, Ordering::Relaxed);
        }));
    overlay.open(&json!({}));

    // Simulate a concurrent removal after the UI rendered the entry so copy_entry fails.
    let _ = hub.clipboard().delete_entry(&entry_id);
    let _ = overlay
        .state_handle()
        .lock()
        .expect("state lock")
        .reduce(ClipboardModalAction::SyncEntries(stale_entries));
    overlay.dispatch_action(ClipboardModalAction::ActivateSelected);

    assert!(active.is_open());
    assert_eq!(close_calls.load(Ordering::Relaxed), 0);
    let st = overlay.state_handle().lock().expect("state lock").clone();
    assert!(st.opened);
    assert!(st.pending_paste_id.is_none());
    assert!(st.last_error.is_some());
    hub.stop();
}

#[test]
fn unicode_case_insensitive_search_and_highlight() {
    let mut state = ClipboardModalState::default();
    let _ = state.reduce(ClipboardModalAction::Open {
        query: String::new(),
    });
    let _ = state.reduce(ClipboardModalAction::SyncEntries(vec![
        text_entry("u1", "café au lait", false),
        text_entry("u2", "espresso", false),
    ]));
    let _ = state.reduce(ClipboardModalAction::TypeText("CAFÉ".to_owned()));
    assert_eq!(state.filtered.len(), 1);
    assert_eq!(state.filtered[0].id, "u1");
    assert_eq!(
        split_highlight("café au lait", &"CAFÉ".to_lowercase()),
        Some(("", "café", " au lait"))
    );
}

#[test]
fn clear_confirmation_escape_and_pin_preserve_expected_entries() {
    let mut state = ClipboardModalState::default();
    let _ = state.reduce(ClipboardModalAction::Open {
        query: String::new(),
    });
    let _ = state.reduce(ClipboardModalAction::SyncEntries(vec![
        text_entry("p1", "keep me", true),
        text_entry("u1", "drop me", false),
    ]));

    let eff = state.reduce(ClipboardModalAction::TriggerClear {
        include_pinned: false,
    });
    assert!(matches!(
        eff.as_slice(),
        [ClipboardModalEffect::ArmClearTimer { .. }]
    ));
    assert!(state.clear_confirm);

    // Escape disarms without closing.
    let esc_eff = state.reduce(ClipboardModalAction::Escape);
    assert!(esc_eff.is_empty());
    assert!(state.opened);
    assert!(!state.clear_confirm);

    // Arm again and confirm -> clears unpinned only.
    let _ = state.reduce(ClipboardModalAction::TriggerClear {
        include_pinned: false,
    });
    let confirm_eff = state.reduce(ClipboardModalAction::Confirm);
    assert_eq!(
        confirm_eff,
        vec![ClipboardModalEffect::ClearHistory {
            include_pinned: false
        }]
    );
    let _ = state.reduce(ClipboardModalAction::HistoryCleared {
        include_pinned: false,
    });
    assert_eq!(state.entries.len(), 1);
    assert_eq!(state.entries[0].id, "p1");
    assert!(!state.clear_confirm);
}

#[test]
fn history_cleared_disarms_clear_confirmation_for_all_modes() {
    for (include_pinned, entries) in [
        (true, vec![text_entry("p1", "pinned", true)]),
        (
            false,
            vec![
                text_entry("p1", "pinned", true),
                text_entry("u1", "unpinned", false),
            ],
        ),
        (false, vec![text_entry("u1", "unpinned", false)]),
    ] {
        let mut state = ClipboardModalState::default();
        let _ = state.reduce(ClipboardModalAction::Open {
            query: String::new(),
        });
        let _ = state.reduce(ClipboardModalAction::SyncEntries(entries));
        let _ = state.reduce(ClipboardModalAction::TriggerClear { include_pinned });
        assert!(state.clear_confirm);
        let gen_before = state.clear_timer_gen;

        let _ = state.reduce(ClipboardModalAction::HistoryCleared { include_pinned });
        assert!(!state.clear_confirm);
        assert!(!state.clear_include_pinned);
        assert_eq!(state.clear_timer_gen, gen_before.wrapping_add(1));
    }
}

#[test]
fn utf8_helpers_and_detail_sanitization_handle_control_chars_and_multibyte() {
    assert_eq!(utf8_truncate("héllo🦀world", 6), "héllo🦀…");
    assert_eq!(
        build_text_preview("line1\r\n\x07line2\nline3"),
        "line1 \u{21b5} line2"
    );
    assert_eq!(sanitize_detail_text("a\r\nb\x00c"), "a\nb c");
}

#[test]
fn async_preview_cache_decodes_valid_png_and_rejects_invalid_paths() {
    let dir = TempDir::new().expect("tempdir");
    let png_path = dir.path().join("sample.png");
    let img = image::RgbaImage::from_pixel(16, 12, image::Rgba([20, 140, 220, 255]));
    img.save(&png_path).expect("save png");

    let (tx, rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let cache = PreviewCache::new();

    assert!(matches!(
        cache.get_or_request("../escape.png", 64, &dispatcher),
        PreviewStatus::Failed
    ));

    let path_str = png_path.to_string_lossy().into_owned();
    assert!(matches!(
        cache.get_or_request(&path_str, 64, &dispatcher),
        PreviewStatus::Pending
    ));
    cache.wait_for_idle();
    assert!(matches!(
        cache.get_or_request(&path_str, 64, &dispatcher),
        PreviewStatus::Ready(_)
    ));
    assert!(
        rx.try_iter()
            .any(|a| matches!(a, ShellAction::RequestRedraw))
    );

    cache.clear();
    assert!(matches!(
        cache.get_or_request(&path_str, 64, &dispatcher),
        PreviewStatus::Pending
    ));
    cache.wait_for_idle();
}

#[test]
fn clipboard_bar_widget_renders_open_and_closed_states() {
    let hub = ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new("status-bar", snap.clone(), None, (240.0, 32.0), 1.0, true);
    let look = crate::look_from_snapshot(&snap);
    let _closed = clipboard_bar_widget(&ctx, &look, false, false);
    let _open_vert = clipboard_bar_widget(&ctx, &look, true, true);
    let _mutex_check = Mutex::new(());
    hub.stop();
}

fn seed_modal_with_target(
    window_id: Option<u64>,
) -> (
    ServiceHub,
    ActiveModalState,
    ClipboardModalOverlay,
    std::sync::mpsc::Receiver<ShellAction>,
    Arc<AtomicUsize>,
    String,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let active = ActiveModalState::new();
    let hub = ServiceHub::offline();
    let entry = hub
        .clipboard()
        .record_text("hello world", &["text/plain"])
        .expect("record entry")
        .expect("entry created");
    if let Some(id) = window_id {
        let mut raw = hub.snapshot().compositor.raw().clone();
        raw.windows = vec![kylver_protocol::ipc::WindowSummary {
            id,
            title: "Target".to_owned(),
            app_id: "foot".to_owned(),
            workspace_id: 1,
            focused: true,
            geometry: [0, 0, 800, 600],
            ..kylver_protocol::ipc::WindowSummary::default()
        }];
        hub.update_compositor_snapshot(raw);
    }
    let (_, spec) = crate::resolve_native_modal(CLIPBOARD_MODAL_ID).expect("clipboard spec");
    let _ = active.set_with_target(
        ActiveModal {
            ext_id: CLIPBOARD_MODAL_ID.to_owned(),
            spec,
            args: json!({}),
            monitor: None,
        },
        window_id,
    );
    let close_calls = Arc::new(AtomicUsize::new(0));
    let close_counter = Arc::clone(&close_calls);
    let close_active = active.clone();
    let overlay = ClipboardModalOverlay::new(Some(hub.clone()), active.clone(), dispatcher)
        .with_on_close(Arc::new(move |_, disp| {
            close_counter.fetch_add(1, Ordering::Relaxed);
            let _ = close_active.clear();
            disp.dispatch(ShellAction::HidePanel("luau-modal".to_owned()));
        }));
    overlay.open(&json!({}));
    (hub, active, overlay, rx, close_calls, entry.id)
}

#[test]
fn click_and_enter_close_modal_before_dispatching_paste_to_window() {
    for via_enter in [false, true] {
        let (hub, active, overlay, rx, close_calls, entry_id) = seed_modal_with_target(Some(42));
        if via_enter {
            let handled = overlay.handle_key(&rune::KeyEvent::from(rune::Key::Enter));
            assert!(handled.is_some());
        } else {
            overlay.dispatch_action(ClipboardModalAction::SelectEntry {
                id: entry_id.clone(),
            });
        }

        assert!(!active.is_open());
        assert_eq!(close_calls.load(Ordering::Relaxed), 1);
        let actions: Vec<ShellAction> = rx.try_iter().collect();
        let hide_pos = actions
            .iter()
            .position(|a| matches!(a, ShellAction::HidePanel(id) if id == "luau-modal"))
            .expect("HidePanel dispatched");
        let paste_pos = actions
            .iter()
            .position(|a| {
                matches!(
                    a,
                    ShellAction::PasteToWindow { window_id: 42, entry_id: eid } if eid == &entry_id
                )
            })
            .expect("PasteToWindow dispatched");
        assert!(
            hide_pos < paste_pos,
            "modal must close before PasteToWindow is dispatched: {actions:?}"
        );
        hub.stop();
    }
}

#[test]
fn paste_without_live_target_closes_modal_without_paste_action() {
    let (hub, active, overlay, rx, close_calls, entry_id) = seed_modal_with_target(None);
    overlay.dispatch_action(ClipboardModalAction::SelectEntry { id: entry_id });

    assert!(!active.is_open());
    assert_eq!(close_calls.load(Ordering::Relaxed), 1);
    let actions: Vec<ShellAction> = rx.try_iter().collect();
    assert!(
        actions
            .iter()
            .any(|a| matches!(a, ShellAction::HidePanel(id) if id == "luau-modal"))
    );
    assert!(
        !actions
            .iter()
            .any(|a| matches!(a, ShellAction::PasteToWindow { .. }))
    );
    hub.stop();
}
