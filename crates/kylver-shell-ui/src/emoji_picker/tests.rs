// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kylver_services::{EmojiPickerConfig, ServiceHub};
use kylver_shell_core::{ShellDispatcher, SurfaceContext};
use serde_json::json;
use tempfile::TempDir;

use super::catalog::{
    CatalogPaths, MAX_CATALOG_BYTES, load_catalog, load_recents, resolve_recents_path,
    save_recents_atomic, temp_recents_path,
};
use super::overlay::EmojiPickerOverlay;
use super::state::{EmojiPickerAction, EmojiPickerEffect, EmojiPickerState, MoveDir};
use super::{EMOJI_PICKER_COMMANDS, EMOJI_PICKER_MODAL_ID, emoji_bar_widget, is_emoji_picker_id};

#[test]
fn emoji_picker_id_and_aliases_resolve() {
    for alias in EMOJI_PICKER_COMMANDS {
        assert!(is_emoji_picker_id(alias), "expected alias: {alias}");
    }
    assert!(is_emoji_picker_id("  EMOJI-PICKER  "));
    assert!(!is_emoji_picker_id("kylver.clipboard"));
    assert_eq!(EMOJI_PICKER_MODAL_ID, "kylver.emojis");
}

#[test]
fn catalog_loads_bundled_dataset_and_inline_override() {
    let bundled = load_catalog(
        CatalogPaths {
            explicit_path: "",
            config_path: "",
        },
        None,
    );
    assert!(
        bundled.entries.len() >= 1500,
        "expected full bundled emoji catalog, got {}",
        bundled.entries.len()
    );

    let inline = json!([
        { "glyph": "🦀", "name": "crab", "keywords": ["rust", "sea"], "category": "Animals & Nature" },
        { "glyph": "🚀", "name": "rocket", "keywords": ["launch"], "category": "Travel & Places" }
    ]);
    let custom = load_catalog(
        CatalogPaths {
            explicit_path: "",
            config_path: "",
        },
        Some(&inline),
    );
    assert_eq!(custom.entries.len(), 2);
    assert_eq!(custom.source, "<inline>");
}

#[test]
fn search_category_cycling_and_2d_grid_navigation() {
    let mut state = EmojiPickerState::default();
    let inline = json!([
        { "glyph": "😀", "name": "grinning face", "keywords": ["smile"], "category": "Smileys & Emotion" },
        { "glyph": "🐱", "name": "cat face", "keywords": ["pet"], "category": "Animals & Nature" },
        { "glyph": "🐶", "name": "dog face", "keywords": ["pet"], "category": "Animals & Nature" },
        { "glyph": "🚀", "name": "rocket", "keywords": ["ship"], "category": "Travel & Places" },
        { "glyph": "🔥", "name": "fire", "keywords": ["lit"], "category": "Travel & Places" },
    ]);
    state.config = EmojiPickerConfig {
        columns: 4,
        max_recents: 8,
        emojis_path: String::new(),
    };
    state.apply_catalog(load_catalog(
        CatalogPaths {
            explicit_path: "",
            config_path: "",
        },
        Some(&inline),
    ));
    let _ = state.reduce(EmojiPickerAction::Open {
        query: String::new(),
        category: "All".to_owned(),
        recents_override: String::new(),
        page_rows: 2,
    });

    assert_eq!(state.selected, 0);
    let _ = state.reduce(EmojiPickerAction::Move(MoveDir::Right));
    assert_eq!(state.selected, 1);
    let _ = state.reduce(EmojiPickerAction::Move(MoveDir::Down));
    assert_eq!(state.selected, 4);
    let _ = state.reduce(EmojiPickerAction::Move(MoveDir::Up));
    assert_eq!(state.selected, 0);

    let _ = state.reduce(EmojiPickerAction::TypeText("cat".to_owned()));
    assert_eq!(state.filtered.len(), 1);
    assert_eq!(state.filtered[0].glyph, "🐱");

    let _ = state.reduce(EmojiPickerAction::CycleCategory(1));
    assert!(state.query.is_empty());
    assert_eq!(state.active_category, "Smileys & Emotion");
    assert_eq!(state.filtered.len(), 1);

    // Escape closes when query is empty.
    let eff = state.reduce(EmojiPickerAction::Escape);
    assert_eq!(
        eff,
        vec![EmojiPickerEffect::CloseModal { reason: "escape" }]
    );
}

#[test]
fn failed_copy_keeps_modal_open_and_success_records_recent_with_atomic_save() {
    let dir = TempDir::new().expect("tempdir");
    let recents_path = dir.path().join("emojis/recents.json");

    let mut state = EmojiPickerState::default();
    let inline = json!([
        { "glyph": "🚀", "name": "rocket", "keywords": ["launch"], "category": "Travel & Places" },
        { "glyph": "🦀", "name": "crab", "keywords": ["rust"], "category": "Animals & Nature" }
    ]);
    state.apply_catalog(load_catalog(
        CatalogPaths {
            explicit_path: "",
            config_path: "",
        },
        Some(&inline),
    ));
    let _ = state.reduce(EmojiPickerAction::Open {
        query: String::new(),
        category: "All".to_owned(),
        recents_override: recents_path.to_string_lossy().into_owned(),
        page_rows: 2,
    });

    let copy_eff = state.reduce(EmojiPickerAction::SelectEmoji { index: 0 });
    assert_eq!(
        copy_eff,
        vec![EmojiPickerEffect::CopyAndRecord {
            glyph: "🚀".to_owned()
        }]
    );
    assert!(state.opened);

    let fail_eff = state.reduce(EmojiPickerAction::CopyFailed("wl-copy missing".to_owned()));
    assert!(fail_eff.is_empty());
    assert!(state.opened);
    assert!(state.recents.is_empty());
    assert_eq!(state.last_error.as_deref(), Some("wl-copy missing"));

    let ok_eff = state.reduce(EmojiPickerAction::CopySucceeded {
        glyph: "🚀".to_owned(),
    });
    assert!(!state.opened);
    assert_eq!(state.recents, vec!["🚀".to_owned()]);
    assert!(matches!(
        ok_eff.as_slice(),
        [
            EmojiPickerEffect::SaveRecents { .. },
            EmojiPickerEffect::CloseModal { reason: "apply" }
        ]
    ));

    save_recents_atomic(&recents_path, &state.recents).expect("save recents");
    assert_eq!(load_recents(Some(&recents_path), 8), vec!["🚀".to_owned()]);
}

#[test]
fn config_sync_trims_recents_and_bar_widget_renders() {
    let mut state = EmojiPickerState {
        recents: (0..20).map(|i| format!("e{i}")).collect(),
        ..EmojiPickerState::default()
    };
    let _ = state.reduce(EmojiPickerAction::SyncConfig(EmojiPickerConfig {
        columns: 6,
        max_recents: 8,
        emojis_path: String::new(),
    }));
    assert_eq!(state.config.columns, 6);
    assert_eq!(state.recents.len(), 8);

    let hub = ServiceHub::offline();
    let snap = std::sync::Arc::new(hub.snapshot());
    let ctx = SurfaceContext::new("status-bar", snap.clone(), None, (240.0, 32.0), 1.0, true);
    let look = crate::look_from_snapshot(&snap);
    let _closed = emoji_bar_widget(&ctx, &look, false, false);
    let _open_vert = emoji_bar_widget(&ctx, &look, true, true);
    hub.stop();
}

#[test]
fn overlay_copy_failure_keeps_modal_open_and_skips_recents_save() {
    let dir = TempDir::new().expect("tempdir");
    let recents_path = dir.path().join("emojis/recents.json");
    let (tx, _rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let close_calls = Arc::new(AtomicUsize::new(0));
    let close_counter = Arc::clone(&close_calls);
    let overlay = EmojiPickerOverlay::new(None, dispatcher)
        .with_copy_hook(Arc::new(|_| Err("wl-copy failed".to_owned())))
        .with_on_close(Arc::new(move |_, _| {
            close_counter.fetch_add(1, Ordering::Relaxed);
        }));

    let inline = json!([
        { "glyph": "🚀", "name": "rocket", "keywords": ["launch"], "category": "Travel & Places" }
    ]);
    overlay.open(
        &json!({
            "emojis": inline,
            "recents_path": recents_path.to_string_lossy(),
        }),
        (1280.0, 720.0),
        1.0,
    );
    overlay.dispatch_action(EmojiPickerAction::SelectEmoji { index: 0 });

    assert_eq!(close_calls.load(Ordering::Relaxed), 0);
    assert!(!recents_path.exists());
    let st = overlay.state_handle().lock().expect("state lock").clone();
    assert!(st.opened);
    assert!(st.recents.is_empty());
    assert!(st.last_error.is_some());
}

#[test]
fn load_catalog_fallback_chain_and_path_and_size_guards() {
    let dir = TempDir::new().expect("tempdir");
    let explicit_file = dir.path().join("explicit.json");
    let config_file = dir.path().join("config.json");
    let oversized_file = dir.path().join("oversized.json");
    let sample_a = json!([{ "glyph": "🦀", "name": "crab", "category": "Animals & Nature" }]);
    let sample_b = json!([{ "glyph": "🐙", "name": "octopus", "category": "Animals & Nature" }]);
    std::fs::write(&explicit_file, sample_a.to_string()).expect("write explicit");
    std::fs::write(&config_file, sample_b.to_string()).expect("write config");
    let big = std::fs::File::create(&oversized_file).expect("create oversized");
    big.set_len(MAX_CATALOG_BYTES + 1).expect("grow oversized");

    let explicit_str = explicit_file.to_string_lossy();
    let config_str = config_file.to_string_lossy();
    let oversized_str = oversized_file.to_string_lossy();

    let hit_explicit = load_catalog(
        CatalogPaths {
            explicit_path: &explicit_str,
            config_path: &config_str,
        },
        None,
    );
    assert_eq!(hit_explicit.entries[0].glyph, "🦀");

    let invalid_paths = [
        "relative/emojis.json",
        "/tmp/../etc/passwd",
        "//server/share/emojis.json",
        "file:///tmp/emojis.json",
        "/tmp/bad\\emojis.json",
        "/tmp/bad\nemojis.json",
    ];
    for bad in invalid_paths {
        assert!(
            resolve_recents_path(bad).is_none(),
            "expected reject: {bad}"
        );
        let fallback = load_catalog(
            CatalogPaths {
                explicit_path: bad,
                config_path: &config_str,
            },
            None,
        );
        assert_eq!(fallback.entries[0].glyph, "🐙", "fallback failed for {bad}");
    }

    let after_oversized = load_catalog(
        CatalogPaths {
            explicit_path: &oversized_str,
            config_path: &config_str,
        },
        None,
    );
    assert_eq!(after_oversized.entries[0].glyph, "🐙");

    let custom_ext = dir.path().join("recents.custom");
    let t0 = temp_recents_path(&custom_ext, 0).expect("tmp 0");
    let t1 = temp_recents_path(&custom_ext, 1).expect("tmp 1");
    assert_ne!(t0, t1);
    let t0_name = t0.file_name().expect("filename").to_string_lossy();
    assert!(t0_name.starts_with("recents.custom.tmp."), "{t0_name}");
    save_recents_atomic(&custom_ext, &["🦀".to_owned()]).expect("save custom ext");
    assert_eq!(load_recents(Some(&custom_ext), 8), vec!["🦀".to_owned()]);
}

#[test]
fn search_ranks_exact_before_name_before_other() {
    let mut state = EmojiPickerState::default();
    let inline = json!([
        { "glyph": "🐯", "name": "tiger", "keywords": ["cat"], "category": "Animals & Nature" },
        { "glyph": "😺", "name": "cat face", "keywords": ["smile"], "category": "Animals & Nature" },
        { "glyph": "🐱", "name": "cat", "keywords": ["pet"], "category": "Animals & Nature" },
    ]);
    state.apply_catalog(load_catalog(
        CatalogPaths {
            explicit_path: "",
            config_path: "",
        },
        Some(&inline),
    ));
    let _ = state.reduce(EmojiPickerAction::Open {
        query: "cat".to_owned(),
        category: "All".to_owned(),
        recents_override: String::new(),
        page_rows: 2,
    });
    let glyphs: Vec<&str> = state.filtered.iter().map(|e| e.glyph.as_str()).collect();
    assert_eq!(glyphs, vec!["🐱", "😺", "🐯"]);
}
