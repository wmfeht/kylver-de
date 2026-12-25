// SPDX-License-Identifier: MIT

use super::*;
use std::sync::Mutex;

pub(super) fn fixture(
    open: impl Fn(ConsentPrompt) -> bool + Send + Sync + 'static,
) -> (ServiceHub, AgentConsentService) {
    let hub = ServiceHub::offline();
    hub.update_compositor_snapshot(
        crate::KylverCompositorSnapshot::preview_demo()
            .raw()
            .clone(),
    );
    hub.inner.session_running.store(true, Ordering::Release);
    let service = AgentConsentService {
        hub: Arc::downgrade(&hub.inner),
        open: Box::new(open),
        dismiss: Arc::new(|_| {}),
        active: AtomicU64::new(0),
        revocations: Arc::new(AtomicU64::new(0)),
        live_tickets: Arc::default(),
        #[cfg(debug_assertions)]
        tickets: audio::Tickets::default(),
    };
    (hub, service)
}

#[test]
fn agent_consent_requires_a_current_connection_and_an_explicit_answer() {
    let (socket, peer) = UnixStream::pair().expect("socket pair");
    assert!(Peer::client(&socket).is_some_and(|p| p.current()));
    let (hub, service) = fixture(|prompt| {
        prompt.answer(true);
        true
    });
    let rt = hub.runtime_handle();
    assert!(rt.block_on(service.ask("test".into(), || connected(&socket), TTL)));
    drop(peer);
    assert!(!rt.block_on(service.ask("test".into(), || connected(&socket), TTL)));
    let (hub, service) = fixture(|_| true);
    assert!(
        !hub.runtime_handle()
            .block_on(service.ask("test".into(), || true, TTL))
    );
}

#[test]
fn agent_consent_refuses_competing_prompts_and_revokes_on_lock_or_stop() {
    let (hub, service) = fixture(|prompt| {
        prompt.answer(true);
        true
    });
    let rt = hub.runtime_handle();
    let _other = hub
        .polkit()
        .enqueue_test_prompt("other", "test", "auth", "icon", vec![]);
    assert!(!rt.block_on(service.ask("test".into(), || true, TTL)));
    assert!(hub.polkit().cancel("other"));
    let mut snap = hub.snapshot().compositor.raw().clone();
    snap.locked = true;
    hub.update_compositor_snapshot(snap.clone());
    assert!(!rt.block_on(service.ask("test".into(), || true, TTL)));
    snap.locked = false;
    hub.update_compositor_snapshot(snap);
    assert!(rt.block_on(service.ask("test".into(), || true, TTL)));
    hub.stop();
    assert!(!rt.block_on(service.ask("test".into(), || true, TTL)));
}

#[test]
fn agent_consent_timeout_retires_the_exact_prompt_and_rejects_concurrent_requests() {
    let held = Arc::new(Mutex::new(None));
    let visible = held.clone();
    let (hub, mut service) = fixture(move |prompt| {
        *visible.lock().expect("prompt") = Some(prompt);
        true
    });
    let dismissed = Arc::new(AtomicU64::new(0));
    let id = dismissed.clone();
    service.dismiss = Arc::new(move |value| id.store(value.expect("id"), Ordering::Release));
    let (first, second) = hub.runtime_handle().block_on(async {
        tokio::join!(biased;
            service.ask("first".into(), ||true,Duration::from_millis(10)),
            service.ask("second".into(), ||true,TTL),
        )
    });
    assert!(!first && !second);
    let prompt = held.lock().expect("prompt").take().expect("active");
    assert_eq!(prompt.caller(), "first");
    assert_eq!(dismissed.load(Ordering::Acquire), prompt.id());
    assert!(prompt.decision.send(true).is_err());
}

#[test]
fn agent_consent_exports_ticket_methods_only_in_debug_builds() {
    use zbus::object_server::Interface;
    let (_hub, service) = fixture(|_| false);
    let mut xml = String::new();
    service.introspect_to_writer(&mut xml, 0);
    assert!(xml.contains("RequestAudioInspection"));
    assert!(xml.contains("RequestLiveSession"));
    assert!(xml.contains("InspectDefaultAudio"));
    assert!(xml.contains("SetDefaultAudioMuted"));
    assert!(xml.contains("RevokeLiveSession"));
    assert_eq!(xml.contains("BeginAudioInspection"), cfg!(debug_assertions));
    assert_eq!(xml.contains("ReadAudioInspection"), cfg!(debug_assertions));
}

#[test]
fn agent_consent_panel_requires_a_named_connection_and_live_caller_before_approval() {
    let (socket, client) = UnixStream::pair().expect("socket");
    assert!(ConsentPrompt::panel_for_client(&socket, "DP-1").is_none());
    let make_prompt = |deadline| {
        let panel = PanelClient {
            purpose: ConsentPurpose::StatusBar {
                output: "DP-1".to_owned(),
            },
            peer: Peer::client(&socket).expect("peer"),
            socket: socket.try_clone().expect("socket"),
            deadline,
        };
        ConsentPrompt::new(
            "test".to_owned(),
            ConsentPurpose::StatusBar {
                output: "DP-1".to_owned(),
            },
            Some(Arc::new(panel)),
        )
    };
    let (expired, mut decision) = make_prompt(Instant::now());
    assert!(!expired.current());
    expired.answer(true);
    assert_eq!(decision.try_recv(), Ok(false));

    let (pending, mut decision) = make_prompt(Instant::now() + TTL);
    assert!(pending.current());
    drop(client);
    assert!(!pending.current());
    pending.answer(true);
    assert_eq!(decision.try_recv(), Ok(false));
}

#[cfg(debug_assertions)]
#[test]
fn audio_demo_marks_only_an_explicit_current_user_denial() {
    if let Ok(kind) = std::env::var("TEST_DENIAL_CHILD") {
        let ttl = if kind == "expired" {
            Duration::ZERO
        } else {
            TTL
        };
        let (hub, service) = fixture(move |prompt| {
            if kind == "automatic" {
                prompt.answer(false);
            } else {
                prompt.deny_by_user();
            }
            true
        });
        assert!(
            !hub.runtime_handle()
                .block_on(service.ask("fixture".into(), || true, ttl))
        );
        return;
    }
    for (enabled, kind, expected) in [
        ("1", "manual", 1),
        ("0", "manual", 0),
        ("true", "manual", 0),
        ("1", "automatic", 0),
        ("1", "expired", 0),
    ] {
        let result = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--exact",
                "hub::agent_consent::tests::audio_demo_marks_only_an_explicit_current_user_denial",
                "--nocapture",
            ])
            .env("TEST_DENIAL_CHILD", kind)
            .env("KYLVER_TEST_AUDIO_INSPECTION", enabled)
            .output()
            .expect("child");
        assert!(result.status.success());
        let err = String::from_utf8_lossy(&result.stderr);
        assert_eq!(
            err.lines()
                .filter(|l| *l == "Audio demo denied by user")
                .count(),
            expected,
            "{err}"
        );
    }
}
