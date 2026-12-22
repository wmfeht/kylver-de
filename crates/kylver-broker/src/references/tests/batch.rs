// SPDX-License-Identifier: MIT

use super::*;

impl Session {
    fn batch(&mut self, access: &Access, current: Vec<Snapshot>) -> Result<Vec<String>, ErrorCode> {
        let permit = self.permit(access);
        self.refs.bind_batch(
            Delivery {
                caller: &self.caller,
                access,
                permit,
                now: self.now,
            },
            current,
        )
    }
}

#[test]
fn one_permit_binds_an_ordered_observation_even_when_empty() {
    let mut s = Session::new();
    s.approve(&inspect(), 3);
    let panel = visual(Item::Panel("bar".into()));
    let ids = s
        .batch(&inspect(), vec![panel.clone(), row("a")])
        .expect("observation");
    assert_eq!(ids.len(), 2);
    assert!(ids[0].starts_with('s'));
    assert!(ids[1].starts_with('b'));
    assert_eq!(
        s.batch(&inspect(), vec![row("a"), panel]),
        Ok(vec![ids[1].clone(), ids[0].clone()])
    );
    assert_eq!(s.batch(&inspect(), vec![]), Ok(vec![]));
    assert!(s.refs.acquire(&s.caller, &inspect(), s.now).is_err());
}

#[test]
fn empty_batches_still_require_a_live_surface_inspection() {
    let mut s = Session::new();
    for access in [
        Access {
            capability: Capability::AudioInspect,
            target: Target::DefaultAudio,
            generation: 2,
        },
        Access {
            capability: Capability::Capture,
            ..inspect()
        },
        Access {
            target: Target::Reference("b1".into()),
            ..inspect()
        },
    ] {
        s.approve(&access, 1);
        assert_eq!(s.batch(&access, vec![]), Err(ErrorCode::Denied));
    }
    s.approve(&inspect(), 1);
    let permit = s.permit(&inspect());
    s.refs.revoke(Revocation::Stop);
    let delivery = Delivery {
        caller: &s.caller,
        access: &inspect(),
        permit,
        now: s.now,
    };
    assert_eq!(s.refs.bind_batch(delivery, vec![]), Err(ErrorCode::Revoked));
}

#[test]
fn conflicting_or_malformed_observations_issue_no_references() {
    let mut s = Session::new();
    let [_, _, reconnected] = surface_changes();
    let panel = visual(Item::Panel("bar".into()));
    let stale = Snapshot {
        structural_revision: 30,
        ..row("a")
    };
    s.approve(&inspect(), 6);
    for snapshots in [
        vec![row("a"), row("a")],
        vec![row("a"), row("b")],
        vec![panel.clone(), reconnected],
        vec![panel.clone(), stale],
        vec![panel.clone(), row("")],
    ] {
        assert_eq!(
            s.batch(&inspect(), snapshots),
            Err(ErrorCode::InvalidArgument)
        );
    }
    assert_eq!(
        s.batch(&inspect(), vec![panel, unrelated_row()]),
        Err(ErrorCode::Denied)
    );
    assert!(s.refs.entries.is_empty());
    assert_eq!(s.refs.next, 0);
}

#[test]
fn protected_and_replaced_owners_cancel_in_flight_references() {
    let [protected, changed, _] = surface_changes();
    for (snapshots, error) in [
        (
            vec![visual(Item::Window(1)), protected.clone()],
            ErrorCode::ProtectedSurface,
        ),
        (
            vec![unrelated_row(), protected],
            ErrorCode::ProtectedSurface,
        ),
        (vec![visual(Item::Window(1)), changed], ErrorCode::Denied),
    ] {
        let mut s = Session::new();
        s.approve(&inspect(), 3);
        let first = s.bind(&inspect(), row("a")).expect("existing");
        let pending = action(first);
        s.approve(&pending, 1);
        let permit = s.permit(&pending);
        assert_eq!(s.batch(&inspect(), snapshots), Err(error));
        assert!(permit.cancellation().cancelled(s.now));
        assert!(s.refs.entries.is_empty());
        assert!(s.refs.acquire(&s.caller, &inspect(), s.now).is_err());
    }
}

#[test]
fn replacements_only_retire_existing_references_if_the_whole_batch_fits() {
    let mut s = Session::new();
    s.approve(&inspect(), 3);
    let mut full = vec![row("a")];
    full.extend((1..MAX_BINDINGS as u64).map(|n| visual(Item::Window(n))));
    let ids = s.batch(&inspect(), full).expect("capacity");
    let pending = action(ids[0].clone());
    s.approve(&pending, 1);
    let permit = s.permit(&pending);
    let overflow = vec![row("b"), visual(Item::Window(0))];
    assert_eq!(s.batch(&inspect(), overflow), Err(ErrorCode::Unavailable));
    assert_eq!(s.refs.next, MAX_BINDINGS as u64);
    assert_eq!(s.refs.entries[0].id, ids[0]);
    assert!(!permit.cancellation().cancelled(s.now));
    let replacement = vec![row("b"), visual(Item::Window(1))];
    let updated = s.batch(&inspect(), replacement).expect("replace");
    assert_ne!(updated[0], ids[0]);
    assert_eq!(updated[1], ids[1]);
    assert!(permit.cancellation().cancelled(s.now));
}
