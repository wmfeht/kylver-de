// SPDX-License-Identifier: MIT

use std::sync::Mutex;
use std::time::Duration;

use super::*;

const TTL: Duration = Duration::from_secs(5);

fn caller() -> Caller {
    Caller {
        uid: 1000,
        pid: NonZeroU32::new(73).expect("pid"),
        process_generation: 12,
        session: "s1".into(),
        isolation: Isolation::LocalUnconfined,
    }
}

fn session(now: Instant) -> Grants {
    Grants::new(caller(), now + TTL * 2).expect("session")
}

fn audio() -> Access {
    Access {
        capability: Capability::AudioInspect,
        target: Target::DefaultAudio,
        generation: 4,
    }
}

fn surface(capability: Capability) -> Access {
    Access {
        capability,
        target: Target::Surface("s3".into()),
        generation: 9,
    }
}

fn approve(grants: &mut Grants, access: &Access, uses: u16, now: Instant) {
    let consent = grants
        .request(&caller(), access.clone(), uses, now + TTL, now)
        .expect("prompt");
    grants
        .resolve(&caller(), consent, true, now)
        .expect("approve");
}

#[test]
fn one_shot_is_spent_before_work_starts_even_if_the_worker_drops_it() {
    let now = Instant::now();
    let mut grants = session(now);
    assert_eq!(
        grants
            .acquire(&caller(), &audio(), now)
            .expect_err("no grant"),
        ErrorCode::Denied
    );
    let consent = grants
        .request(&caller(), audio(), 1, now + TTL, now)
        .expect("prompt");
    assert!(grants.acquire(&caller(), &audio(), now).is_err());
    grants
        .resolve(&caller(), consent, true, now)
        .expect("approved");
    let lock = Mutex::new(grants);
    let permits = std::thread::scope(|s| {
        let reads = [(); 2]
            .map(|()| s.spawn(|| lock.lock().expect("lock").acquire(&caller(), &audio(), now)));
        reads
            .into_iter()
            .filter_map(|r| r.join().expect("reader").ok())
            .collect::<Vec<_>>()
    });
    assert_eq!(permits.len(), 1);
    drop(permits);
    let mut grants = lock.into_inner().expect("released");
    assert!(grants.acquire(&caller(), &audio(), now).is_err());
    approve(&mut grants, &audio(), 1, now);
    let permit = grants
        .acquire(&caller(), &audio(), now)
        .expect("fresh read");
    grants
        .finish(&caller(), &audio(), permit, now)
        .expect("result");
    assert!(grants.acquire(&caller(), &audio(), now).is_err());
}

#[test]
fn caller_scope_and_generation_are_checked_before_consuming_a_use_and_before_delivery() {
    let now = Instant::now();
    let mut grants = session(now);
    let wrong_callers = [
        Caller {
            session: "s2".into(),
            ..caller()
        },
        Caller {
            process_generation: 13,
            ..caller()
        },
        Caller {
            pid: NonZeroU32::MIN,
            ..caller()
        },
        Caller {
            uid: 1001,
            ..caller()
        },
        Caller {
            isolation: Isolation::Sandboxed,
            ..caller()
        },
    ];
    for wrong in wrong_callers {
        approve(&mut grants, &audio(), 1, now);
        assert!(grants.acquire(&wrong, &audio(), now).is_err());
        let permit = grants.acquire(&caller(), &audio(), now).expect("bound");
        assert!(grants.finish(&wrong, &audio(), permit, now).is_err());
    }
    let read = surface(Capability::Inspect);
    for wrong in [
        surface(Capability::Capture),
        Access {
            generation: 10,
            ..read.clone()
        },
        Access {
            target: Target::Surface("s4".into()),
            ..read.clone()
        },
        Access {
            target: Target::Reference("s3".into()),
            ..read.clone()
        },
    ] {
        approve(&mut grants, &read, 1, now);
        assert!(grants.acquire(&caller(), &wrong, now).is_err());
        let permit = grants.acquire(&caller(), &read, now).expect("bound");
        assert!(grants.finish(&caller(), &wrong, permit, now).is_err());
    }
}

#[test]
fn independent_capabilities_have_separate_budgets_and_target_invalidation() {
    let now = Instant::now();
    let mut grants = session(now);
    let read = surface(Capability::Inspect);
    let capture = surface(Capability::Capture);
    approve(&mut grants, &read, 2, now);
    approve(&mut grants, &capture, 1, now);
    approve(&mut grants, &audio(), 1, now);
    let first = grants.acquire(&caller(), &read, now).expect("first");
    let second = grants.acquire(&caller(), &read, now).expect("second");
    assert!(grants.acquire(&caller(), &read, now).is_err());
    let image = grants.acquire(&caller(), &capture, now).expect("capture");
    let pending = grants
        .request(
            &caller(),
            surface(Capability::SemanticAct),
            1,
            now + TTL,
            now,
        )
        .expect("prompt");
    grants.invalidate(&read.target);
    for permit in [&first, &second, &image] {
        assert!(permit.cancellation().cancelled(now));
    }
    assert!(grants.resolve(&caller(), pending, true, now).is_err());
    assert!(grants.acquire(&caller(), &audio(), now).is_ok());
}

#[tokio::test]
async fn terminal_events_wake_pending_consent_and_work_and_prevent_reopening() {
    for reason in [
        Revocation::Disconnect,
        Revocation::Lock,
        Revocation::Stop,
        Revocation::Restart,
        Revocation::Timeout,
        Revocation::Denied,
    ] {
        let now = Instant::now();
        let mut grants = session(now);
        approve(&mut grants, &audio(), 1, now);
        let read = grants.acquire(&caller(), &audio(), now).expect("read");
        let pending = grants
            .request(&caller(), surface(Capability::Inspect), 2, now + TTL, now)
            .expect("prompt");
        let waits = async {
            tokio::join!(
                read.cancellation().wait(),
                pending.cancellation().wait(),
                async {
                    tokio::task::yield_now().await;
                    grants.revoke(reason);
                }
            );
        };
        tokio::time::timeout(Duration::from_secs(1), waits)
            .await
            .expect("both cancelled");
        assert_eq!(grants.revocation(), Some(reason));
        assert!(grants.resolve(&caller(), pending, true, now).is_err());
        assert!(grants.finish(&caller(), &audio(), read, now).is_err());
        assert!(
            grants
                .request(&caller(), audio(), 1, now + TTL, now)
                .is_err()
        );
    }
}

#[test]
fn denial_and_expiry_cancel_work_and_ignore_late_consent() {
    let now = Instant::now();
    let mut grants = session(now);
    let until = now + TTL;
    let prompt = grants
        .request(&caller(), audio(), 1, until, now)
        .expect("prompt");
    assert!(prompt.cancellation().cancelled(until));
    assert!(grants.resolve(&caller(), prompt, true, until).is_err());
    assert!(grants.acquire(&caller(), &audio(), until).is_err());

    let mut grants = session(now);
    approve(&mut grants, &audio(), 1, now);
    let read = grants.acquire(&caller(), &audio(), now).expect("read");
    assert!(read.cancellation().cancelled(until));
    assert!(grants.finish(&caller(), &audio(), read, until).is_err());
    assert!(grants.acquire(&caller(), &audio(), now + TTL * 2).is_err());
    assert_eq!(grants.revocation(), Some(Revocation::Timeout));

    let mut grants = session(now);
    approve(&mut grants, &audio(), 1, now);
    let read = grants.acquire(&caller(), &audio(), now).expect("read");
    let prompt = grants
        .request(&caller(), surface(Capability::Inspect), 1, until, now)
        .expect("prompt");
    assert_eq!(
        grants.resolve(&caller(), prompt, false, now),
        Err(ErrorCode::Denied)
    );
    assert!(read.cancellation().cancelled(now));
    assert!(grants.finish(&caller(), &audio(), read, now).is_err());
}

#[test]
fn reconnect_and_replaced_consent_never_reuse_an_approval_or_permit() {
    let now = Instant::now();
    let mut old = session(now);
    approve(&mut old, &audio(), 1, now);
    let permit = old.acquire(&caller(), &audio(), now).expect("read");
    let old_prompt = old
        .request(&caller(), surface(Capability::Inspect), 1, now + TTL, now)
        .expect("old prompt");
    drop(old);
    assert!(old_prompt.cancellation().cancelled(now));
    assert!(permit.cancellation().cancelled(now));
    let mut new = session(now);
    assert!(new.acquire(&caller(), &audio(), now).is_err());
    let superseded = new
        .request(&caller(), audio(), 1, now + TTL, now)
        .expect("superseded");
    let current = new
        .request(&caller(), audio(), 1, now + TTL, now)
        .expect("current");
    assert!(superseded.cancellation().cancelled(now));
    assert!(new.resolve(&caller(), old_prompt, true, now).is_err());
    assert!(new.resolve(&caller(), superseded, true, now).is_err());
    new.resolve(&caller(), current, true, now)
        .expect("fresh approval");
    assert!(new.finish(&caller(), &audio(), permit, now).is_err());
    assert!(new.acquire(&caller(), &audio(), now).is_ok());
}

#[test]
fn invalid_and_over_budget_requests_fail_closed() {
    let now = Instant::now();
    let mut grants = session(now);
    for (access, uses, until) in [
        (audio(), 0, now + TTL),
        (audio(), 2, now + TTL),
        (audio(), 1, now),
        (audio(), 1, now + TTL * 3),
        (surface(Capability::ForegroundInput), 1, now + TTL),
        (surface(Capability::AudioInspect), 1, now + TTL),
        (
            Access {
                capability: Capability::AudioSetMuted,
                ..audio()
            },
            1,
            now + TTL,
        ),
        (
            Access {
                target: Target::Surface(String::new()),
                ..surface(Capability::Inspect)
            },
            1,
            now + TTL,
        ),
    ] {
        assert!(grants.request(&caller(), access, uses, until, now).is_err());
    }
    for i in 0..MAX_GRANTS {
        approve(
            &mut grants,
            &Access {
                target: Target::Reference(format!("r{i}")),
                ..surface(Capability::Inspect)
            },
            1,
            now,
        );
    }
    assert_eq!(
        grants
            .request(&caller(), audio(), 1, now + TTL, now)
            .expect_err("table full"),
        ErrorCode::Unavailable
    );
}

#[test]
fn a_new_target_generation_retires_all_previous_capabilities() {
    let now = Instant::now();
    let mut grants = session(now);
    let read = surface(Capability::Inspect);
    let capture = surface(Capability::Capture);
    approve(&mut grants, &read, 2, now);
    approve(&mut grants, &capture, 1, now);
    let first = grants.acquire(&caller(), &read, now).expect("first");
    let replaced = Access {
        generation: read.generation + 1,
        ..read.clone()
    };
    approve(&mut grants, &replaced, 1, now);
    assert!(first.cancellation().cancelled(now));
    assert!(grants.finish(&caller(), &replaced, first, now).is_err());
    assert!(grants.acquire(&caller(), &capture, now).is_err());
    assert!(grants.acquire(&caller(), &read, now).is_err());
    assert!(grants.acquire(&caller(), &replaced, now).is_ok());
}
