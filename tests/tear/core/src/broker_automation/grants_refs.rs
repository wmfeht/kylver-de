// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_broker::grants::{Access, Caller, Consent, Grants, Permit, Revocation, Target};
use kylver_broker::references::{Delivery, Identity, Item, References, Snapshot};
use kylver_protocol::automation::{Capability, ErrorCode, Isolation, Output};

use super::{BrokerApp, make_caller};

pub(super) struct RequestSpec {
    pub cap_idx: u8,
    pub target_idx: u8,
    pub uses: u16,
    pub approve: bool,
    pub ttl_secs: u64,
    pub wrong_caller: bool,
}

pub(super) struct AcquireSpec {
    pub cap_idx: u8,
    pub target_idx: u8,
    pub revoke_midflight: bool,
}

pub(super) struct BindSpec {
    pub surface_idx: u8,
    pub node: u64,
    pub revision: u64,
    pub protected: bool,
    pub wrong_gen: bool,
}

pub(super) struct ResolveSpec {
    pub expected_rev: Option<u64>,
    pub live_rev: Option<u64>,
    pub live_protected: bool,
    pub supersede_output: bool,
}

fn cap_from(idx: u8) -> Capability {
    match idx % 6 {
        0 => Capability::Inspect,
        1 => Capability::SemanticAct,
        2 => Capability::ForegroundInput,
        3 => Capability::Capture,
        4 => Capability::AudioInspect,
        _ => Capability::AudioSetMuted,
    }
}

fn target_from(idx: u8) -> Target {
    match idx % 4 {
        0 => Target::Surface("surf-a".to_owned()),
        1 => Target::Surface("surf-b".to_owned()),
        2 => Target::Reference("ref-1".to_owned()),
        _ => Target::DefaultAudio,
    }
}

pub(super) fn request_resolve(app: &mut BrokerApp, spec: RequestSpec) {
    app.err = run_request_resolve(app, spec).err();
}

fn run_request_resolve(app: &mut BrokerApp, spec: RequestSpec) -> Result<(), (String, String)> {
    let who = if spec.wrong_caller {
        make_caller(true, 2000, "sess-main")
    } else {
        app.caller.clone()
    };
    let access = Access {
        capability: cap_from(spec.cap_idx),
        target: target_from(spec.target_idx),
        generation: 1,
    };
    let until = app.clock + Duration::from_secs(spec.ttl_secs);
    let session_live = app.grants.revocation().is_none() && app.clock < app.deadline;
    let res = app
        .grants
        .request(&who, access.clone(), spec.uses, until, app.clock);

    if spec.wrong_caller && session_live {
        return expect_wrong_caller_denied(res);
    }
    check_sandbox_requirement(&app.caller, &access, res.is_ok())?;
    let Ok(consent) = res else {
        return Ok(());
    };
    verify_resolve_outcome(app, &who, &access, (consent, spec.approve))
}

fn expect_wrong_caller_denied(res: Result<Consent, ErrorCode>) -> Result<(), (String, String)> {
    if res.err() != Some(ErrorCode::Denied) {
        return Err((
            "grant-wrong-caller-denied".to_owned(),
            "wrong caller was not Denied".to_owned(),
        ));
    }
    Ok(())
}

fn check_sandbox_requirement(
    caller: &Caller,
    access: &Access,
    granted: bool,
) -> Result<(), (String, String)> {
    let violates = access.capability == Capability::ForegroundInput
        && caller.isolation != Isolation::Sandboxed;
    if violates && granted {
        return Err((
            "grant-foreground-requires-sandbox".to_owned(),
            "ForegroundInput granted to non-sandboxed caller".to_owned(),
        ));
    }
    Ok(())
}

fn verify_resolve_outcome(
    app: &mut BrokerApp,
    who: &Caller,
    access: &Access,
    (consent, approve): (Consent, bool),
) -> Result<(), (String, String)> {
    let resolve_res = app.grants.resolve(who, consent, approve, app.clock);
    if !approve {
        if resolve_res != Err(ErrorCode::Denied)
            || app.grants.revocation() != Some(Revocation::Denied)
        {
            return Err((
                "grant-deny-revokes-session".to_owned(),
                format!("deny did not revoke session: {resolve_res:?}"),
            ));
        }
        return Ok(());
    }
    if resolve_res.is_ok() && app.grants.has_active(who, access, app.clock).is_err() {
        return Err((
            "grant-approved-active".to_owned(),
            "approved grant was not active immediately".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn acquire_finish(app: &mut BrokerApp, spec: AcquireSpec) {
    let access = Access {
        capability: cap_from(spec.cap_idx),
        target: target_from(spec.target_idx),
        generation: 1,
    };
    let Ok(permit) = app.grants.acquire(&app.caller, &access, app.clock) else {
        return;
    };
    app.err = if spec.revoke_midflight {
        verify_midflight_revoke(app, &access, permit)
    } else {
        app.grants
            .finish(&app.caller, &access, permit, app.clock)
            .map_err(|e| {
                (
                    "grant-finish-valid".to_owned(),
                    format!("finish failed: {e:?}"),
                )
            })
    }
    .err();
}

fn verify_midflight_revoke(
    app: &mut BrokerApp,
    access: &Access,
    permit: Permit,
) -> Result<(), (String, String)> {
    app.grants.revoke(Revocation::Stop);
    if !permit.cancellation().cancelled(app.clock) {
        return Err((
            "grant-revoke-cancels-permit".to_owned(),
            "revoke did not cancel in-flight permit".to_owned(),
        ));
    }
    if app
        .grants
        .finish(&app.caller, access, permit, app.clock)
        .is_ok()
    {
        return Err((
            "grant-revoked-finish-fails".to_owned(),
            "finish succeeded after revocation".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn invalidate_target(app: &mut BrokerApp, target_idx: u8) {
    let prev = app.grants.invalidation_epoch();
    let target = target_from(target_idx);
    app.grants.invalidate(&target);
    if app.grants.invalidation_epoch() != prev.wrapping_add(1) {
        app.err = Some((
            "grant-invalidation-epoch-bump".to_owned(),
            "invalidate did not increment invalidation_epoch".to_owned(),
        ));
    }
}

pub(super) fn reset_session(app: &mut BrokerApp, sandboxed: bool) {
    app.deadline = app.clock + Duration::from_secs(120);
    app.caller = make_caller(sandboxed, 1000, "sess-main");
    if let Ok(grants) = Grants::new(app.caller.clone(), app.deadline) {
        app.grants = grants;
    }
    app.ref_grants_caller = make_caller(sandboxed, 1000, "sess-refs");
    if let Ok(rg) = Grants::new(app.ref_grants_caller.clone(), app.deadline) {
        app.refs = References::new(rg);
        app.last_bound_ref = None;
    }
}

fn grant_ref_permit(app: &mut BrokerApp, access: &Access, uses: u16) -> Option<Permit> {
    let until = app.clock + Duration::from_secs(30);
    if until > app.deadline {
        return None;
    }
    let consent = app
        .refs
        .request(
            &app.ref_grants_caller,
            access.clone(),
            uses,
            until,
            app.clock,
        )
        .ok()?;
    app.refs
        .decide(&app.ref_grants_caller, consent, true, app.clock)
        .ok()?;
    app.refs
        .acquire(&app.ref_grants_caller, access, app.clock)
        .ok()
}

fn build_ref_snapshot(surface: &str, spec: &BindSpec) -> Snapshot {
    Snapshot {
        identity: Identity::Visual {
            surface: surface.to_owned(),
            output: Output {
                target: "DP-1".to_owned(),
                output_epoch: 1,
            },
            item: Item::Control {
                node: spec.node,
                item: "btn".to_owned(),
            },
        },
        owner_generation: if spec.wrong_gen { 99 } else { 1 },
        revision: spec.revision,
        structural_revision: 1,
        protected: spec.protected,
    }
}

pub(super) fn bind_ref(app: &mut BrokerApp, spec: BindSpec) {
    let surface = if spec.surface_idx.is_multiple_of(2) {
        "surf-a"
    } else {
        "surf-b"
    };
    let access = Access {
        capability: Capability::Inspect,
        target: Target::Surface(surface.to_owned()),
        generation: 1,
    };
    let Some(permit) = grant_ref_permit(app, &access, 2) else {
        return;
    };
    let snap = build_ref_snapshot(surface, &spec);
    let delivery = Delivery {
        caller: &app.ref_grants_caller,
        access: &access,
        permit,
        now: app.clock,
    };
    let res = app.refs.bind(delivery, snap.clone());
    app.err = verify_bind_result(app, &access, &spec, (snap, res)).err();
}

fn verify_bind_result(
    app: &mut BrokerApp,
    access: &Access,
    spec: &BindSpec,
    (snap, res): (Snapshot, Result<String, ErrorCode>),
) -> Result<(), (String, String)> {
    if spec.protected {
        app.last_bound_ref = None;
        return expect_err(res, ErrorCode::ProtectedSurface, "ref-protected-rejected");
    }
    if spec.wrong_gen {
        return expect_err(res, ErrorCode::Denied, "ref-wrong-gen-denied");
    }
    let id1 = res.map_err(|e| ("ref-bind-valid".to_owned(), format!("bind failed: {e:?}")))?;
    verify_stable_rebind(app, access, snap, &id1)?;
    app.last_bound_ref = Some((id1, spec.revision));
    Ok(())
}

fn verify_stable_rebind(
    app: &mut BrokerApp,
    access: &Access,
    snap: Snapshot,
    id1: &str,
) -> Result<(), (String, String)> {
    let Some(permit2) = app
        .refs
        .acquire(&app.ref_grants_caller, access, app.clock)
        .ok()
    else {
        return Ok(());
    };
    let d2 = Delivery {
        caller: &app.ref_grants_caller,
        access,
        permit: permit2,
        now: app.clock,
    };
    if let Ok(id2) = app.refs.bind(d2, snap)
        && id2 != id1
    {
        return Err((
            "ref-id-stable-same-snapshot".to_owned(),
            format!("same snapshot minted different ref ids: {id1} vs {id2}"),
        ));
    }
    Ok(())
}

fn expect_err<T: std::fmt::Debug>(
    res: Result<T, ErrorCode>,
    expected: ErrorCode,
    name: &str,
) -> Result<(), (String, String)> {
    if res.err() != Some(expected) {
        return Err((
            name.to_owned(),
            format!("expected {expected:?}, got unexpected result"),
        ));
    }
    Ok(())
}

pub(super) fn resolve_ref(app: &mut BrokerApp, spec: ResolveSpec) {
    let Some((ref_id, bound_rev)) = app.last_bound_ref.clone() else {
        return;
    };
    let access = Access {
        capability: Capability::SemanticAct,
        target: Target::Reference(ref_id.clone()),
        generation: 1,
    };
    let Some(permit) = grant_ref_permit(app, &access, 1) else {
        return;
    };
    let delivery = Delivery {
        caller: &app.ref_grants_caller,
        access: &access,
        permit,
        now: app.clock,
    };
    let res = app
        .refs
        .resolve(delivery, &ref_id, spec.expected_rev, |ident| {
            lookup_snapshot(ident, &spec)
        });
    app.err = verify_resolve_ref(app, bound_rev, &spec, res).err();
}

fn lookup_snapshot(ident: &Identity, spec: &ResolveSpec) -> Option<Snapshot> {
    let rev = spec.live_rev?;
    let mut identity = ident.clone();
    if spec.supersede_output
        && let Identity::Visual { output, .. } = &mut identity
    {
        output.output_epoch += 1;
    }
    Some(Snapshot {
        identity,
        owner_generation: 1,
        revision: rev,
        structural_revision: 1,
        protected: spec.live_protected,
    })
}

fn verify_resolve_ref(
    app: &mut BrokerApp,
    bound_rev: u64,
    spec: &ResolveSpec,
    res: Result<Snapshot, ErrorCode>,
) -> Result<(), (String, String)> {
    if spec.expected_rev.is_some_and(|r| r != bound_rev) {
        return expect_err(
            res,
            ErrorCode::StaleTarget,
            "ref-resolve-expected-rev-stale",
        );
    }
    let stale_lookup =
        spec.live_rev.is_none() || spec.supersede_output || spec.live_rev != Some(bound_rev);
    if stale_lookup {
        app.last_bound_ref = None;
        if !spec.live_protected {
            return expect_err(res, ErrorCode::StaleTarget, "ref-resolve-stale");
        }
        return Ok(());
    }
    if spec.live_protected {
        app.last_bound_ref = None;
        return expect_err(res, ErrorCode::ProtectedSurface, "ref-resolve-protected");
    }
    res.map(|_| ()).map_err(|e| {
        (
            "ref-resolve-valid".to_owned(),
            format!("resolve failed: {e:?}"),
        )
    })
}
