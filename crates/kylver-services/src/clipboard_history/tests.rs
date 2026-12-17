// SPDX-License-Identifier: MIT

mod pins;

use std::collections::HashSet;
use std::fs::Permissions;
use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

use super::*;

#[test]
fn sha256_matches_standard_test_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn redacts_password_manager_hint_strictly_for_text_and_images() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = ClipboardHistoryService::offline(
        ClipboardHistoryPaths::from_root(dir.path().to_path_buf()),
        DEFAULT_MAX_ENTRIES,
    );

    let sensitive_mimes = ["text/plain", PASSWORD_MANAGER_HINT_MIME];
    assert!(offers_sensitive_mime(&sensitive_mimes));
    assert!(offers_sensitive_mime(&[
        "text/plain",
        "X-KDE-PASSWORDMANAGERHINT"
    ]));
    assert!(offers_sensitive_mime(&[
        "x-kde-passwordManagerHint;charset=utf-8"
    ]));
    assert_type_list_redaction();

    let res = svc
        .record_text("super-secret-password", &sensitive_mimes)
        .expect("record text");
    assert!(res.is_none());
    assert!(svc.list().is_empty());
    assert!(!svc.paths().history_file.exists());

    let img_res = svc
        .record_image("image/png", &[0x89, b'P', b'N', b'G'], &sensitive_mimes)
        .expect("record image");
    assert!(img_res.is_none());
    assert!(svc.list().is_empty());
    assert!(!svc.paths().image_dir.exists());
}

#[test]
fn persists_deduplicates_caps_enforces_perms_and_cleans_up_orphans() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
    let svc = ClipboardHistoryService::offline(paths.clone(), 3);

    let notifications = Arc::new(AtomicUsize::new(0));
    svc.subscribe({
        let n = Arc::clone(&notifications);
        move |_| {
            n.fetch_add(1, Ordering::SeqCst);
        }
    });

    let e1 = svc
        .record_text("first", &["text/plain"])
        .expect("first")
        .expect("recorded");
    let img1 = svc
        .record_image("image/png", b"fake-png-1", &["image/png"])
        .expect("img1")
        .expect("recorded");
    let img1_path = PathBuf::from(img1.path.as_deref().expect("img1 path"));
    assert!(img1_path.exists());

    assert_private_modes(&paths, &img1_path);

    let e2 = svc
        .record_text("second", &["text/plain"])
        .expect("second")
        .expect("recorded");
    assert_eq!(svc.list().len(), 3);

    // Deduplication moves "first" back to the top without duplicating.
    let e1_again = svc
        .record_text("first", &["text/plain"])
        .expect("dedup")
        .expect("recorded");
    assert_eq!(e1_again.id, e1.id);
    let list = svc.list();
    assert_eq!(list.len(), 3);
    assert_recopied_order(&list, &e2, &img1);

    // Adding a 4th distinct entry evicts img1 (cap = 3) and removes its orphaned image file.
    let _e3 = svc
        .record_text("third", &["text/plain"])
        .expect("third")
        .expect("recorded");
    assert_eq!(svc.list().len(), 3);
    assert!(!img1_path.exists(), "evicted image blob must be deleted");

    // Reloading from disk restores the exact persisted list.
    let reloaded = ClipboardHistoryService::offline(paths.clone(), 3);
    assert_eq!(reloaded.list().len(), 3);
    assert_eq!(reloaded.list()[0].text.as_deref(), Some("third"));

    // Deleting an image entry removes its blob, and clear() empties everything.
    let img2 = svc
        .record_image("image/jpeg", b"fake-jpg-2", &["image/jpeg"])
        .expect("img2")
        .expect("recorded");
    let img2_path = PathBuf::from(img2.path.as_deref().expect("img2 path"));
    assert!(img2_path.exists());
    assert!(svc.delete_entry(&img2.id).expect("delete img2"));
    assert!(!img2_path.exists());

    svc.clear().expect("clear");
    assert!(svc.list().is_empty());
    assert!(notifications.load(Ordering::SeqCst) >= 6);
}

#[test]
fn parses_legacy_bare_strings_and_decodes_utf16_bom() {
    let parsed = parse_history_json(r#"["legacy string", {"type":"text","text":"modern"}]"#);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].text.as_deref(), Some("legacy string"));
    assert_eq!(parsed[1].text.as_deref(), Some("modern"));

    // UTF-16LE BOM + "Hi"
    let utf16le = [0xFF, 0xFE, b'H', 0x00, b'i', 0x00];
    assert_eq!(decode_clipboard_text(&utf16le), "Hi");
}

fn encode_test_image(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
    let mut buf = Vec::new();
    let img = image::RgbImage::from_pixel(width, height, image::Rgb([42, 128, 210]));
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut buf), format)
        .expect("encode test image");
    buf
}

#[test]
fn extracts_image_metadata_handles_corrupt_inputs_and_backfills_legacy_entries() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
    let svc = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);

    let cases = [
        ("image/png", image::ImageFormat::Png, 13, 7),
        ("image/jpeg", image::ImageFormat::Jpeg, 16, 8),
        ("image/gif", image::ImageFormat::Gif, 9, 5),
        ("image/bmp", image::ImageFormat::Bmp, 11, 4),
        ("image/webp", image::ImageFormat::WebP, 6, 10),
    ];
    for (mime, fmt, w, h) in cases {
        let bytes = encode_test_image(w, h, fmt);
        let entry = svc
            .record_image(mime, &bytes, &[mime])
            .expect("record image")
            .expect("recorded");
        assert_eq!(entry.width, Some(w), "width mismatch for {mime}");
        assert_eq!(entry.height, Some(h), "height mismatch for {mime}");
        assert_eq!(
            entry.size_bytes,
            Some(bytes.len() as u64),
            "size_bytes mismatch for {mime}"
        );
    }

    // Corrupt & truncated payloads record size_bytes safely without panicking or bogus dims.
    let truncated_png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00];
    let corrupt = svc
        .record_image("image/png", &truncated_png, &["image/png"])
        .expect("truncated png")
        .expect("recorded");
    assert_eq!(corrupt.width, None);
    assert_eq!(corrupt.height, None);
    assert_eq!(corrupt.size_bytes, Some(truncated_png.len() as u64));

    // Password-manager hint still strictly suppresses real image payloads.
    let secret_png = encode_test_image(4, 4, image::ImageFormat::Png);
    let redacted = svc
        .record_image(
            "image/png",
            &secret_png,
            &["image/png", PASSWORD_MANAGER_HINT_MIME],
        )
        .expect("redacted image");
    assert!(redacted.is_none());

    assert_normalized_metadata();

    assert_legacy_backfill();
}

#[test]
fn copy_text_supports_in_memory_offline_live_env_and_bounded_timeout() {
    // 1. In-memory offline mode records non-empty text without spawning external `wl-copy`.
    let mem = ClipboardHistoryService::in_memory(DEFAULT_MAX_ENTRIES);
    mem.copy_text("   ", Some("wayland-99"))
        .expect("whitespace copy succeeds without recording");
    assert!(mem.list().is_empty());

    mem.copy_text("42", Some("wayland-99"))
        .expect("in-memory copy_text succeeds offline");
    let list = mem.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].text.as_deref(), Some("42"));

    // 2. Live/disk-backed service records history and passes stdin + WAYLAND_DISPLAY cleanly
    //    while stripping WAYLAND_SOCKET.
    let dir = tempfile::tempdir().expect("tempdir");
    let capture_path = dir.path().join("captured.txt");
    let ok_script = dir.path().join("mock-wl-copy.sh");
    fs::write(
            &ok_script,
            format!(
                "#!/bin/sh\nprintf '%s|%s|' \"$WAYLAND_DISPLAY\" \"${{WAYLAND_SOCKET:-unset}}\" > '{}'\ncat >> '{}'\n",
                capture_path.display(),
                capture_path.display()
            ),
        )
        .expect("write mock wl-copy");
    fs::set_permissions(&ok_script, Permissions::from_mode(0o700)).expect("chmod mock");

    let svc = ClipboardHistoryService::offline_with_programs(
        ClipboardHistoryPaths::from_root(dir.path().join("state")),
        DEFAULT_MAX_ENTRIES,
        ok_script.to_string_lossy().into_owned(),
        "wl-paste",
    );
    svc.copy_text("3.14159", Some("wayland-test-7"))
        .expect("mock wl-copy succeeds");
    assert_eq!(
        fs::read_to_string(&capture_path).expect("read captured output"),
        "wayland-test-7|unset|3.14159"
    );
    let persisted_list = svc.list();
    assert_eq!(persisted_list.len(), 1);
    assert_eq!(persisted_list[0].text.as_deref(), Some("3.14159"));

    // 3. Hanging `wl-copy` stub is killed and reaped when the bounded timeout expires.
    let hang_script = dir.path().join("hang-wl-copy.sh");
    fs::write(&hang_script, "#!/bin/sh\nexec sleep 30\n").expect("write hanging stub");
    fs::set_permissions(&hang_script, Permissions::from_mode(0o700)).expect("chmod hang");

    let hang_svc = ClipboardHistoryService::offline_with_programs(
        ClipboardHistoryPaths::from_root(dir.path().join("state-hang")),
        DEFAULT_MAX_ENTRIES,
        hang_script.to_string_lossy().into_owned(),
        "wl-paste",
    );
    let started = Instant::now();
    let err = hang_svc
        .copy_text_with_timeout("99", Some("wayland-hang"), Duration::from_millis(120))
        .expect_err("hanging wl-copy must fail with bounded timeout");
    let elapsed = started.elapsed();
    assert_bounded_timeout(err, elapsed);
    // History entry was still recorded immediately before external wl-copy timed out.
    assert_eq!(hang_svc.list().len(), 1);
    assert_eq!(hang_svc.list()[0].text.as_deref(), Some("99"));
}

#[test]
fn concurrent_list_never_observes_unpersisted_entries() {
    use std::sync::Barrier;

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
    let max_entries = 128;
    let total_writes = 64;
    let svc = Arc::new(ClipboardHistoryService::offline(paths.clone(), max_entries));
    let done = Arc::new(AtomicBool::new(false));
    let start = Arc::new(Barrier::new(3));

    let mut readers = Vec::new();
    for _ in 0..2 {
        let svc = Arc::clone(&svc);
        let paths = paths.clone();
        let done = Arc::clone(&done);
        let start = Arc::clone(&start);
        readers.push(thread::spawn(move || {
            start.wait();
            while !done.load(Ordering::Acquire) {
                let in_memory = svc.list();
                let on_disk = ClipboardHistoryService::offline(paths.clone(), max_entries).list();
                let disk_ids: HashSet<&str> =
                    on_disk.iter().map(|entry| entry.id.as_str()).collect();
                for entry in &in_memory {
                    assert!(
                        disk_ids.contains(entry.id.as_str()),
                        "in-memory entry {:?} was visible before being persisted to disk",
                        entry.text
                    );
                }
            }
        }));
    }

    start.wait();
    for i in 0..total_writes {
        svc.record_text(&format!("entry-{i}"), &["text/plain"])
            .expect("record text");
    }
    done.store(true, Ordering::Release);

    for reader in readers {
        reader.join().expect("reader thread");
    }

    let final_mem = svc.list();
    let final_disk = ClipboardHistoryService::offline(paths, max_entries).list();
    assert_eq!(final_mem.len(), total_writes);
    assert_eq!(final_mem, final_disk);
}

#[test]
fn persist_failure_preserves_in_memory_state_and_image_blobs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
    let svc = ClipboardHistoryService::offline(paths.clone(), 2);

    let notifications = Arc::new(AtomicUsize::new(0));
    svc.subscribe({
        let n = Arc::clone(&notifications);
        move |_| {
            n.fetch_add(1, Ordering::SeqCst);
        }
    });

    let img1_bytes = b"existing-image-payload";
    let img1 = svc
        .record_image("image/png", img1_bytes, &["image/png"])
        .expect("img1")
        .expect("recorded");
    let img1_path = PathBuf::from(img1.path.as_deref().expect("img1 path"));
    assert!(img1_path.exists());

    let _text1 = svc
        .record_text("initial-text", &["text/plain"])
        .expect("text1")
        .expect("recorded");

    let expected = svc.list();
    assert_eq!(expected.len(), 2);
    let notifications_before_failures = notifications.load(Ordering::SeqCst);

    // Replace clipboard-history.json with a directory so atomic rename fails deterministically.
    fs::remove_file(&paths.history_file).expect("remove history file");
    fs::create_dir(&paths.history_file).expect("create blocking directory");

    let assert_preserved = |message: &str| {
        assert_eq!(svc.list(), expected);
        assert!(img1_path.exists(), "{message}");
    };

    // 1. Inserting text that would evict img1 fails without touching memory or img1's blob.
    assert!(svc.record_text("evicting-text", &["text/plain"]).is_err());
    assert_preserved("existing image blob must remain intact on failed text insert");

    // 2. Inserting a new image fails without touching memory, existing blobs, or leaking the new blob.
    let new_img_bytes = b"unpersisted-new-image";
    let new_img_path = paths
        .image_dir
        .join(format!("{}.png", sha256_hex(new_img_bytes)));
    assert!(
        svc.record_image("image/png", new_img_bytes, &["image/png"])
            .is_err()
    );
    assert_preserved("existing image blob must remain intact on failed image insert");
    assert!(
        !new_img_path.exists(),
        "newly written unreferenced image blob must be cleaned up when persist fails"
    );

    // 3. Re-recording an already-referenced image fails without deleting its existing blob.
    assert!(
        svc.record_image("image/png", img1_bytes, &["image/png"])
            .is_err()
    );
    assert_preserved(
        "already-referenced image blob must not be deleted when re-record persist fails",
    );

    // 4. Deleting img1 fails without mutating memory or removing img1's blob.
    assert!(svc.delete_entry(&img1.id).is_err());
    assert_preserved("image blob must remain intact when delete_entry persist fails");

    // 5. Clearing history fails without mutating memory or removing img1's blob.
    assert!(svc.clear().is_err());
    assert_preserved("image blob must remain intact when clear persist fails");

    assert_eq!(
        notifications.load(Ordering::SeqCst),
        notifications_before_failures,
        "subscribers must not be notified when persistence fails"
    );
}

fn assert_type_list_redaction() {
    assert!(should_redact_clipboard_types(
        "text/plain;charset=utf-8\nx-kde-passwordManagerHint\n"
    ));
    assert!(!should_redact_clipboard_types("text/plain\nUTF8_STRING\n"));
}

fn assert_private_modes(paths: &ClipboardHistoryPaths, img1_path: &Path) {
    let history_mode = fs::metadata(&paths.history_file)
        .expect("history stat")
        .permissions()
        .mode()
        & 0o777;
    let dir_mode = fs::metadata(&paths.image_dir)
        .expect("dir stat")
        .permissions()
        .mode()
        & 0o777;
    let img_mode = fs::metadata(img1_path)
        .expect("img stat")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(history_mode, 0o600);
    assert_eq!(dir_mode, 0o700);
    assert_eq!(img_mode, 0o600);
}

fn assert_recopied_order(list: &[ClipboardEntry], e2: &ClipboardEntry, img1: &ClipboardEntry) {
    assert_eq!(list[0].text.as_deref(), Some("first"));
    assert_eq!(list[1].id, e2.id);
    assert_eq!(list[2].id, img1.id);
}

fn assert_dimensions(entry: &ClipboardEntry, width: u32, height: u32) {
    assert_eq!(entry.width, Some(width));
    assert_eq!(entry.height, Some(height));
}

fn assert_legacy_backfill() {
    // Backfilling legacy disk-backed image entry missing width/height/size_bytes on load.
    let legacy_dir = tempfile::tempdir().expect("legacy tempdir");
    let legacy_paths = ClipboardHistoryPaths::from_root(legacy_dir.path().to_path_buf());
    fs::create_dir_all(&legacy_paths.image_dir).expect("mkdir image_dir");
    let legacy_png = encode_test_image(21, 15, image::ImageFormat::Png);
    let legacy_img_path = legacy_paths.image_dir.join("legacy.png");
    fs::write(&legacy_img_path, &legacy_png).expect("write legacy png");
    let legacy_json = serde_json::json!([{
        "type": "image",
        "path": legacy_img_path.to_string_lossy(),
        "mime": "image/png"
    }]);
    fs::write(
        &legacy_paths.history_file,
        serde_json::to_string_pretty(&legacy_json).expect("serialize legacy"),
    )
    .expect("write legacy json");
    let loaded = ClipboardHistoryService::offline(legacy_paths, DEFAULT_MAX_ENTRIES);
    let list = loaded.list();
    assert_eq!(list.len(), 1);
    assert_dimensions(&list[0], 21, 15);
    assert_eq!(list[0].size_bytes, Some(legacy_png.len() as u64));
}

fn assert_normalized_metadata() {
    // normalize_json_entry rejects zero dimensions/size cleanly.
    let parsed = parse_history_json(
        r#"[
                {"type":"image","path":"/tmp/zero.png","mime":"image/png","width":0,"height":0,"size_bytes":0,"pinned":true},
                {"type":"image","path":"/tmp/valid.png","mime":"image/png","width":640,"height":480,"size_bytes":12345}
            ]"#,
    );
    assert_eq!(parsed.len(), 2);
    assert!(parsed[0].pinned);
    assert_missing_metadata(&parsed[0]);
    assert!(!parsed[1].pinned);
    assert_dimensions(&parsed[1], 640, 480);
    assert_eq!(parsed[1].size_bytes, Some(12345));
}

fn assert_missing_metadata(entry: &ClipboardEntry) {
    assert_eq!(entry.width, None);
    assert_eq!(entry.height, None);
    assert_eq!(entry.size_bytes, None);
}

fn assert_bounded_timeout(err: ServiceError, elapsed: Duration) {
    assert!(
        matches!(err, ServiceError::Watch(ref msg) if msg.contains("timed out")),
        "expected timeout Watch error, got: {err}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "bounded timeout must return promptly, elapsed={elapsed:?}"
    );
}
