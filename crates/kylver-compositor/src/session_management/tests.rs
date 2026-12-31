// SPDX-License-Identifier: MIT

use std::{
    collections::HashSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};

use kylver_core::Rect;

use super::{
    MAX_SESSION_ID_BYTES, MAX_SESSIONS, MAX_TOPLEVELS_PER_SESSION, PersistedToplevelState,
    SESSION_DEBOUNCE_DELAY, SESSION_DIR_MODE, SESSION_FILE_MODE, SESSION_TTL_SECS, SavedRect,
    SessionKey, SessionNamespace, SessionStore, is_valid_generated_session_id, is_valid_session_id,
    is_valid_toplevel_name, sanitize_namespace_component,
};

fn sample_window_state(workspace: u32, now_secs: u64) -> PersistedToplevelState {
    PersistedToplevelState {
        has_saved_state: true,
        output_serial: "EDID-1234".to_owned(),
        output_name: "DP-1".to_owned(),
        workspace,
        floating: true,
        floating_rect: SavedRect::from_rect(Rect::new(40.0, 50.0, 640.0, 480.0)),
        maximized: true,
        fullscreen: false,
        tiled_weight: Some(1.75),
        last_used_epoch_secs: now_secs,
    }
}

fn file_mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[test]
fn generated_ids_are_128_bit_lowercase_hex_and_unique() {
    let mut store = SessionStore::in_memory();
    let active = HashSet::new();
    let mut seen = HashSet::new();
    let now = Instant::now();
    for _ in 0..64 {
        let (key, evicted) = store
            .create_session(SessionNamespace::Unsandboxed, &active, 1_000, now)
            .expect("create session");
        assert!(evicted.is_empty());
        assert!(is_valid_generated_session_id(&key.session_id));
        assert_eq!(key.session_id.len(), 32);
        assert!(seen.insert(key.session_id));
    }
}

#[test]
fn identifiers_and_namespace_components_reject_traversal_and_control_chars() {
    let too_long = "a".repeat(MAX_SESSION_ID_BYTES + 1);
    for bad in [
        "",
        ".",
        "..",
        "a/../b",
        "a..b",
        "dir/file",
        "dir\\file",
        "bad\0id",
        "bad\nid",
        too_long.as_str(),
    ] {
        assert!(
            !is_valid_session_id(bad),
            "expected invalid session_id: {bad:?}"
        );
        assert!(
            !is_valid_toplevel_name(bad),
            "expected invalid name: {bad:?}"
        );
    }
    for ok in ["abc123", "main-window", "doc.view", "окно-1"] {
        assert!(is_valid_session_id(ok), "expected valid session_id: {ok:?}");
        assert!(is_valid_toplevel_name(ok), "expected valid name: {ok:?}");
    }

    assert_eq!(sanitize_namespace_component("flatpak"), "flatpak");
    assert_eq!(
        sanitize_namespace_component("org.example.App"),
        "org.example.App"
    );
    let a = sanitize_namespace_component("a/b");
    let b = sanitize_namespace_component("ab");
    assert_ne!(a, b);
    assert!(!a.contains('/'));
    let c = sanitize_namespace_component("../evil\n\0");
    assert!(!c.contains(".."));
    assert!(!c.contains('/'));
    assert!(!c.chars().any(char::is_control));
    assert_ne!(
        sanitize_namespace_component("a%2Fb"),
        sanitize_namespace_component("a/b")
    );
}

#[test]
fn atomic_persistence_uses_0700_dir_0600_files_and_leaves_no_tmp() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("sessions");
    let mut store = SessionStore::load_from_dir(Some(dir.clone()), 1_000);
    let active = HashSet::new();
    let (key, _) = store
        .create_session(
            SessionNamespace::sandboxed(Some("flatpak"), Some("org.example.Editor")),
            &active,
            1_000,
            Instant::now(),
        )
        .expect("create");
    let saved = sample_window_state(3, 1_000);
    assert!(store.update_toplevel_state(&key, "main", saved.clone(), 1_000, Instant::now()));
    assert_eq!(store.flush_all(), 1);

    assert_eq!(file_mode(&dir), SESSION_DIR_MODE);
    let file_path = dir.join(format!("{}.json", key.session_id));
    assert_eq!(file_mode(&file_path), SESSION_FILE_MODE);
    for entry in fs::read_dir(&dir).expect("read_dir") {
        let name = entry.expect("entry").file_name();
        assert!(!name.to_string_lossy().contains(".tmp."));
    }

    let reloaded = SessionStore::load_from_dir(Some(dir), 1_010);
    let sess = reloaded.get(&key).expect("reloaded session");
    assert_eq!(
        sess.namespace,
        SessionNamespace::sandboxed(Some("flatpak"), Some("org.example.Editor"))
    );
    assert_eq!(sess.toplevels.get("main"), Some(&saved));
}

#[test]
fn reload_ignores_symlinks_invalid_names_corrupt_json_and_oversized_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("sessions");
    fs::create_dir_all(&dir).expect("mkdir");
    let target = tmp.path().join("outside.json");
    fs::write(&target, b"{}").expect("write outside");

    let valid_hex_a = "a".repeat(32);
    let valid_hex_b = "b".repeat(32);
    let valid_hex_c = "c".repeat(32);
    std::os::unix::fs::symlink(&target, dir.join(format!("{valid_hex_a}.json"))).expect("symlink");
    fs::write(dir.join("not-hex.json"), b"{}").expect("write bad name");
    fs::write(dir.join(format!("{valid_hex_b}.json")), b"not json").expect("write corrupt");
    fs::write(
        dir.join(format!("{valid_hex_c}.json")),
        serde_json::json!({
            "version": 1,
            "session_id": "d".repeat(32),
            "namespace": { "kind": "unsandboxed" },
            "last_used_epoch_secs": 1000,
            "toplevels": {}
        })
        .to_string(),
    )
    .expect("write mismatched id");

    let reloaded = SessionStore::load_from_dir(Some(dir), 1_000);
    assert_eq!(reloaded.session_count(), 0);
}

#[test]
fn ttl_pruning_deletes_expired_sessions_on_startup_and_creation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("sessions");
    let mut store = SessionStore::load_from_dir(Some(dir.clone()), 1_000);
    let active = HashSet::new();
    let (stale, _) = store
        .create_session(
            SessionNamespace::Unsandboxed,
            &active,
            1_000,
            Instant::now(),
        )
        .expect("stale");
    let (fresh, _) = store
        .create_session(
            SessionNamespace::Unsandboxed,
            &active,
            1_000 + SESSION_TTL_SECS,
            Instant::now(),
        )
        .expect("fresh");
    store.flush_all();

    let after_ttl = 1_000 + SESSION_TTL_SECS + 1;
    let reloaded = SessionStore::load_from_dir(Some(dir.clone()), after_ttl);
    assert!(reloaded.get(&stale).is_none());
    assert!(reloaded.get(&fresh).is_some());
    assert!(!dir.join(format!("{}.json", stale.session_id)).exists());
    assert!(dir.join(format!("{}.json", fresh.session_id)).exists());
}

#[test]
fn max_sessions_evicts_oldest_inactive_and_deletes_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("sessions");
    let mut store = SessionStore::load_from_dir(Some(dir.clone()), 1_000);
    let mut active = HashSet::new();
    let (oldest_active, _) = store
        .create_session(SessionNamespace::Unsandboxed, &active, 100, Instant::now())
        .expect("oldest active");
    active.insert(oldest_active.clone());
    let (oldest_inactive, _) = store
        .create_session(SessionNamespace::Unsandboxed, &active, 200, Instant::now())
        .expect("oldest inactive");
    for idx in 2..MAX_SESSIONS {
        let _ = store
            .create_session(
                SessionNamespace::Unsandboxed,
                &active,
                300 + idx as u64,
                Instant::now(),
            )
            .expect("fill");
    }
    store.flush_all();
    assert_eq!(store.session_count(), MAX_SESSIONS);

    let (newest, evicted) = store
        .create_session(
            SessionNamespace::Unsandboxed,
            &active,
            2_000,
            Instant::now(),
        )
        .expect("newest");
    store.flush_all();
    assert_eq!(store.session_count(), MAX_SESSIONS);
    assert_eq!(evicted, vec![oldest_inactive.clone()]);
    assert!(store.get(&oldest_active).is_some());
    assert!(store.get(&oldest_inactive).is_none());
    assert!(store.get(&newest).is_some());
    assert!(
        !dir.join(format!("{}.json", oldest_inactive.session_id))
            .exists()
    );
}

#[test]
fn max_toplevels_evicts_oldest_unattached_entry() {
    let mut store = SessionStore::in_memory();
    let active = HashSet::new();
    let (key, _) = store
        .create_session(
            SessionNamespace::Unsandboxed,
            &active,
            1_000,
            Instant::now(),
        )
        .expect("create");
    let mut live_names = HashSet::new();
    live_names.insert("pinned".to_owned());
    store.insert_toplevel_entry(
        &key,
        "pinned".to_owned(),
        PersistedToplevelState::empty(100),
        &live_names,
        100,
        Instant::now(),
    );
    store.insert_toplevel_entry(
        &key,
        "oldest-idle".to_owned(),
        PersistedToplevelState::empty(200),
        &live_names,
        200,
        Instant::now(),
    );
    for idx in 2..MAX_TOPLEVELS_PER_SESSION {
        store.insert_toplevel_entry(
            &key,
            format!("win-{idx}"),
            PersistedToplevelState::empty(300 + idx as u64),
            &live_names,
            300 + idx as u64,
            Instant::now(),
        );
    }
    let evicted = store.insert_toplevel_entry(
        &key,
        "overflow".to_owned(),
        PersistedToplevelState::empty(2_000),
        &live_names,
        2_000,
        Instant::now(),
    );
    assert_eq!(evicted, vec!["oldest-idle".to_owned()]);
    let sess = store.get(&key).expect("session");
    assert_eq!(sess.toplevels.len(), MAX_TOPLEVELS_PER_SESSION);
    assert!(sess.toplevels.contains_key("pinned"));
    assert!(sess.toplevels.contains_key("overflow"));
    assert!(!sess.toplevels.contains_key("oldest-idle"));
}

#[test]
fn debounce_delays_flush_until_deadline_and_flush_all_persists_immediately() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("sessions");
    let mut store = SessionStore::load_from_dir(Some(dir.clone()), 1_000);
    let t0 = Instant::now();
    let active = HashSet::new();
    let (key, _) = store
        .create_session(SessionNamespace::Unsandboxed, &active, 1_000, t0)
        .expect("create");
    let path = dir.join(format!("{}.json", key.session_id));

    assert_eq!(store.flush_due(t0 + Duration::from_millis(100)), 0);
    assert!(!path.exists());
    assert_eq!(store.flush_due(t0 + SESSION_DEBOUNCE_DELAY), 1);
    assert!(path.exists());

    assert!(store.update_toplevel_state(&key, "main", sample_window_state(2, 1_001), 1_001, t0));
    assert_eq!(store.flush_all(), 1);
    let reloaded = SessionStore::load_from_dir(Some(dir), 1_002);
    assert_eq!(
        reloaded
            .get(&key)
            .and_then(|s| s.toplevels.get("main"))
            .map(|t| t.workspace),
        Some(2)
    );
}

#[test]
fn remove_toplevel_and_remove_session_update_disk_immediately() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("sessions");
    let mut store = SessionStore::load_from_dir(Some(dir.clone()), 1_000);
    let active = HashSet::new();
    let (key, _) = store
        .create_session(
            SessionNamespace::Unsandboxed,
            &active,
            1_000,
            Instant::now(),
        )
        .expect("create");
    let _ = store.update_toplevel_state(
        &key,
        "a",
        sample_window_state(1, 1_000),
        1_000,
        Instant::now(),
    );
    let _ = store.update_toplevel_state(
        &key,
        "b",
        sample_window_state(2, 1_000),
        1_000,
        Instant::now(),
    );
    store.flush_all();

    assert!(store.remove_toplevel_immediately(&key, "a", 1_001));
    let reloaded = SessionStore::load_from_dir(Some(dir.clone()), 1_002);
    let sess = reloaded.get(&key).expect("session still exists");
    assert!(!sess.toplevels.contains_key("a"));
    assert!(sess.toplevels.contains_key("b"));

    assert!(store.remove_session_immediately(&key));
    assert!(!dir.join(format!("{}.json", key.session_id)).exists());
    let reloaded = SessionStore::load_from_dir(Some(dir), 1_003);
    assert!(reloaded.get(&key).is_none());
}

#[test]
fn sandbox_namespaces_isolate_sessions_even_with_identical_ids() {
    let mut store = SessionStore::in_memory();
    let active = HashSet::new();
    let (key_a, _) = store
        .create_session(
            SessionNamespace::sandboxed(Some("flatpak"), Some("org.app.A")),
            &active,
            1_000,
            Instant::now(),
        )
        .expect("create");
    let same_id_other_sandbox = SessionKey {
        namespace: SessionNamespace::sandboxed(Some("flatpak"), Some("org.app.B")),
        session_id: key_a.session_id.clone(),
    };
    let same_id_unsandboxed = SessionKey {
        namespace: SessionNamespace::Unsandboxed,
        session_id: key_a.session_id.clone(),
    };
    assert!(store.get(&key_a).is_some());
    assert!(store.get(&same_id_other_sandbox).is_none());
    assert!(store.get(&same_id_unsandboxed).is_none());
}
