// SPDX-License-Identifier: MIT

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::*;

#[test]
fn validates_object_paths_and_rejects_malformed_or_oversized_paths() {
    assert!(validate_object_path("/org/freedesktop/portal/desktop/request/1_2/t").is_ok());
    assert!(validate_object_path("").is_err());
    assert!(validate_object_path("relative/path").is_err());
    assert!(validate_object_path("/bad//double").is_err());
    assert!(validate_object_path("/has\0nul").is_err());
    assert!(validate_object_path("/has\nnewline").is_err());
    let oversized = format!("/{}", "a".repeat(MAX_OBJECT_PATH_LEN + 1));
    assert!(validate_object_path(&oversized).is_err());
}

#[tokio::test]
async fn request_guard_cancels_cleanly_and_cleans_up_on_drop_and_finish() {
    let registry = RequestRegistry::new();
    let path = validate_object_path("/org/freedesktop/portal/desktop/request/1/r1")
        .expect("valid request path");

    let guard = registry.begin_local(&path).expect("begin request");
    assert_eq!(registry.active_count(), 1);
    assert!(!guard.is_cancelled());

    // Duplicate handle rejected while active.
    assert!(matches!(
        registry.begin_local(&path),
        Err(PortalLifecycleError::DuplicateHandle(_))
    ));

    let token = guard.cancel_token();
    assert!(registry.cancel_by_path(path.as_str()));
    assert!(guard.is_cancelled());
    token.cancelled().await;

    guard.finish().await;
    assert_eq!(registry.active_count(), 0);

    // Drop without calling finish still removes entry synchronously.
    {
        let _dropped = registry
            .begin_local(&path)
            .expect("re-register after finish");
        assert_eq!(registry.active_count(), 1);
    }
    assert_eq!(registry.active_count(), 0);
}

#[test]
fn enforces_max_concurrent_request_and_session_caps() {
    let req_reg = RequestRegistry::new();
    let mut req_guards = Vec::with_capacity(MAX_PORTAL_REQUESTS);
    for i in 0..MAX_PORTAL_REQUESTS {
        let p = validate_object_path(&format!("/org/freedesktop/portal/desktop/request/1/r{i}"))
            .expect("valid path");
        req_guards.push(req_reg.begin_local(&p).expect("under request cap"));
    }
    let extra_req = validate_object_path("/org/freedesktop/portal/desktop/request/1/overflow")
        .expect("valid path");
    assert!(matches!(
        req_reg.begin_local(&extra_req),
        Err(PortalLifecycleError::LimitExceeded {
            kind: "requests",
            limit: MAX_PORTAL_REQUESTS
        })
    ));
    drop(req_guards);
    assert_eq!(req_reg.active_count(), 0);

    let sess_reg = SessionRegistry::new();
    for i in 0..MAX_PORTAL_SESSIONS {
        let p = validate_object_path(&format!("/org/freedesktop/portal/desktop/session/1/s{i}"))
            .expect("valid path");
        sess_reg
            .register_local(p, Some(":1.10".to_owned()), Arc::new(|| {}))
            .expect("under session cap");
    }
    let extra_sess = validate_object_path("/org/freedesktop/portal/desktop/session/1/overflow")
        .expect("valid path");
    assert!(matches!(
        sess_reg.register_local(extra_sess, Some(":1.10".to_owned()), Arc::new(|| {})),
        Err(PortalLifecycleError::LimitExceeded {
            kind: "sessions",
            limit: MAX_PORTAL_SESSIONS
        })
    ));
}

#[tokio::test]
async fn session_teardown_is_idempotent_and_handles_owner_disconnect() {
    let registry = SessionRegistry::new();
    let closes_a = Arc::new(AtomicUsize::new(0));
    let closes_b = Arc::new(AtomicUsize::new(0));
    let closes_c = Arc::new(AtomicUsize::new(0));

    let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/a").expect("s1");
    let s2 = validate_object_path("/org/freedesktop/portal/desktop/session/1/b").expect("s2");
    let s3 = validate_object_path("/org/freedesktop/portal/desktop/session/1/c").expect("s3");

    let ca = Arc::clone(&closes_a);
    registry
        .register_local(
            s1.clone(),
            Some(":1.42".to_owned()),
            Arc::new(move || {
                ca.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .expect("register s1");
    let cb = Arc::clone(&closes_b);
    registry
        .register_local(
            s2.clone(),
            Some(":1.42".to_owned()),
            Arc::new(move || {
                cb.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .expect("register s2");
    let cc = Arc::clone(&closes_c);
    registry
        .register_local(
            s3.clone(),
            Some(":1.99".to_owned()),
            Arc::new(move || {
                cc.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .expect("register s3");

    assert!(
        registry
            .close_session(s1.as_str(), false, HashMap::new())
            .await
    );
    // Second close is a no-op and must not invoke callback twice.
    assert!(
        !registry
            .close_session(s1.as_str(), false, HashMap::new())
            .await
    );
    assert_eq!(closes_a.load(Ordering::SeqCst), 1);

    // Client :1.42 disconnects -> s2 closes, s3 (owned by :1.99) remains active.
    let disconnected = registry.close_sessions_for_owner(":1.42").await;
    assert_eq!(disconnected, 1);
    assert_eq!(closes_b.load(Ordering::SeqCst), 1);
    assert_eq!(closes_c.load(Ordering::SeqCst), 0);
    assert!(registry.contains(s3.as_str()));

    registry.close_all().await;
    assert_eq!(closes_c.load(Ordering::SeqCst), 1);
    assert_eq!(registry.active_count(), 0);
}

#[test]
fn dbus_interfaces_expose_request_and_session_contracts() {
    use zbus::object_server::Interface;

    let req_iface = PortalRequestInterface {
        cancel_token: RequestCancelToken::new(),
        owner_bus_name: Some(":1.42".to_owned()),
    };
    assert_eq!(PortalRequestInterface::name(), PORTAL_REQUEST_INTERFACE);
    let mut req_xml = String::new();
    req_iface.introspect_to_writer(&mut req_xml, 0);
    assert!(
        req_xml.contains("Close"),
        "missing Close in Request XML: {req_xml}"
    );

    let sess_iface = PortalSessionInterface {
        handle: validate_object_path("/org/freedesktop/portal/desktop/session/1/s").expect("path"),
        registry: SessionRegistry::new(),
    };
    assert_eq!(PortalSessionInterface::name(), PORTAL_SESSION_INTERFACE);
    let mut sess_xml = String::new();
    sess_iface.introspect_to_writer(&mut sess_xml, 0);
    assert!(
        sess_xml.contains("Close"),
        "missing Close in Session XML: {sess_xml}"
    );
    assert!(
        sess_xml.contains("<signal name=\"Closed\">\n  </signal>")
            || sess_xml.contains("<signal name=\"Closed\"/>"),
        "Session.Closed signal must have empty signature (): {sess_xml}"
    );
    assert!(
        sess_xml.contains("name=\"version\" type=\"u\" access=\"read\""),
        "missing version property in Session XML: {sess_xml}"
    );
}

#[tokio::test]
async fn session_close_enforces_owner_and_watcher_ignores_well_known_name_release() {
    assert!(caller_matches_owner(Some(":1.42"), Some(":1.42")));
    assert!(!caller_matches_owner(Some(":1.42"), Some(":1.99")));
    assert!(!caller_matches_owner(Some(":1.42"), None));
    assert!(caller_matches_owner(None, None));
    assert!(caller_matches_owner(None, Some(":1.42")));

    let registry = SessionRegistry::new();
    let closes = Arc::new(AtomicUsize::new(0));
    let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/auth").expect("s1");
    let c = Arc::clone(&closes);
    registry
        .register_local(
            s1.clone(),
            Some(":1.42".to_owned()),
            Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .expect("register s1");

    // Wrong caller and missing caller are rejected with AccessDenied; session stays active.
    assert!(matches!(
        registry
            .close_session_for_caller(s1.as_str(), Some(":1.99"))
            .await,
        Err(zbus::fdo::Error::AccessDenied(_))
    ));
    assert!(matches!(
        registry.close_session_for_caller(s1.as_str(), None).await,
        Err(zbus::fdo::Error::AccessDenied(_))
    ));
    assert!(registry.contains(s1.as_str()));
    assert_eq!(closes.load(Ordering::SeqCst), 0);

    // Well-known name release (name != old_owner) MUST NOT close sessions!
    assert_eq!(
        is_unique_name_disconnect("org.example.App", Some(":1.42"), Some("")),
        None
    );
    assert_eq!(
        is_unique_name_disconnect("org.example.App", Some(":1.42"), None),
        None
    );
    assert_eq!(
        is_unique_name_disconnect(":1.42", Some(":1.42"), Some(":1.99")),
        None
    );
    assert!(registry.contains(s1.as_str()));

    // Unique-name disconnect (name == old_owner && old_owner starts with ':' && new_owner empty) DOES match!
    let disconnected_owner = is_unique_name_disconnect(":1.42", Some(":1.42"), Some(""))
        .expect("unique-name disconnect must match");
    assert_eq!(disconnected_owner, ":1.42");
    assert_eq!(
        registry.close_sessions_for_owner(disconnected_owner).await,
        1
    );
    assert_eq!(closes.load(Ordering::SeqCst), 1);
    assert!(!registry.contains(s1.as_str()));
}
