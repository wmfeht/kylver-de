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

#[test]
fn sanitize_namespace_component_is_injective_past_256_bytes() {
    let prefix_255 = "a".repeat(255);
    let prefix_256 = "a".repeat(256);
    let candidates = [
        prefix_255.clone(),
        format!("{prefix_255}/"),
        format!("{prefix_255}%"),
        format!("{prefix_255}\\"),
        format!("{prefix_255}.."),
        format!("{prefix_256}x"),
        format!("{prefix_256}y"),
    ];
    let encoded: HashSet<String> = candidates
        .iter()
        .map(|s| sanitize_namespace_component(s))
        .collect();
    assert_eq!(encoded.len(), candidates.len());
}

#[test]
fn namespace_and_output_ids_escape_once_across_update_and_reload() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("sessions");
    let mut store = SessionStore::load_from_dir(Some(dir.clone()), 1_000);
    let active = HashSet::new();
    let ns = SessionNamespace::sandboxed(Some("org.example/Eng%"), Some("app\\..one"));
    let (key, _) = store
        .create_session(ns.clone(), &active, 1_000, Instant::now())
        .expect("create");
    let saved = PersistedToplevelState {
        has_saved_state: true,
        workspace: 2,
        last_used_epoch_secs: 1_000,
        ..PersistedToplevelState::default()
    }
    .from_raw_output("SN/1%", "DP-1\\..");
    assert_eq!(saved.output_serial, "SN%2F1%25");
    assert_eq!(saved.output_name, "DP-1%5C%2E%2E");
    assert!(store.update_toplevel_state(&key, "main", saved.clone(), 1_000, Instant::now()));
    assert!(
        !store.update_toplevel_state(&key, "main", saved.clone(), 1_001, Instant::now()),
        "identical already-encoded state must not re-dirty the session"
    );
    assert_eq!(store.flush_all(), 1);

    let reloaded = SessionStore::load_from_dir(Some(dir), 1_002);
    let sess = reloaded.get(&key).expect("reloaded session");
    assert_eq!(sess.namespace, ns);
    assert_eq!(sess.toplevels.get("main"), Some(&saved));
    assert_eq!(
        reloaded
            .get(&key)
            .and_then(|s| s.toplevels.get("main"))
            .map(|t| t.output_serial.as_str()),
        Some("SN%2F1%25")
    );
    assert_ne!(
        SessionNamespace::MissingClientState,
        SessionNamespace::sandboxed(Some("unknown"), None)
    );
}

#[test]
fn sandbox_quota_and_active_protection_never_evict_active_or_other_namespaces() {
    let mut store = SessionStore::in_memory();
    let mut active = HashSet::new();
    let victim_ns = SessionNamespace::Unsandboxed;
    let (victim, _) = store
        .create_session(victim_ns.clone(), &active, 10, Instant::now())
        .expect("victim");
    active.insert(victim.clone());

    let spam_ns = SessionNamespace::sandboxed(Some("flatpak"), Some("org.evil.Spam"));
    for i in 0..super::MAX_SESSIONS_PER_SANDBOX_NAMESPACE {
        let (k, evicted) = store
            .create_session(spam_ns.clone(), &active, 100 + i as u64, Instant::now())
            .expect("fill sandbox");
        assert!(evicted.is_empty());
        active.insert(k);
    }
    let err = store
        .create_session(spam_ns.clone(), &active, 500, Instant::now())
        .expect_err("full active sandbox must refuse");
    assert_eq!(err.kind(), std::io::ErrorKind::QuotaExceeded);
    assert!(store.get(&victim).is_some());
    assert_eq!(
        store.namespace_session_count(&spam_ns),
        super::MAX_SESSIONS_PER_SANDBOX_NAMESPACE
    );

    let mut global_active = HashSet::new();
    let mut global_store = SessionStore::in_memory();
    for i in 0..MAX_SESSIONS {
        let (k, _) = global_store
            .create_session(
                SessionNamespace::Unsandboxed,
                &global_active,
                100 + i as u64,
                Instant::now(),
            )
            .expect("fill global");
        global_active.insert(k);
    }
    let err = global_store
        .create_session(
            SessionNamespace::sandboxed(Some("flatpak"), Some("org.other.App")),
            &global_active,
            999,
            Instant::now(),
        )
        .expect_err("global full of active sessions must refuse");
    assert_eq!(err.kind(), std::io::ErrorKind::QuotaExceeded);
    assert_eq!(global_store.session_count(), MAX_SESSIONS);

    // Invalid namespace must fail before evicting existing valid sessions.
    let mut invalid_test_store = SessionStore::in_memory();
    let empty_active = HashSet::new();
    let (existing, _) = invalid_test_store
        .create_session(
            SessionNamespace::Unsandboxed,
            &empty_active,
            1,
            Instant::now(),
        )
        .expect("existing");
    let invalid_ns = SessionNamespace::Sandboxed {
        sandbox_engine: "bad/raw".to_owned(),
        app_id: "ok".to_owned(),
    };
    let err = invalid_test_store
        .create_session(invalid_ns, &empty_active, 2, Instant::now())
        .expect_err("invalid encoded namespace rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(invalid_test_store.get(&existing).is_some());
}

#[test]
fn reload_rejects_non_private_dir_and_file_and_cleans_stale_tmp() {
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
    assert_eq!(store.flush_all(), 1);
    let file_path = dir.join(format!("{}.json", key.session_id));

    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("chmod 755");
    assert_eq!(
        SessionStore::load_from_dir(Some(dir.clone()), 1_001).session_count(),
        0
    );
    fs::set_permissions(&dir, fs::Permissions::from_mode(SESSION_DIR_MODE)).expect("chmod 700");

    fs::set_permissions(&file_path, fs::Permissions::from_mode(0o644)).expect("chmod 644");
    assert_eq!(
        SessionStore::load_from_dir(Some(dir.clone()), 1_001).session_count(),
        0
    );
    fs::set_permissions(&file_path, fs::Permissions::from_mode(SESSION_FILE_MODE))
        .expect("chmod 600");

    let stale_tmp = dir.join(format!(".{}.tmp.1.1", "f".repeat(32)));
    let fresh_tmp = dir.join(format!(".{}.tmp.1.2", "e".repeat(32)));
    fs::write(&stale_tmp, b"stale").expect("write stale tmp");
    fs::write(&fresh_tmp, b"fresh").expect("write fresh tmp");
    let old_file = fs::OpenOptions::new()
        .write(true)
        .open(&stale_tmp)
        .expect("open stale");
    old_file
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(120))
        .expect("backdate stale tmp");
    drop(old_file);

    let reloaded = SessionStore::load_from_dir(Some(dir), 1_001);
    assert_eq!(reloaded.session_count(), 1);
    assert!(!stale_tmp.exists());
    assert!(fresh_tmp.exists());
}

#[test]
fn flush_retains_dirty_ids_on_write_failure_and_retries() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let blocker = tmp.path().join("sessions");
    fs::write(&blocker, b"not-a-dir").expect("write blocker file");
    let mut store = SessionStore::load_from_dir(Some(blocker.clone()), 1_000);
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
    assert_eq!(store.flush_all(), 0);
    assert_eq!(store.dirty_count(), 1);

    assert!(store.remove_toplevel_immediately(&key, "a", 1_001));
    assert_eq!(store.dirty_count(), 1);

    fs::remove_file(&blocker).expect("remove blocker");
    assert_eq!(store.flush_all(), 1);
    assert_eq!(store.dirty_count(), 0);
    let reloaded = SessionStore::load_from_dir(Some(blocker), 1_002);
    assert!(
        reloaded
            .get(&key)
            .is_some_and(|s| !s.toplevels.contains_key("a"))
    );
}
