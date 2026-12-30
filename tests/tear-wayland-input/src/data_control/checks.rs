// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_compositor::data_control::{
    ClipboardPersistenceStore, ClipboardWriteOutcome, MAX_PERSISTED_CLIPBOARD_BYTES,
    MAX_PERSISTED_MIME_BYTES, MAX_PERSISTED_MIMES, PASSWORD_MANAGER_HINT_MIME,
    offers_sensitive_mime, prioritize_clipboard_mimes, write_fd_nonblocking_bounded,
};
use smithay::reexports::rustix::pipe::{PipeFlags, pipe_with};
use tear_host::Failure;

use super::engine::DataControlApp;

pub fn check_bounded_io_direct() -> Option<Failure> {
    check_pipe_write(true, b"hello", 50, ClipboardWriteOutcome::BrokenPipe)
        .or_else(|| {
            let big = vec![b'X'; 512 * 1024];
            check_pipe_write(false, &big, 15, ClipboardWriteOutcome::TimedOut)
        })
        .or_else(check_sensitive_filter)
        .or_else(check_store_oversized_mime)
        .or_else(check_store_total_cap)
}

fn check_pipe_write(
    drop_reader: bool,
    data: &[u8],
    timeout_ms: u64,
    expected: ClipboardWriteOutcome,
) -> Option<Failure> {
    let (r_fd, w_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    let _keep_reader = (!drop_reader).then_some(r_fd);
    let outcome = write_fd_nonblocking_bounded(data, w_fd, Duration::from_millis(timeout_ms));
    (outcome != expected).then(|| {
        Failure::assert(
            "bounded-io-write-outcome",
            format!("expected {expected:?}, got {outcome:?}"),
        )
    })
}

fn check_sensitive_filter() -> Option<Failure> {
    let detected = offers_sensitive_mime(&["text/plain", PASSWORD_MANAGER_HINT_MIME]);
    let filtered =
        prioritize_clipboard_mimes(&["text/plain", PASSWORD_MANAGER_HINT_MIME]).is_empty();
    (!(detected && filtered)).then(|| {
        Failure::assert(
            "sensitive-mime-filter",
            "offers_sensitive_mime / prioritize_clipboard_mimes failed to reject password hint",
        )
    })
}

fn check_store_oversized_mime() -> Option<Failure> {
    let mut store = ClipboardPersistenceStore::new();
    store.on_client_clipboard_selection(Some(&["application/octet-stream".to_owned()]));
    let gen_a = store.generation();
    let stored = store.ingest_bounded_snapshot(
        gen_a,
        vec![(
            "application/octet-stream".to_owned(),
            vec![b'A'; MAX_PERSISTED_MIME_BYTES + 1],
        )],
    );
    (stored || store.cached_bytes() != 0).then(|| {
        Failure::assert(
            "store-rejects-oversized-mime",
            format!(
                "store accepted >8 MiB MIME: stored={stored}, cached={}",
                store.cached_bytes()
            ),
        )
    })
}

fn check_store_total_cap() -> Option<Failure> {
    let mut store = ClipboardPersistenceStore::new();
    store.on_client_clipboard_selection(Some(&[
        "text/plain".to_owned(),
        "text/html".to_owned(),
        "image/png".to_owned(),
    ]));
    let gen_b = store.generation();
    let six_mib = 6 * 1024 * 1024;
    let stored = store.ingest_bounded_snapshot(
        gen_b,
        vec![
            ("text/plain".to_owned(), vec![b'1'; six_mib]),
            ("text/html".to_owned(), vec![b'2'; six_mib]),
            ("image/png".to_owned(), vec![b'3'; six_mib]),
        ],
    );
    let ok = stored
        && store.cached_bytes() <= MAX_PERSISTED_CLIPBOARD_BYTES
        && store.cached_mimes().len() <= 2;
    (!ok).then(|| {
        Failure::assert(
            "store-enforces-total-cap",
            format!(
                "store exceeded 16 MiB cap: stored={stored}, bytes={}, mimes={:?}",
                store.cached_bytes(),
                store.cached_mimes()
            ),
        )
    })
}

pub fn check_step_invariants(app: &DataControlApp) -> Option<Failure> {
    check_persistence_bounds(app).or_else(|| check_lock_and_monitor_consistency(app))
}

fn check_persistence_bounds(app: &DataControlApp) -> Option<Failure> {
    let store = &app.comp.state.clipboard_persistence;
    if store.cached_bytes() > MAX_PERSISTED_CLIPBOARD_BYTES {
        return Some(Failure::assert(
            "persistence-bytes-bounded",
            format!(
                "cached_bytes {} exceeds {}",
                store.cached_bytes(),
                MAX_PERSISTED_CLIPBOARD_BYTES
            ),
        ));
    }
    if store.cached_mimes().len() > MAX_PERSISTED_MIMES {
        return Some(Failure::assert(
            "persistence-mimes-bounded",
            format!(
                "cached_mimes len {} exceeds {}",
                store.cached_mimes().len(),
                MAX_PERSISTED_MIMES
            ),
        ));
    }
    let leaked_secret = store.is_active_source_sensitive()
        && (store.cached_bytes() != 0 || !store.cached_mimes().is_empty());
    leaked_secret.then(|| {
        Failure::assert(
            "sensitive-never-cached",
            format!(
                "sensitive selection leaked bytes={} mimes={:?}",
                store.cached_bytes(),
                store.cached_mimes()
            ),
        )
    })
}

fn check_lock_and_monitor_consistency(app: &DataControlApp) -> Option<Failure> {
    let has_clip = app.monitor.state.clip_offers.current.is_some();
    let has_primary = app.monitor.state.primary_offers.current.is_some();
    if app.comp.state.core.is_locked() {
        return (has_clip || has_primary).then(|| {
            Failure::assert(
                "locked-clears-selections",
                "monitor still observes active selection while session is locked",
            )
        });
    }
    check_unlocked_monitor(app, has_clip, has_primary)
}

fn check_unlocked_monitor(
    app: &DataControlApp,
    has_clip: bool,
    has_primary: bool,
) -> Option<Failure> {
    if app.expected_clip.persisted && !has_clip {
        return Some(Failure::assert(
            "persisted-selection-visible",
            "expected compositor-persisted clipboard selection, but monitor sees None",
        ));
    }
    let expect_empty_clip = app.expected_clip.owner.is_none() && !app.expected_clip.persisted;
    if expect_empty_clip && has_clip {
        return Some(Failure::assert(
            "cleared-clipboard-not-stale",
            format!(
                "expected empty clipboard, but monitor still has {:?}",
                app.monitor.state.clip_offers.current_mimes()
            ),
        ));
    }
    if app.expected_primary.owner.is_none() && has_primary {
        return Some(Failure::assert(
            "cleared-primary-not-stale",
            format!(
                "expected empty primary selection, but monitor still has {:?}",
                app.monitor.state.primary_offers.current_mimes()
            ),
        ));
    }
    None
}
