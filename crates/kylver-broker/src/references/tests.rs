// SPDX-License-Identifier: MIT

use std::num::NonZeroU32;
use std::time::Duration;

use kylver_protocol::automation::Isolation;

use super::*;

mod batch;

const TTL: Duration = Duration::from_secs(5);

struct Session {
    now: Instant,
    caller: Caller,
    refs: References,
}

impl Session {
    fn new() -> Self {
        let caller = Caller {
            uid: 1000,
            pid: NonZeroU32::MIN,
            process_generation: 12,
            session: "s1".into(),
            isolation: Isolation::LocalUnconfined,
        };
        let now = Instant::now();
        let grants = Grants::new(caller.clone(), now + TTL * 2).expect("session");
        Self {
            now,
            caller,
            refs: References::new(grants),
        }
    }

    fn approve(&mut self, access: &Access, uses: u16) {
        let consent = self
            .refs
            .request(&self.caller, access.clone(), uses, self.now + TTL, self.now)
            .expect("consent");
        self.refs
            .decide(&self.caller, consent, true, self.now)
            .expect("approval");
    }

    fn permit(&mut self, access: &Access) -> Permit {
        self.refs
            .acquire(&self.caller, access, self.now)
            .expect("authorized")
    }

    fn bind(&mut self, access: &Access, snapshot: Snapshot) -> Result<String, ErrorCode> {
        let permit = self.permit(access);
        self.refs.bind(
            Delivery {
                caller: &self.caller,
                access,
                permit,
                now: self.now,
            },
            snapshot,
        )
    }

    fn resolve(
        &mut self,
        access: &Access,
        id: &str,
        current: Option<Snapshot>,
    ) -> Result<Snapshot, ErrorCode> {
        let permit = self.permit(access);
        self.refs.resolve(
            Delivery {
                caller: &self.caller,
                access,
                permit,
                now: self.now,
            },
            id,
            None,
            |_| current,
        )
    }
}

fn audio() -> Snapshot {
    Snapshot {
        identity: Identity::DefaultOutput(42),
        owner_generation: 2,
        revision: 7,
        structural_revision: 31,
        protected: false,
    }
}

fn visual(item: Item) -> Snapshot {
    Snapshot {
        identity: Identity::Visual {
            surface: "s2".into(),
            output: Output {
                target: "o3".into(),
                output_epoch: 3,
            },
            item,
        },
        ..audio()
    }
}

fn row(key: &str) -> Snapshot {
    visual(Item::Control {
        node: 2,
        item: key.into(),
    })
}

fn inspect() -> Access {
    Access {
        capability: Capability::Inspect,
        target: Target::Surface("s2".into()),
        generation: 2,
    }
}

fn action(id: String) -> Access {
    Access {
        capability: Capability::SemanticAct,
        target: Target::Reference(id),
        generation: 2,
    }
}

#[test]
fn references_survive_unrelated_ticks_but_not_reused_device_ids() {
    let mut session = Session::new();
    let read = Access {
        capability: Capability::AudioInspect,
        target: Target::DefaultAudio,
        generation: 2,
    };
    session.approve(&read, 1);
    let id = session.bind(&read, audio()).expect("device");
    assert_eq!(
        session
            .refs
            .acquire(&session.caller, &read, session.now)
            .expect_err("consumed"),
        ErrorCode::Denied
    );
    let action = Access {
        capability: Capability::AudioSetMuted,
        target: Target::Reference(id.clone()),
        generation: 2,
    };
    session.approve(&action, 3);
    let tick = Snapshot {
        structural_revision: 500,
        ..audio()
    };
    assert_eq!(session.resolve(&action, &id, Some(tick.clone())), Ok(tick));
    let reused = Snapshot {
        owner_generation: 3,
        ..audio()
    };
    assert_eq!(
        session.resolve(&action, &id, Some(reused)),
        Err(ErrorCode::StaleTarget)
    );
    assert!(
        session
            .refs
            .acquire(&session.caller, &action, session.now)
            .is_err()
    );
}

#[test]
fn stale_items_remain_retired_after_replacement_or_disappearance() {
    let mut hotplug = visual(Item::Output);
    if let Identity::Visual { output, .. } = &mut hotplug.identity {
        output.output_epoch += 1;
    }
    for (before, after) in [
        (row("first"), Some(row("second"))),
        (
            row("first"),
            Some(Snapshot {
                revision: 8,
                ..row("first")
            }),
        ),
        (visual(Item::Output), Some(hotplug)),
        (
            visual(Item::Window(4)),
            Some(Snapshot {
                owner_generation: 4,
                ..visual(Item::Window(4))
            }),
        ),
        (visual(Item::Panel("settings".into())), None),
    ] {
        let mut s = Session::new();
        s.approve(&inspect(), 4);
        let id = s.bind(&inspect(), before.clone()).expect("bound");
        assert_eq!(
            s.resolve(&inspect(), &id, after),
            Err(ErrorCode::StaleTarget)
        );
        assert_eq!(
            s.resolve(&inspect(), &id, Some(before.clone())),
            Err(ErrorCode::StaleTarget)
        );
        assert_ne!(s.bind(&inspect(), before).expect("new"), id);
    }
}

#[test]
fn references_do_not_transfer_between_reconnected_sessions() {
    let mut a = Session::new();
    let mut b = Session::new();
    a.approve(&inspect(), 3);
    b.approve(&inspect(), 3);
    let old = a.bind(&inspect(), row("first")).expect("first");
    let new = b.bind(&inspect(), row("first")).expect("second");
    assert_ne!(old, new);
    assert_eq!(
        b.resolve(&inspect(), &old, Some(row("first"))),
        Err(ErrorCode::StaleTarget)
    );
    let permit = a.permit(&inspect());
    let delivery = Delivery {
        caller: &b.caller,
        access: &inspect(),
        permit,
        now: b.now,
    };
    assert_eq!(
        b.refs
            .resolve(delivery, &new, None, |_| panic!("wrong permit")),
        Err(ErrorCode::Revoked)
    );
}

#[test]
fn delivery_requires_the_authorized_scope_and_current_revision() {
    let mut s = Session::new();
    let other = Access {
        target: Target::Surface("s3".into()),
        ..inspect()
    };
    s.approve(&inspect(), 5);
    s.approve(&other, 2);
    assert_eq!(s.bind(&other, row("a")), Err(ErrorCode::Denied));
    let id = s.bind(&inspect(), row("a")).expect("authorized");
    assert_eq!(
        s.resolve(&other, &id, Some(row("a"))),
        Err(ErrorCode::Denied)
    );
    let permit = s.permit(&inspect());
    let delivery = Delivery {
        caller: &s.caller,
        access: &inspect(),
        permit,
        now: s.now,
    };
    assert_eq!(
        s.refs
            .resolve(delivery, &id, Some(5), |_| panic!("old revision")),
        Err(ErrorCode::StaleTarget)
    );
    assert_eq!(s.bind(&inspect(), row("a")), Ok(id.clone()));
    let protected = Snapshot {
        protected: true,
        ..row("a")
    };
    assert_eq!(
        s.resolve(&inspect(), &id, Some(protected)),
        Err(ErrorCode::ProtectedSurface)
    );
    assert!(s.refs.acquire(&s.caller, &inspect(), s.now).is_err());
    s.approve(&inspect(), 1);
    assert_eq!(
        s.resolve(&inspect(), &id, Some(row("a"))),
        Err(ErrorCode::StaleTarget)
    );
}

#[test]
fn rebind_and_invalidation_cancel_pending_access_to_the_previous_item() {
    let mut s = Session::new();
    s.approve(&inspect(), 4);
    let mut id = s.bind(&inspect(), row("abc")).expect("first");
    for replacement in [true, false] {
        let action = action(id.clone());
        s.approve(&action, 1);
        let permit = s.permit(&action);
        if replacement {
            id = s.bind(&inspect(), row("xyz")).expect("second");
        } else {
            s.refs.invalidate(&inspect().target);
        }
        assert!(permit.cancellation().cancelled(s.now));
    }
}

#[test]
fn lock_and_expiry_stop_in_flight_lookups() {
    for lock in [true, false] {
        let mut s = Session::new();
        s.approve(&inspect(), 2);
        let id = s.bind(&inspect(), row("abc")).expect("bound");
        let permit = s.permit(&inspect());
        if lock {
            s.refs.revoke(Revocation::Lock);
        } else {
            s.now += TTL;
        }
        let delivery = Delivery {
            caller: &s.caller,
            access: &inspect(),
            permit,
            now: s.now,
        };
        assert_eq!(
            s.refs.resolve(delivery, &id, None, |_| panic!("revoked")),
            Err(ErrorCode::Revoked)
        );
    }
}

#[test]
fn table_and_keys_are_bounded_without_eviction_or_recycling() {
    let mut s = Session::new();
    s.approve(&inspect(), MAX_BINDINGS as u16 + 4);
    assert_eq!(
        s.bind(&inspect(), row(&"x".repeat(257))),
        Err(ErrorCode::InvalidArgument)
    );
    let first = s.bind(&inspect(), visual(Item::Window(0))).expect("first");
    for id in 1..MAX_BINDINGS {
        s.bind(&inspect(), visual(Item::Window(id as u64)))
            .expect("capacity");
    }
    assert_eq!(s.bind(&inspect(), row("a")), Err(ErrorCode::Unavailable));
    assert_eq!(s.bind(&inspect(), visual(Item::Window(0))), Ok(first));
}

#[test]
fn protected_bind_retires_the_scope_and_all_pending_work() {
    let mut s = Session::new();
    s.approve(&inspect(), 3);
    let first = s.bind(&inspect(), row("a")).expect("first");
    let action = action(first);
    s.approve(&action, 1);
    let permit = s.permit(&action);
    assert_eq!(
        s.bind(
            &inspect(),
            Snapshot {
                protected: true,
                ..row("a")
            }
        ),
        Err(ErrorCode::ProtectedSurface)
    );
    assert!(permit.cancellation().cancelled(s.now));
    assert!(s.refs.acquire(&s.caller, &inspect(), s.now).is_err());
}

fn unrelated_row() -> Snapshot {
    let mut unrelated = row("a");
    if let Identity::Visual { surface, .. } = &mut unrelated.identity {
        *surface = "s3".into();
    }
    unrelated
}

fn surface_changes() -> [Snapshot; 3] {
    let mut reconnected = row("a");
    if let Identity::Visual { output, .. } = &mut reconnected.identity {
        output.output_epoch += 1;
    }
    [
        Snapshot {
            protected: true,
            ..row("a")
        },
        Snapshot {
            owner_generation: 3,
            ..row("a")
        },
        reconnected,
    ]
}

#[test]
fn surface_changes_cancel_sibling_permits_without_disturbing_other_surfaces() {
    for changed in surface_changes() {
        let mut s = Session::new();
        let other = Access {
            target: Target::Surface("s3".into()),
            ..inspect()
        };
        let unrelated = unrelated_row();
        s.approve(&other, 2);
        let unaffected = s.bind(&other, unrelated.clone()).expect("unrelated");
        s.approve(&inspect(), 3);
        let first = s.bind(&inspect(), row("a")).expect("first");
        let second = visual(Item::Control {
            node: 3,
            item: "b".into(),
        });
        let sibling = s.bind(&inspect(), second.clone()).expect("sibling");
        let pending = action(sibling.clone());
        s.approve(&pending, 1);
        let permit = s.permit(&pending);
        let target = action(first.clone());
        s.approve(&target, 1);
        let expected = if changed.protected {
            ErrorCode::ProtectedSurface
        } else {
            ErrorCode::StaleTarget
        };
        assert_eq!(s.resolve(&target, &first, Some(changed)), Err(expected));
        assert!(permit.cancellation().cancelled(s.now));
        assert_eq!(
            s.resolve(&other, &unaffected, Some(unrelated.clone())),
            Ok(unrelated)
        );
        s.approve(&inspect(), 1);
        assert_eq!(
            s.resolve(&inspect(), &sibling, Some(second)),
            Err(ErrorCode::StaleTarget)
        );
    }
}

#[test]
fn bind_rejecting_a_new_owner_retires_the_previous_generation() {
    for protected in [false, true] {
        let mut s = Session::new();
        s.approve(&inspect(), 4);
        let first = s.bind(&inspect(), row("a")).expect("first");
        let second = visual(Item::Control {
            node: 3,
            item: "b".into(),
        });
        let sibling = s.bind(&inspect(), second.clone()).expect("sibling");
        let pending = action(sibling.clone());
        s.approve(&pending, 1);
        let permit = s.permit(&pending);
        let changed = Snapshot {
            owner_generation: 3,
            protected,
            ..row("a")
        };
        let other = Access {
            target: Target::Surface("s3".into()),
            ..inspect()
        };
        let unrelated = unrelated_row();
        s.approve(&other, 3);
        let unaffected = s.bind(&other, unrelated.clone()).expect("unrelated");
        let write = Access {
            capability: Capability::SemanticAct,
            ..inspect()
        };
        s.approve(&write, 1);
        assert_eq!(s.bind(&write, changed.clone()), Err(ErrorCode::Denied));
        assert_eq!(s.bind(&other, changed.clone()), Err(ErrorCode::Denied));
        assert!(!permit.cancellation().cancelled(s.now));
        let expected = if protected {
            ErrorCode::ProtectedSurface
        } else {
            ErrorCode::Denied
        };
        assert_eq!(s.bind(&inspect(), changed), Err(expected));
        assert!(permit.cancellation().cancelled(s.now));
        assert!(s.refs.acquire(&s.caller, &inspect(), s.now).is_err());
        assert_eq!(
            s.resolve(&other, &unaffected, Some(unrelated.clone())),
            Ok(unrelated)
        );
        s.approve(&inspect(), 2);
        for (id, prior) in [(first, row("a")), (sibling, second)] {
            assert_eq!(
                s.resolve(&inspect(), &id, Some(prior)),
                Err(ErrorCode::StaleTarget)
            );
        }
    }
}
