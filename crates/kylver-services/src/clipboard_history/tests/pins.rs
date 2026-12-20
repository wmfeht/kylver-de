// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn pin_unpin_toggle_pin_round_trip_perms_and_hub_revision() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
    let svc = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);

    let notifications = Arc::new(AtomicUsize::new(0));
    let svc_inner_read_check = Arc::clone(&svc.inner);
    svc.subscribe({
        let n = Arc::clone(&notifications);
        move |_| {
            // Reading entries inside subscriber verifies locks are released before notification.
            let _guard = svc_inner_read_check
                .entries
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            n.fetch_add(1, Ordering::SeqCst);
        }
    });

    let e1 = svc
        .record_text("alpha", &["text/plain"])
        .expect("alpha")
        .expect("recorded");
    let png = encode_test_image(12, 8, image::ImageFormat::Png);
    let img = svc
        .record_image("image/png", &png, &["image/png"])
        .expect("png")
        .expect("recorded");
    let before_pin_notifs = notifications.load(Ordering::SeqCst);

    assert!(svc.set_pinned(&e1.id, true).expect("pin e1"));
    assert_eq!(notifications.load(Ordering::SeqCst), before_pin_notifs + 1);

    assert_repin_is_silent(&svc, &e1, &notifications, before_pin_notifs);

    assert_unknown_pins_are_silent(&svc, &notifications, before_pin_notifs);

    // toggle_pin flips image entry on, then off, then on again.
    assert!(svc.toggle_pin(&img.id).expect("toggle img on"));
    assert!(!svc.toggle_pin(&img.id).expect("toggle img off"));
    assert!(svc.toggle_pin(&img.id).expect("toggle img on again"));

    // Verify 0600 permissions preserved after atomic pin writes.
    let mode = fs::metadata(&paths.history_file)
        .expect("history stat")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    // Reload from disk and verify full round-trip including pinned & image metadata.
    let reloaded = ClipboardHistoryService::offline(paths, DEFAULT_MAX_ENTRIES);
    let list = reloaded.list();
    assert_eq!(list.len(), 2);
    assert!(list[0].pinned);
    assert!(list[1].pinned);
    let reloaded_img = list
        .iter()
        .find(|e| e.id == img.id)
        .expect("reloaded image");
    assert_eq!(reloaded_img.width, Some(12));
    assert_eq!(reloaded_img.height, Some(8));
    assert_eq!(reloaded_img.size_bytes, Some(png.len() as u64));

    // Verify ServiceHub bumps ServiceSlice::Clipboard revision on pin mutations.
    let hub = crate::ServiceHub::offline();
    let entry = hub
        .clipboard()
        .record_text("hub-pin-test", &["text/plain"])
        .expect("hub record")
        .expect("recorded");
    let rev_before = hub.snapshot().slices.get(crate::ServiceSlice::Clipboard);
    assert!(hub.clipboard().toggle_pin(&entry.id).expect("hub toggle"));
    let rev_after = hub.snapshot().slices.get(crate::ServiceSlice::Clipboard);
    assert!(rev_after > rev_before);
    assert!(hub.snapshot().clipboard[0].pinned);
}

#[test]
fn enforces_max_pinned_entries_cap_without_mutating_state() {
    let svc = ClipboardHistoryService::in_memory(DEFAULT_MAX_ENTRIES);
    let mut ids = Vec::new();
    for i in 0..(MAX_PINNED_ENTRIES + 2) {
        let entry = svc
            .record_text(&format!("clip-{i}"), &["text/plain"])
            .expect("record")
            .expect("recorded");
        ids.push(entry.id);
    }

    let notifications = Arc::new(AtomicUsize::new(0));
    svc.subscribe({
        let n = Arc::clone(&notifications);
        move |_| {
            n.fetch_add(1, Ordering::SeqCst);
        }
    });

    for id in &ids[..MAX_PINNED_ENTRIES] {
        assert!(svc.set_pinned(id, true).expect("pin within limit"));
    }
    assert_pin_limit_reached(&svc);
    let notif_before_fail = notifications.load(Ordering::SeqCst);

    // 65th pin via set_pinned and toggle_pin must fail cleanly without mutating state.
    let overflow_id = &ids[MAX_PINNED_ENTRIES];
    let set_err = svc.set_pinned(overflow_id, true);
    assert!(matches!(set_err, Err(ServiceError::InvalidArgs(_))));
    let toggle_err = svc.toggle_pin(overflow_id);
    assert!(matches!(toggle_err, Err(ServiceError::InvalidArgs(_))));
    assert_eq!(notifications.load(Ordering::SeqCst), notif_before_fail);
    assert_pin_limit_reached(&svc);
    assert_overflow_unpinned(&svc, overflow_id);

    // Unpinning one frees a slot so the 65th can now be pinned.
    assert!(svc.set_pinned(&ids[0], false).expect("unpin one"));
    assert!(svc.toggle_pin(overflow_id).expect("pin after unpin"));
    assert_pin_limit_reached(&svc);
}

#[test]
fn pinned_first_sorting_recency_and_recopy_preserves_pinned_flag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
    let svc = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);

    let a = svc
        .record_text("a", &["text/plain"])
        .expect("a")
        .expect("rec");
    let b = svc
        .record_text("b", &["text/plain"])
        .expect("b")
        .expect("rec");
    let _c = svc
        .record_text("c", &["text/plain"])
        .expect("c")
        .expect("rec");
    let _d = svc
        .record_text("d", &["text/plain"])
        .expect("d")
        .expect("rec");

    // Current order: [d, c, b, a]. Pin b, then pin a -> [b(p), a(p), d, c].
    assert!(svc.set_pinned(&b.id, true).expect("pin b"));
    assert!(svc.set_pinned(&a.id, true).expect("pin a"));
    let current = svc.list();
    let texts: Vec<&str> = current.iter().filter_map(|e| e.text.as_deref()).collect();
    assert_eq!(texts, vec!["b", "a", "d", "c"]);

    // Re-copying already-pinned "a" keeps pinned=true and bumps it to top of pinned partition.
    let a_recopied = svc
        .record_text("a", &["text/plain"])
        .expect("recopy a")
        .expect("rec");
    assert!(a_recopied.pinned);
    let list = svc.list();
    let texts: Vec<&str> = list.iter().filter_map(|e| e.text.as_deref()).collect();
    assert_eq!(texts, vec!["a", "b", "d", "c"]);
    assert!(list[0].pinned && list[1].pinned && !list[2].pinned && !list[3].pinned);

    // Re-copying a pinned image preserves pinned=true, dimensions, and blob on disk.
    let png = encode_test_image(10, 6, image::ImageFormat::Png);
    let img = svc
        .record_image("image/png", &png, &["image/png"])
        .expect("img")
        .expect("rec");
    assert!(svc.set_pinned(&img.id, true).expect("pin img"));
    let img_recopied = svc
        .record_image("image/png", &png, &["image/png"])
        .expect("recopy img")
        .expect("rec");
    assert!(img_recopied.pinned);
    assert_dimensions(&img_recopied, 10, 6);
    assert_eq!(svc.list()[0].id, img.id);
    assert!(PathBuf::from(img.path.as_deref().expect("img path")).exists());

    // Disk load stably partitions unsorted JSON [unpinned1, pinned1, unpinned2, pinned2].
    let unsorted_dir = tempfile::tempdir().expect("unsorted tempdir");
    let unsorted_paths = ClipboardHistoryPaths::from_root(unsorted_dir.path().to_path_buf());
    fs::write(
        &unsorted_paths.history_file,
        r#"[
                {"type":"text","text":"u1","pinned":false},
                {"type":"text","text":"p1","pinned":true},
                {"type":"text","text":"u2"},
                {"type":"text","text":"p2","pinned":true}
            ]"#,
    )
    .expect("write unsorted json");
    let loaded = ClipboardHistoryService::offline(unsorted_paths, DEFAULT_MAX_ENTRIES);
    let loaded_list = loaded.list();
    let loaded_texts: Vec<&str> = loaded_list
        .iter()
        .filter_map(|e| e.text.as_deref())
        .collect();
    assert_eq!(loaded_texts, vec!["p1", "p2", "u1", "u2"]);
}

#[test]
fn fifo_overflow_protects_pinned_entries_and_image_blobs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
    let svc = ClipboardHistoryService::offline(paths, 4);

    let p_text = svc
        .record_text("keep-me", &["text/plain"])
        .expect("p_text")
        .expect("rec");
    let p_png = encode_test_image(14, 9, image::ImageFormat::Png);
    let p_img = svc
        .record_image("image/png", &p_png, &["image/png"])
        .expect("p_img")
        .expect("rec");
    let p_img_path = PathBuf::from(p_img.path.as_deref().expect("p_img path"));

    assert!(svc.set_pinned(&p_text.id, true).expect("pin text"));
    assert!(svc.set_pinned(&p_img.id, true).expect("pin img"));

    let u_png = encode_test_image(5, 5, image::ImageFormat::Png);
    let u_img = svc
        .record_image("image/png", &u_png, &["image/png"])
        .expect("u_img")
        .expect("rec");
    let u_img_path = PathBuf::from(u_img.path.as_deref().expect("u_img path"));
    assert!(u_img_path.exists());

    for i in 1..=5 {
        svc.record_text(&format!("unpinned-{i}"), &["text/plain"])
            .expect("unpinned")
            .expect("rec");
    }

    let list = svc.list();
    assert_eq!(list.len(), 4);
    assert_pinned_survivors(&list, &p_text, &p_img);
    assert_fifo_blobs(&p_img_path, &u_img_path);
    assert_eq!(list[2].text.as_deref(), Some("unpinned-5"));
    assert_eq!(list[3].text.as_deref(), Some("unpinned-4"));
}

#[test]
fn clear_preserves_pinned_while_clear_with_options_true_wipes_all() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = ClipboardHistoryPaths::from_root(dir.path().to_path_buf());
    let svc = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);

    let p_text = svc
        .record_text("pinned-text", &["text/plain"])
        .expect("p_text")
        .expect("rec");
    let p_png = encode_test_image(16, 12, image::ImageFormat::Png);
    let p_img = svc
        .record_image("image/png", &p_png, &["image/png"])
        .expect("p_img")
        .expect("rec");
    let p_img_path = PathBuf::from(p_img.path.as_deref().expect("p_img path"));

    let _u_text = svc
        .record_text("unpinned-text", &["text/plain"])
        .expect("u_text")
        .expect("rec");
    let u_jpg = encode_test_image(8, 8, image::ImageFormat::Jpeg);
    let u_img = svc
        .record_image("image/jpeg", &u_jpg, &["image/jpeg"])
        .expect("u_img")
        .expect("rec");
    let u_img_path = PathBuf::from(u_img.path.as_deref().expect("u_img path"));

    assert!(svc.set_pinned(&p_text.id, true).expect("pin text"));
    assert!(svc.set_pinned(&p_img.id, true).expect("pin img"));

    // Default clear() preserves pinned items and their image blobs.
    svc.clear().expect("clear unpinned");
    let remaining = svc.list();
    assert_eq!(remaining.len(), 2);
    assert!(remaining.iter().all(|e| e.pinned));
    assert_clear_blobs(&p_img_path, &u_img_path);

    let reloaded = ClipboardHistoryService::offline(paths.clone(), DEFAULT_MAX_ENTRIES);
    assert_eq!(reloaded.list().len(), 2);

    // clear_with_options(true) wipes pinned + unpinned and removes pinned blobs.
    svc.clear_with_options(true).expect("clear all");
    assert!(svc.list().is_empty());
    assert!(
        !p_img_path.exists(),
        "clear_with_options(true) removes blob"
    );

    let reloaded_empty = ClipboardHistoryService::offline(paths, DEFAULT_MAX_ENTRIES);
    assert!(reloaded_empty.list().is_empty());
}

fn assert_repin_is_silent(
    svc: &ClipboardHistoryService,
    e1: &ClipboardEntry,
    notifications: &AtomicUsize,
    before_pin_notifs: usize,
) {
    // Re-pinning an already pinned entry is a no-op.
    assert!(!svc.set_pinned(&e1.id, true).expect("pin e1 again"));
    assert_eq!(notifications.load(Ordering::SeqCst), before_pin_notifs + 1);
}

fn assert_unknown_pins_are_silent(
    svc: &ClipboardHistoryService,
    notifications: &AtomicUsize,
    before_pin_notifs: usize,
) {
    // Unknown IDs return Ok(false) without notifying.
    assert!(!svc.set_pinned("nonexistent-id", true).expect("missing set"));
    assert!(!svc.toggle_pin("nonexistent-id").expect("missing toggle"));
    assert_eq!(notifications.load(Ordering::SeqCst), before_pin_notifs + 1);
}

fn assert_pin_limit_reached(svc: &ClipboardHistoryService) {
    assert_eq!(
        svc.list().iter().filter(|e| e.pinned).count(),
        MAX_PINNED_ENTRIES
    );
}

fn assert_overflow_unpinned(svc: &ClipboardHistoryService, overflow_id: &str) {
    assert!(
        !svc.list()
            .iter()
            .find(|e| e.id == overflow_id)
            .expect("overflow entry exists")
            .pinned
    );
}

fn assert_pinned_survivors(
    list: &[ClipboardEntry],
    p_text: &ClipboardEntry,
    p_img: &ClipboardEntry,
) {
    assert!(list[0].pinned && list[1].pinned);
    assert!(list.iter().any(|e| e.id == p_text.id));
    assert!(list.iter().any(|e| e.id == p_img.id));
}

fn assert_fifo_blobs(p_img_path: &Path, u_img_path: &Path) {
    assert!(p_img_path.exists(), "pinned image blob must survive FIFO");
    assert!(
        !u_img_path.exists(),
        "evicted unpinned image blob must be cleaned up"
    );
}

fn assert_clear_blobs(p_img_path: &Path, u_img_path: &Path) {
    assert!(p_img_path.exists(), "pinned blob must be preserved");
    assert!(!u_img_path.exists(), "unpinned blob must be deleted");
}
