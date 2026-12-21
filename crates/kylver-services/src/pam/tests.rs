// SPDX-License-Identifier: MIT

use std::sync::atomic::AtomicUsize;

use super::*;

#[test]
fn zeroize_bytes_overwrites_entire_slice() {
    let mut buf = b"super-secret-password-123".to_vec();
    zeroize_bytes(&mut buf);
    assert!(buf.iter().all(|&b| b == 0));
}

fn assert_redacted(secret: &SecretBuffer) {
    assert_eq!(format!("{secret:?}"), "SecretBuffer([REDACTED])");
}

fn pop_and_check(secret: &mut SecretBuffer, expected: &[u8]) {
    assert!(secret.pop_char());
    assert_eq!(secret.as_bytes(), expected);
}

#[test]
fn secret_buffer_utf8_editing_redacted_debug_and_clear() {
    let mut secret = SecretBuffer::new();
    assert!(secret.is_empty());
    assert_eq!(secret.char_count(), 0);
    assert_redacted(&secret);

    secret.push_char('p');
    secret.push_char('ä');
    secret.push_char('🔒');
    assert_eq!(secret.char_count(), 3);
    assert_eq!(secret.as_bytes(), "pä🔒".as_bytes());
    assert_redacted(&secret);

    assert!(secret.pop_char());
    assert_eq!(secret.char_count(), 2);
    assert_eq!(secret.as_bytes(), "pä".as_bytes());

    pop_and_check(&mut secret, b"p");

    let taken = secret.take_secret();
    assert!(secret.is_empty());
    assert_eq!(taken.as_bytes(), b"p");
    assert_eq!(format!("{taken:?}"), "SecretBuffer([REDACTED])");

    let mut to_clear = SecretBuffer::from_str_secret("hunter2");
    to_clear.clear();
    assert!(to_clear.is_empty());
    assert_eq!(to_clear.len_bytes(), 0);
    assert!(!to_clear.pop_char());
}

#[test]
fn secret_buffer_manual_reallocation_grows_beyond_initial_capacity() {
    let mut secret = SecretBuffer::new();
    let expected: String = (0..180)
        .map(|i| if i % 5 == 0 { 'é' } else { 'a' })
        .collect();
    for ch in expected.chars() {
        secret.push_char(ch);
    }
    assert_eq!(secret.char_count(), 180);
    assert_eq!(secret.as_bytes(), expected.as_bytes());
    assert!(secret.len_bytes() > INITIAL_SECRET_CAPACITY);
    assert_redacted(&secret);

    secret.clear();
    assert!(secret.is_empty());
    assert_eq!(secret.len_bytes(), 0);
}

#[test]
fn pam_service_resolution_prefers_override_then_kylver_lock_then_login_and_rejects_traversal() {
    let dir = tempfile::tempdir().expect("tempdir");

    // Empty directory falls back to `login`.
    assert_eq!(
        resolve_pam_service_in(dir.path(), None),
        FALLBACK_PAM_SERVICE
    );
    assert_eq!(
        resolve_pam_service_in(dir.path(), Some("custom-lock")),
        FALLBACK_PAM_SERVICE
    );
    assert!(!is_pam_service_configured_in(
        dir.path(),
        DEFAULT_PAM_SERVICE
    ));

    // Adding `kylver-lock` selects it over `login`.
    std::fs::write(dir.path().join(DEFAULT_PAM_SERVICE), "#%PAM-1.0\n").expect("write pam");
    assert_eq!(
        resolve_pam_service_in(dir.path(), None),
        DEFAULT_PAM_SERVICE
    );
    assert!(is_pam_service_configured_in(
        dir.path(),
        DEFAULT_PAM_SERVICE
    ));

    // Missing override falls back to `kylver-lock`.
    assert_eq!(
        resolve_pam_service_in(dir.path(), Some("missing-service")),
        DEFAULT_PAM_SERVICE
    );

    // Present valid override wins over `kylver-lock`.
    std::fs::write(dir.path().join("custom-lock"), "#%PAM-1.0\n").expect("write custom pam");
    assert_eq!(
        resolve_pam_service_in(dir.path(), Some("custom-lock")),
        "custom-lock"
    );
    assert_eq!(
        resolve_pam_service_in(dir.path(), Some("  custom-lock  ")),
        "custom-lock"
    );

    // Path traversal, separators, NUL bytes, `.`, `..`, and empty names are strictly rejected.
    for bad in [
        "",
        ".",
        "..",
        "../passwd",
        "sub/service",
        "sub\\service",
        "bad\0name",
    ] {
        assert!(
            !is_pam_service_configured_in(dir.path(), bad),
            "expected `{bad:?}` to be rejected"
        );
        assert_eq!(
            resolve_pam_service_in(dir.path(), Some(bad)),
            DEFAULT_PAM_SERVICE,
            "expected invalid override `{bad:?}` to fall through to default"
        );
    }
}

#[test]
fn username_and_display_name_resolution() {
    for (primary, secondary, fallback, expected) in [
        (Some("alice"), Some("bob"), Some("carol"), Some("alice")),
        (Some("   "), Some("bob"), Some("carol"), Some("bob")),
        (None, Some("bad\0name"), Some("carol"), Some("carol")),
        (None, None, None, None),
    ] {
        assert_eq!(
            resolve_username_with(
                primary.map(str::to_owned),
                secondary.map(str::to_owned),
                fallback.map(str::to_owned)
            ),
            expected.map(str::to_owned)
        );
    }
    assert!(current_username().is_some());

    assert_eq!(
        parse_gecos_display_name("Ada Lovelace,Room 42,555-0100,"),
        Some("Ada Lovelace".to_owned())
    );
    assert_eq!(
        parse_gecos_display_name("  Grace Hopper  "),
        Some("Grace Hopper".to_owned())
    );
    for invalid in [",,,", "   ", "Bad\0Name,Office"] {
        assert_eq!(parse_gecos_display_name(invalid), None);
    }
}

#[test]
fn discover_user_avatar_checks_home_then_accounts_service_and_rejects_traversal() {
    let root = tempfile::tempdir().expect("tempdir");
    let home = root.path().join("home");
    let accounts = root.path().join("accounts");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::create_dir_all(&accounts).expect("mkdir accounts");

    assert_eq!(
        discover_user_avatar_in(Some(&home), &accounts, "alice"),
        None
    );

    // AccountsService icon is used when `~/.face` and `~/.face.icon` are absent.
    let accounts_icon = accounts.join("alice");
    std::fs::write(&accounts_icon, b"png").expect("write accounts icon");
    assert_eq!(
        discover_user_avatar_in(Some(&home), &accounts, "alice"),
        Some(accounts_icon.clone())
    );

    // Path traversal usernames must not resolve inside AccountsService icons directory.
    std::fs::write(root.path().join("secret"), b"nope").expect("write outside file");
    for invalid in ["../secret", "bad/user", "bad\\user", "bad\0user", ".", ".."] {
        assert_eq!(
            discover_user_avatar_in(Some(&home), &accounts, invalid),
            None
        );
    }

    // `~/.face.icon` takes precedence over AccountsService icon.
    let face_icon = home.join(".face.icon");
    std::fs::write(&face_icon, b"png").expect("write .face.icon");
    assert_eq!(
        discover_user_avatar_in(Some(&home), &accounts, "alice"),
        Some(face_icon)
    );

    // `~/.face` takes highest precedence over `~/.face.icon` and AccountsService icon.
    let face = home.join(".face");
    std::fs::write(&face, b"png").expect("write .face");
    assert_eq!(
        discover_user_avatar_in(Some(&home), &accounts, "alice"),
        Some(face)
    );

    // Without a home directory, falls straight back to AccountsService.
    assert_eq!(
        discover_user_avatar_in(None, &accounts, "alice"),
        Some(accounts_icon)
    );
}

#[test]
fn map_pam_status_handles_success_denied_faillock_maxtries_expired_and_errors() {
    assert_eq!(
        map_pam_status(PAM_SUCCESS, &[], &[], ""),
        PamAuthResult::Authenticated
    );
    assert!(PamAuthResult::Authenticated.is_authenticated());
    assert_eq!(PamAuthResult::Authenticated.message(), None);

    let denied = map_pam_status(PAM_AUTH_ERR, &[], &[], "Authentication failure");
    assert_eq!(
        denied,
        PamAuthResult::Denied {
            message: "Authentication failed".to_owned(),
        }
    );
    assert!(!denied.is_authenticated());
    assert_eq!(denied.message(), Some("Authentication failed"));
}

#[test]
fn faillock_and_maxtries_report_lockout() {
    // `pam_faillock` surfaces lockout messages via PAM_ERROR_MSG / PAM_TEXT_INFO with PAM_AUTH_ERR.
    assert_eq!(
        map_pam_status(
            PAM_AUTH_ERR,
            &["The account is locked due to 10 failed logins.".to_owned()],
            &["(2 minutes left to unlock)".to_owned()],
            "Authentication failure",
        ),
        PamAuthResult::LockedOut {
            message: "The account is locked due to 10 failed logins. (2 minutes left to unlock)"
                .to_owned(),
        }
    );

    assert_eq!(
        map_pam_status(PAM_MAXTRIES, &[], &[], "Maximum number of tries exceeded"),
        PamAuthResult::LockedOut {
            message: "Maximum number of tries exceeded".to_owned(),
        }
    );
}

#[test]
fn expired_accounts_are_denied_and_system_errors_reported() {
    assert_eq!(
        map_pam_status(PAM_ACCT_EXPIRED, &[], &[], "User account has expired"),
        PamAuthResult::Denied {
            message: "User account has expired".to_owned(),
        }
    );

    assert_eq!(
        map_pam_status(4, &[], &[], "System error"),
        PamAuthResult::Error("PAM error (4): System error".to_owned())
    );
}

#[test]
fn mock_pam_authenticator_tracks_attempts_and_lockout() {
    let auth = MockPamAuthenticator::accepting("correct-horse").with_lockout_after(2);
    assert_eq!(auth.service_name(), DEFAULT_PAM_SERVICE);
    assert!(auth.is_configured());

    let first = auth.authenticate("alice", b"wrong1");
    assert!(matches!(first, PamAuthResult::Denied { .. }));
    let second = auth.authenticate("alice", b"wrong2");
    assert!(matches!(second, PamAuthResult::LockedOut { .. }));
    // Even the right password stays locked out once limit is reached.
    assert!(matches!(
        auth.authenticate("alice", b"correct-horse"),
        PamAuthResult::LockedOut { .. }
    ));
    assert_eq!(auth.call_count(), 3);

    let fresh = MockPamAuthenticator::accepting("secret")
        .with_service_name("custom-lock")
        .with_configured(false);
    assert_eq!(fresh.service_name(), "custom-lock");
    assert!(!fresh.is_configured());
    assert_eq!(
        fresh.authenticate("alice", b"secret"),
        PamAuthResult::Authenticated
    );
}

#[test]
fn pam_auth_worker_async_round_trip_and_waker() {
    let auth = Arc::new(MockPamAuthenticator::accepting("hunter2"));
    let wake_count = Arc::new(AtomicUsize::new(0));
    let wake_counter = Arc::clone(&wake_count);

    let worker = PamAuthWorker::spawn_with_waker(auth, move || {
        wake_counter.fetch_add(1, Ordering::Relaxed);
    })
    .expect("spawn worker");
    assert!(!worker.is_busy());

    worker
        .submit(1, "alice", SecretBuffer::from_str_secret("wrong"))
        .expect("submit denied request");
    let first = worker
        .recv_timeout(Duration::from_secs(2))
        .expect("receive first response");
    assert_eq!(first.request_id, 1);
    assert!(matches!(first.result, PamAuthResult::Denied { .. }));
    assert!(!worker.is_busy());

    worker
        .submit(2, "alice", SecretBuffer::from_str_secret("hunter2"))
        .expect("submit valid request");
    let second = worker
        .recv_timeout(Duration::from_secs(2))
        .expect("receive second response");
    assert_eq!(
        second,
        PamAuthResponse {
            request_id: 2,
            result: PamAuthResult::Authenticated,
        }
    );
    assert!(!worker.is_busy());

    worker.shutdown();
    assert_eq!(wake_count.load(Ordering::Relaxed), 2);
}

struct BlockingAuthenticator {
    started_tx: Mutex<Option<mpsc::Sender<()>>>,
    release_rx: Mutex<mpsc::Receiver<()>>,
}

impl PamAuthenticator for BlockingAuthenticator {
    fn authenticate(&self, _username: &str, password: &[u8]) -> PamAuthResult {
        if let Some(tx) = self
            .started_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = tx.send(());
        }
        let _ = self
            .release_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recv_timeout(Duration::from_secs(5));
        if password == b"pass" {
            PamAuthResult::Authenticated
        } else {
            PamAuthResult::Denied {
                message: "Authentication failed".to_owned(),
            }
        }
    }

    fn service_name(&self) -> &str {
        DEFAULT_PAM_SERVICE
    }
}

#[test]
fn pam_auth_worker_rejects_concurrent_in_flight_requests() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let auth = Arc::new(BlockingAuthenticator {
        started_tx: Mutex::new(Some(started_tx)),
        release_rx: Mutex::new(release_rx),
    });

    let worker = PamAuthWorker::spawn(auth).expect("spawn blocking worker");
    worker
        .submit(10, "alice", SecretBuffer::from_str_secret("pass"))
        .expect("first submit accepted");

    // Wait until the worker thread is actively inside `authenticate()`.
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker entered authenticate");
    assert!(worker.is_busy());

    // Concurrent submission while `pam_faildelay`/auth is in flight must be rejected.
    let concurrent = worker.submit(11, "alice", SecretBuffer::from_str_secret("other"));
    assert_eq!(concurrent, Err(PamWorkerSubmitError::Busy));

    // Unblock the in-flight request and verify it completes cleanly.
    release_tx.send(()).expect("release worker");
    let resp = worker
        .recv_timeout(Duration::from_secs(2))
        .expect("receive unblocked response");
    assert_eq!(
        resp,
        PamAuthResponse {
            request_id: 10,
            result: PamAuthResult::Authenticated,
        }
    );
    assert!(!worker.is_busy());

    worker.shutdown();
}

#[test]
fn pam_auth_worker_shutdown_does_not_deadlock_when_response_queue_is_full() {
    let auth = Arc::new(MockPamAuthenticator::accepting("pw"));
    let worker_auth = Arc::clone(&auth) as Arc<dyn PamAuthenticator>;
    let (woke_tx, woke_rx) = mpsc::channel();
    let worker = PamAuthWorker::spawn_with_waker(worker_auth, move || {
        let _ = woke_tx.send(());
    })
    .expect("spawn worker");

    // Fill all `WORKER_RESPONSE_CHANNEL_BOUND` (8) response slots without draining `resp_rx`.
    for idx in 1..=WORKER_RESPONSE_CHANNEL_BOUND {
        worker
            .submit(idx as u64, "alice", SecretBuffer::from_str_secret("pw"))
            .expect("submit to fill response queue");
        woke_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker produced response");
    }

    // Submit request #9: `authenticate()` runs and clears `in_flight`, then blocks on
    // `resp_tx.send(...)` because all 8 response slots are full.
    let ninth_id = (WORKER_RESPONSE_CHANNEL_BOUND + 1) as u64;
    worker
        .submit(ninth_id, "alice", SecretBuffer::from_str_secret("pw"))
        .expect("submit 9th request");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while (auth.call_count() as usize) < WORKER_RESPONSE_CHANNEL_BOUND + 1 || worker.is_busy() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for 9th request to block on full response channel"
        );
        std::thread::yield_now();
    }

    // Submit request #10 into the bounded request channel while the worker is blocked sending
    // response #9.
    let tenth_id = (WORKER_RESPONSE_CHANNEL_BOUND + 2) as u64;
    worker
        .submit(tenth_id, "alice", SecretBuffer::from_str_secret("pw"))
        .expect("submit 10th request");

    // `shutdown()` must drop `resp_rx` alongside `req_tx` so the worker unblocks and joins
    // promptly without deadlocking.
    let (done_tx, done_rx) = mpsc::channel();
    let shutdown_thread = std::thread::spawn(move || {
        worker.shutdown();
        let _ = done_tx.send(());
    });

    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker shutdown completed without deadlock");
    shutdown_thread.join().expect("shutdown thread joined");
}

#[cfg(target_os = "linux")]
#[test]
fn system_pam_authenticator_rejects_traversal_service_names_before_pam_start() {
    for bad in [
        "",
        ".",
        "..",
        "../passwd",
        "sub/service",
        "sub\\service",
        "bad\0name",
    ] {
        let auth = SystemPamAuthenticator::new(bad);
        assert_eq!(
            auth.authenticate("alice", b"secret"),
            PamAuthResult::Error("invalid PAM service name".to_owned()),
            "expected `{bad:?}` to be rejected before pam_start"
        );
    }
}
