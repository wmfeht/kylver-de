// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn offers_sensitive_mime_is_case_insensitive_and_handles_params() {
    for offered in [
        &[PASSWORD_MANAGER_HINT_MIME][..],
        &["text/plain", "X-KDE-PASSWORDMANAGERHINT"],
        &["  x-kde-passwordmanagerhint  "],
        &["x-kde-passwordManagerHint;charset=utf-8"],
    ] {
        assert!(offers_sensitive_mime(offered));
    }
    assert!(!offers_sensitive_mime(&[
        "text/plain;charset=utf-8",
        "image/png",
        "UTF8_STRING"
    ]));
    assert!(!offers_sensitive_mime(&[] as &[&str]));
}

#[test]
fn prioritize_clipboard_mimes_orders_text_and_images_and_caps_at_max() {
    let offered = vec![
        "TARGETS".to_owned(),
        "application/x-custom-1".to_owned(),
        "image/png".to_owned(),
        "text/plain".to_owned(),
        "text/plain;charset=utf-8".to_owned(),
        "application/x-custom-2".to_owned(),
        "application/x-custom-3".to_owned(),
        "application/x-custom-4".to_owned(),
        "application/x-custom-5".to_owned(),
        "application/x-custom-6".to_owned(),
        "application/x-custom-7".to_owned(),
        "application/x-custom-8".to_owned(),
        "application/x-custom-9".to_owned(),
    ];

    let prioritized = prioritize_clipboard_mimes(&offered);
    assert_eq!(prioritized.len(), MAX_PERSISTED_MIMES);
    assert_preferred_order(&prioritized);
    assert!(!prioritized.iter().any(|m| m == "TARGETS"));

    // Sensitive MIME must yield empty priority list.
    let sensitive = vec![
        "text/plain".to_owned(),
        PASSWORD_MANAGER_HINT_MIME.to_owned(),
    ];
    assert!(prioritize_clipboard_mimes(&sensitive).is_empty());
}

fn assert_preferred_order(prioritized: &[String]) {
    assert_eq!(prioritized[0], "text/plain;charset=utf-8");
    assert_eq!(prioritized[1], "text/plain");
    assert_eq!(prioritized[2], "image/png");
}
#[test]
fn bounded_snapshot_eviction_enforces_per_mime_total_and_count_limits() {
    let mut store = ClipboardPersistenceStore::new();
    let mimes = vec![
        "text/plain".to_owned(),
        "application/octet-stream".to_owned(),
        "image/png".to_owned(),
        "image/jpeg".to_owned(),
        "image/webp".to_owned(),
    ];
    store.on_client_clipboard_selection(Some(&mimes));
    let generation = store.generation();

    // Construct:
    // - 1 oversized single MIME (> 8 MiB): MUST be rejected
    // - 3 x 6 MiB MIMEs (<= 8 MiB each, 18 MiB total): first 2 fit (12 MiB <= 16 MiB), 3rd evicted
    // - 1 small MIME (100 bytes): fits in remaining budget (12 MiB + 100 B <= 16 MiB)
    let oversized = vec![0xAAu8; MAX_PERSISTED_MIME_BYTES + 1];
    let six_mib_a = vec![0x11u8; 6 * 1024 * 1024];
    let six_mib_b = vec![0x22u8; 6 * 1024 * 1024];
    let six_mib_c = vec![0x33u8; 6 * 1024 * 1024];
    let small = vec![0x44u8; 100];

    let stored = store.ingest_bounded_snapshot(
        generation,
        vec![
            ("application/octet-stream".to_owned(), oversized),
            ("image/png".to_owned(), six_mib_a),
            ("image/jpeg".to_owned(), six_mib_b),
            ("image/webp".to_owned(), six_mib_c),
            ("text/plain".to_owned(), small),
        ],
    );
    assert!(stored);
    assert!(store.cached_bytes() <= MAX_PERSISTED_CLIPBOARD_BYTES);
    assert_eq!(store.cached_bytes(), 12 * 1024 * 1024 + 100);
    assert_image_eviction(&store, generation);
    assert_eq!(
        store
            .payload_for(generation, "text/plain")
            .as_deref()
            .map(Deref::deref),
        Some([0x44u8; 100].as_slice())
    );

    // Verify MIME count cap (> MAX_PERSISTED_MIMES).
    let many_mimes: Vec<String> = (0..12).map(|i| format!("text/x-slot-{i}")).collect();
    store.on_client_clipboard_selection(Some(&many_mimes));
    let gen2 = store.generation();
    let many_payloads: Vec<(String, Vec<u8>)> = (0..12)
        .map(|i| (format!("text/x-slot-{i}"), vec![b'x'; 16]))
        .collect();
    assert!(store.ingest_bounded_snapshot(gen2, many_payloads));
    assert_eq!(store.cached_mimes().len(), MAX_PERSISTED_MIMES);
    assert_eq!(store.cached_bytes(), MAX_PERSISTED_MIMES * 16);
}

fn assert_image_eviction(store: &ClipboardPersistenceStore, generation: u64) {
    assert!(
        store
            .payload_for(generation, "application/octet-stream")
            .is_none()
    );
    for mime in ["image/png", "image/jpeg"] {
        assert!(store.payload_for(generation, mime).is_some());
    }
    assert!(store.payload_for(generation, "image/webp").is_none());
}
#[test]
fn snapshot_worker_bounds_concurrent_peak_memory_at_max_total_bytes() {
    // Spawn 4 concurrent pipes each writing 60 KiB against a 100 KiB total cap (64 KiB per-MIME
    // cap): concurrent reading must reject overflowing pipes on the fly so total returned bytes
    // never exceed max_total_bytes.
    let mut read_pipes = Vec::new();
    let mut writers = Vec::new();
    for idx in 0..4 {
        let (read_fd, write_fd) =
            pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK).expect("pipe");
        read_pipes.push((format!("text/x-pipe-{idx}"), read_fd));
        writers.push(thread::spawn(move || {
            let mut file = std::fs::File::from(write_fd);
            let chunk = vec![u8::try_from(idx + 1).expect("u8"); 60 * 1024];
            let _ = file.write_all(&chunk);
        }));
    }

    let active_gen = AtomicU64::new(1);
    let shutdown = AtomicBool::new(false);
    let job = SnapshotWorkerJob {
        pipes: read_pipes,
        generation: 1,
        timeout: Duration::from_millis(500),
        max_mime_bytes: 64 * 1024,
        max_total_bytes: 100 * 1024,
    };
    let control = bounded_io::SnapshotControl {
        generation: job.generation,
        active_generation: &active_gen,
        shutdown: &shutdown,
    };
    let results = bounded_io::read_snapshot_pipes_bounded(job, &control);
    for w in writers {
        let _ = w.join();
    }
    let total: usize = results.iter().map(|(_, b)| b.len()).sum();
    assert!(
        total <= 100 * 1024,
        "snapshot worker must strictly cap concurrent buffered memory at max_total_bytes, got {total}"
    );
    assert!(
        !results.is_empty(),
        "at least one pipe must succeed within budget"
    );
}

#[test]
fn sensitive_selection_zeroes_and_clears_previous_cached_bytes() {
    let mut raw = b"super-secret-value".to_vec();
    zero_bytes(&mut raw);
    assert!(raw.iter().all(|&b| b == 0));

    let mut store = ClipboardPersistenceStore::new();
    let initial =
        store.store_compositor_payloads(vec![("text/plain".to_owned(), b"cached-secret".to_vec())]);
    assert!(initial.is_some());
    let (gen1, _) = initial.expect("stored initial payload");
    assert_eq!(store.cached_bytes(), b"cached-secret".len());
    assert!(!store.is_active_source_sensitive());

    // Arrival of a password-manager selection MUST bump generation, zero every cached byte,
    // clear the cache, and mark active_source_sensitive = true.
    let before_zeroed = store.zeroed_bytes_total.load(Ordering::Acquire);
    store.on_client_clipboard_selection(Some(&[
        "text/plain".to_owned(),
        "X-KDE-PasswordManagerHint".to_owned(),
    ]));
    assert!(store.generation() > gen1);
    assert!(store.is_active_source_sensitive());
    assert_cache_wiped(&store, gen1);
    assert_eq!(
        store.zeroed_bytes_total.load(Ordering::Acquire) - before_zeroed,
        b"cached-secret".len()
    );

    // Late snapshot delivery for either gen1 or the sensitive generation MUST be ignored.
    let gen2 = store.generation();
    assert!(
        !store.ingest_bounded_snapshot(gen1, vec![("text/plain".to_owned(), b"stale".to_vec())])
    );
    assert!(
        !store.ingest_bounded_snapshot(gen2, vec![("text/plain".to_owned(), b"leaked".to_vec())])
    );
    assert_eq!(store.cached_bytes(), 0);
}

fn assert_cache_wiped(store: &ClipboardPersistenceStore, gen1: u64) {
    assert_eq!(store.cached_bytes(), 0);
    assert!(store.cached_mimes().is_empty());
    assert!(store.payload_for(gen1, "text/plain").is_none());
}
#[test]
fn nonblocking_writer_handles_complete_broken_pipe_stalled_and_trickle_consumer() {
    // 1. Successful write across a non-blocking pipe.
    let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    let payload = vec![0x5Au8; 128 * 1024];
    let expected = payload.clone();
    let reader = thread::spawn(move || {
        let mut file = std::fs::File::from(read_fd);
        let mut out = Vec::new();
        file.read_to_end(&mut out).expect("read all");
        out
    });
    let outcome = write_fd_nonblocking_bounded(&payload, write_fd, Duration::from_millis(500));
    assert_eq!(
        outcome,
        ClipboardWriteOutcome::Completed {
            bytes_written: payload.len()
        }
    );
    assert_eq!(reader.join().expect("reader join"), expected);

    // 2. Broken pipe when consumer closes read end immediately.
    let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    drop(read_fd);
    let outcome = write_fd_nonblocking_bounded(b"hello", write_fd, Duration::from_millis(200));
    assert_eq!(outcome, ClipboardWriteOutcome::BrokenPipe);

    // 3. Stalled consumer (never reads a 2 MiB payload exceeding kernel pipe capacity):
    //    must time out cleanly instead of blocking forever.
    let (_stalled_read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    let big = vec![0xCCu8; 2 * 1024 * 1024];
    let start = Instant::now();
    let outcome = write_fd_nonblocking_bounded(&big, write_fd, Duration::from_millis(60));
    assert_eq!(outcome, ClipboardWriteOutcome::TimedOut);
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "bounded writer must not stall compositor or worker indefinitely"
    );

    // 4. Trickle consumer (reads 1 byte every 5 ms from a 2 MiB payload): MUST still hit
    //    TimedOut at the overall deadline rather than resetting the timeout on every write.
    let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    let stop_trickle = Arc::new(AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop_trickle);
    let trickle_reader = thread::spawn(move || {
        let mut file = std::fs::File::from(read_fd);
        let mut byte = [0u8; 1];
        while !stop_clone.load(Ordering::Acquire) {
            if file.read(&mut byte).unwrap_or(0) == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
    });
    let start = Instant::now();
    let outcome = write_fd_nonblocking_bounded(&big, write_fd, Duration::from_millis(70));
    stop_trickle.store(true, Ordering::Release);
    let _ = trickle_reader.join();
    assert_eq!(outcome, ClipboardWriteOutcome::TimedOut);
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "trickle consumer must not bypass overall write deadline"
    );
}

fn reject_empty_publications(state: &mut KylverState) {
    // Empty payloads list rejected.
    assert!(!state.publish_compositor_clipboard(Vec::new()));
    // Empty payload entry rejected (both alone and alongside a non-empty entry).
    assert!(!state.publish_compositor_clipboard(vec![("text/plain".to_owned(), Vec::new())]));
    assert!(!state.publish_compositor_clipboard(vec![
        ("text/plain".to_owned(), b"ok".to_vec()),
        ("text/html".to_owned(), Vec::new()),
    ]));
}

fn reject_sensitive_and_oversized_publications(state: &mut KylverState) {
    // Sensitive MIME rejected.
    assert!(!state.publish_compositor_clipboard(vec![
        ("text/plain".to_owned(), b"secret".to_vec()),
        (PASSWORD_MANAGER_HINT_MIME.to_owned(), b"secret".to_vec()),
    ]));
    // Single MIME exceeding MAX_PERSISTED_MIME_BYTES (8 MiB + 1) rejected.
    assert!(!state.publish_compositor_clipboard(vec![(
        "image/png".to_owned(),
        vec![0xABu8; MAX_PERSISTED_MIME_BYTES + 1]
    )]));
    // Total exceeding MAX_PERSISTED_CLIPBOARD_BYTES (> 16 MiB across 3 x 6 MiB MIMEs) rejected.
    assert!(!state.publish_compositor_clipboard(vec![
        ("image/png".to_owned(), vec![1u8; 6 * 1024 * 1024]),
        ("image/jpeg".to_owned(), vec![2u8; 6 * 1024 * 1024]),
        ("image/webp".to_owned(), vec![3u8; 6 * 1024 * 1024]),
    ]));
}
#[test]
fn publish_compositor_clipboard_validates_bounds_and_updates_state() {
    let (_display, mut state) = new_test_compositor();

    reject_empty_publications(&mut state);
    reject_sensitive_and_oversized_publications(&mut state);

    // Valid PNG publication succeeds.
    let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    assert!(state.publish_compositor_clipboard(vec![("image/png".to_owned(), png_bytes.clone())]));
    let generation = state.clipboard_persistence.generation();
    assert_eq!(
        current_data_device_selection_userdata(&state.seat).as_deref(),
        Some(&SelectionOrigin::CompositorPersisted(generation))
    );
    assert_eq!(
        state
            .clipboard_persistence
            .payload_for(generation, "image/png")
            .as_deref()
            .map(Deref::deref),
        Some(png_bytes.as_slice())
    );

    // Locked session rejects publication.
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    assert!(
        !state.publish_compositor_clipboard(vec![("text/plain".to_owned(), b"locked".to_vec())])
    );
}

#[test]
fn xwayland_send_selection_serves_compositor_persisted_bytes_and_blocks_when_locked() {
    let (_display, mut state) = new_test_compositor();
    let payload = b"persisted-for-x11-app".to_vec();
    assert!(state.publish_compositor_clipboard(vec![(
        "text/plain;charset=utf-8".to_owned(),
        payload.clone()
    ),]));

    // Unlocked: XWayland clipboard bridge MUST serve CompositorPersisted bytes directly.
    let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    state.forward_wayland_clipboard_to_x11("text/plain;charset=utf-8".to_owned(), write_fd);
    let mut received = Vec::new();
    std::fs::File::from(read_fd)
        .read_to_end(&mut received)
        .expect("read X11 persisted clipboard bytes");
    assert_eq!(received, payload);

    // Locked: XWayland clipboard bridge MUST return 0 bytes immediately.
    state.dispatch(Action::LockSession);
    let (locked_read_fd, locked_write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    state.forward_wayland_clipboard_to_x11("text/plain;charset=utf-8".to_owned(), locked_write_fd);
    let mut locked_received = Vec::new();
    std::fs::File::from(locked_read_fd)
        .read_to_end(&mut locked_received)
        .expect("read locked X11 pipe");
    assert!(
        locked_received.is_empty(),
        "XWayland clipboard read while locked must return 0 bytes"
    );
}
