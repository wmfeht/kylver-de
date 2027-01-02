// SPDX-License-Identifier: MIT

mod grants;
mod ipc;
mod policy;
mod services_proc;

use std::collections::BTreeMap;

use kylver_shell_core::desktop_permissions::{
    AuditLog, DispatchTicket, GrantBinding, GrantDecision, GrantStore, InboundIpcRegistry,
    PlacementInteractionState, PolicyConfig, PolicyEnforcer,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

pub(crate) const PLACEMENTS: &[&str] = &["desk-a", "desk-b", "desk-c"];
pub(crate) const RULES: &[&str] = &["uptime", "play-pause", "set-units"];
pub(crate) const EFFECT_KEYS: &[&str] = &["sample", "transport", "extra-1", "extra-2"];
pub(crate) const NODE_KEYS: &[&str] = &["play-btn", "other-btn"];
pub(crate) const TIMER_KEYS: &[&str] = &["refresh", "other-timer"];
pub(crate) const DIGESTS: &[&str] = &["digest-1", "digest-2"];
pub(crate) const FINGERPRINTS: &[&str] = &["fp-1", "fp-2"];
pub(crate) const INBOUND_ACTIONS: &[&str] = &["set-units", "alt-units"];
pub(crate) const INBOUND_ARGS: &[&str] = &["short", "long", "invalid"];
pub(crate) const PACKAGE_ID: &str = "local.desk-status";

pub(crate) const MAX_INST_IN_FLIGHT: usize = 2;
pub(crate) const MAX_PKG_IN_FLIGHT: usize = 3;
pub(crate) const AUDIT_CAP: usize = 16;

pub(crate) type CheckResult = Result<(), (String, String)>;

pub(crate) fn fail(tag: &str, msg: impl Into<String>) -> CheckResult {
    Err((tag.to_owned(), msg.into()))
}

pub(crate) fn ensure(cond: bool, tag: &str, msg: impl Into<String>) -> CheckResult {
    if cond { Ok(()) } else { fail(tag, msg) }
}

pub(crate) fn pick(list: &'static [&'static str], idx: u8) -> &'static str {
    list[(idx as usize) % list.len()]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DesktopPermissionsAction {
    GrantSet {
        placement: u8,
        rule: u8,
        user_origin: bool,
        digest: u8,
        fp: u8,
        decision: u8,
    },
    GrantCheckBinding {
        placement: u8,
        rule: u8,
        user_origin: bool,
        digest: u8,
        fp: u8,
    },
    GrantReconcile {
        placement: u8,
        rule: u8,
        user_origin: bool,
        digest: u8,
        fp: u8,
    },
    GrantRevokeRule {
        placement: u8,
        rule: u8,
    },
    GrantRevokePlacement {
        placement: u8,
    },
    GrantRemovePlacement {
        placement: u8,
    },
    GrantZeroConferral {
        src: u8,
        dst: u8,
    },
    GrantRoundTrip,
    GrantNegativeFiles,
    GrantRuleIndependence,
    PolicyActivate {
        placement: u8,
        gen_delta: u8,
    },
    PolicyDisable {
        placement: u8,
    },
    PolicyRemove {
        placement: u8,
    },
    PolicySetLocked {
        locked: bool,
    },
    PolicyRevokeRule {
        placement: u8,
        rule: u8,
    },
    PolicyDispatchActivate {
        placement: u8,
        rule: u8,
        effect: u8,
        node: u8,
        advance_ms: u64,
        min_interval_ms: u64,
    },
    PolicyDispatchTimer {
        placement: u8,
        rule: u8,
        effect: u8,
        timer_key: u8,
        rev: u64,
        advance_ms: u64,
        min_interval_ms: u64,
    },
    PolicyBadProvenance {
        placement: u8,
    },
    PolicyDeliverTicket {
        slot: usize,
        use_stale_rev: bool,
    },
    PolicyQuotaAndCooldown,
    OutboundMatrix,
    InboundRegister {
        placement: u8,
        action: u8,
        subscribed: bool,
        granted: bool,
    },
    InboundSetState {
        placement: u8,
        state: u8,
    },
    InboundUnregister {
        placement: u8,
    },
    InboundSubmit {
        placement: u8,
        action: u8,
        caller_ok: bool,
        peer_auth: bool,
        arg: u8,
        payload_bytes: usize,
        advance_ms: u64,
    },
    InboundEdgeMatrix,
    ServiceMatrix,
    ProcessRunnerMatrix,
    ProcStatMatrix,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShadowGrant {
    pub binding: GrantBinding,
    pub decision: GrantDecision,
    pub rev: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct TrackedTicket {
    pub ticket: DispatchTicket,
    pub expected_live: bool,
    pub delivered: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ShadowInbound {
    pub state: PlacementInteractionState,
    pub last_ms: Option<u64>,
}

pub struct DesktopPermissionsApp {
    pub(crate) grants: GrantStore,
    pub(crate) shadow_grants: BTreeMap<(String, String), ShadowGrant>,
    pub(crate) last_grant_rev: u64,
    pub(crate) policy: PolicyEnforcer,
    pub(crate) active_gens: BTreeMap<String, u64>,
    pub(crate) cooldowns: BTreeMap<(String, String), u64>,
    pub(crate) in_flight: BTreeMap<(String, String), (u64, String, u64)>,
    pub(crate) tickets: Vec<TrackedTicket>,
    pub(crate) locked: bool,
    pub(crate) now_ms: u64,
    pub(crate) inbound: InboundIpcRegistry,
    pub(crate) shadow_inbound: BTreeMap<(String, String), ShadowInbound>,
    pub(crate) inbound_states: BTreeMap<String, PlacementInteractionState>,
    pub(crate) steps: u64,
    pub(crate) err: Option<(String, String)>,
}

impl DesktopPermissionsApp {
    fn new() -> Self {
        Self {
            grants: GrantStore::new(),
            shadow_grants: BTreeMap::new(),
            last_grant_rev: 0,
            policy: PolicyEnforcer::new(PolicyConfig {
                max_in_flight_per_instance: MAX_INST_IN_FLIGHT,
                max_in_flight_per_package: MAX_PKG_IN_FLIGHT,
                audit_capacity: AUDIT_CAP,
            }),
            active_gens: BTreeMap::new(),
            cooldowns: BTreeMap::new(),
            in_flight: BTreeMap::new(),
            tickets: Vec::new(),
            locked: false,
            now_ms: 1_000,
            inbound: InboundIpcRegistry::new(100),
            shadow_inbound: BTreeMap::new(),
            inbound_states: BTreeMap::new(),
            steps: 0,
            err: None,
        }
    }

    fn apply(&mut self, action: DesktopPermissionsAction) -> CheckResult {
        use DesktopPermissionsAction::*;
        match action {
            GrantSet { .. }
            | GrantCheckBinding { .. }
            | GrantReconcile { .. }
            | GrantRevokeRule { .. }
            | GrantRevokePlacement { .. }
            | GrantRemovePlacement { .. }
            | GrantZeroConferral { .. }
            | GrantRoundTrip
            | GrantNegativeFiles
            | GrantRuleIndependence => grants::apply(self, action),
            PolicyActivate { .. }
            | PolicyDisable { .. }
            | PolicyRemove { .. }
            | PolicySetLocked { .. }
            | PolicyRevokeRule { .. }
            | PolicyDispatchActivate { .. }
            | PolicyDispatchTimer { .. }
            | PolicyBadProvenance { .. }
            | PolicyDeliverTicket { .. }
            | PolicyQuotaAndCooldown => policy::apply(self, action),
            OutboundMatrix
            | InboundRegister { .. }
            | InboundSetState { .. }
            | InboundUnregister { .. }
            | InboundSubmit { .. }
            | InboundEdgeMatrix => ipc::apply(self, action),
            ServiceMatrix | ProcessRunnerMatrix | ProcStatMatrix => services_proc::apply(action),
        }
    }

    fn check_invariants(&self) -> CheckResult {
        grants::check_shadow(self)?;
        ipc::check_shadow(self)?;
        check_audit_log(self.policy.audit_log())
    }
}

fn check_audit_log(log: &AuditLog) -> CheckResult {
    ensure(
        log.len() <= AUDIT_CAP,
        "audit-capacity-bound",
        format!("audit len {} exceeds cap {AUDIT_CAP}", log.len()),
    )?;
    let debug = format!("{:?}", log.entries());
    for forbidden in ["stdout", "stderr", "secret-payload", "--pretty"] {
        ensure(
            !debug.contains(forbidden),
            "audit-redacts-secrets",
            format!("audit log leaked forbidden token {forbidden:?}"),
        )?;
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
pub struct DesktopPermissionsSnap {
    pub grant_count: usize,
    pub last_grant_rev: u64,
    pub locked: bool,
    pub in_flight_count: usize,
    pub audit_len: usize,
    pub steps: u64,
}

pub struct DesktopPermissionsHost;

impl Host for DesktopPermissionsHost {
    type App = DesktopPermissionsApp;
    type Action = DesktopPermissionsAction;
    type Reply = ();
    type Snap = DesktopPermissionsSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<DesktopPermissionsApp, Failure> {
        Ok(DesktopPermissionsApp::new())
    }

    fn act(
        &self,
        app: &mut DesktopPermissionsApp,
        action: DesktopPermissionsAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        app.steps = app.steps.saturating_add(1);
        if let Err(err) = app.apply(action).and_then(|()| app.check_invariants()) {
            app.err = Some(err);
        }
        Ok(())
    }

    fn observe(
        &self,
        app: &DesktopPermissionsApp,
        _ctx: &HostCtx,
    ) -> Option<DesktopPermissionsSnap> {
        Some(DesktopPermissionsSnap {
            grant_count: app.grants.len(),
            last_grant_rev: app.last_grant_rev,
            locked: app.locked,
            in_flight_count: app.in_flight.len(),
            audit_len: app.policy.audit_log().len(),
            steps: app.steps,
        })
    }
}

pub struct DesktopPermissionsTest;

impl Test for DesktopPermissionsTest {
    type State = ();
    type Action = DesktopPermissionsAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "desktop-permissions".to_owned(),
            description: Some(
                "Desktop widget grant store, policy enforcer, outbound/inbound IPC adapters, service projections, fake process runner, and /proc/stat parser".to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["perms".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("perms", DesktopPermissionsHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<DesktopPermissionsAction>> {
        let app = w.app::<DesktopPermissionsApp>("perms");
        let s = app.steps as u8;
        let ticket_slot = if app.tickets.is_empty() {
            0
        } else {
            (app.steps as usize) % app.tickets.len()
        };
        let mut out = grant_choices(s);
        out.extend(policy_choices(s, ticket_slot, app.locked));
        out.extend(ipc_and_service_choices(s));
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: DesktopPermissionsAction) -> Result<(), Failure> {
        w.send("perms", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<DesktopPermissionsApp>("perms");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}

fn grant_choices(s: u8) -> Vec<Choice<DesktopPermissionsAction>> {
    use DesktopPermissionsAction::*;
    vec![
        Choice::exact(GrantSet {
            placement: s,
            rule: s,
            user_origin: s.is_multiple_of(2),
            digest: s / 2,
            fp: s / 3,
            decision: s % 3,
        }),
        Choice::exact(GrantCheckBinding {
            placement: s,
            rule: s,
            user_origin: s % 2 == 1,
            digest: s.wrapping_add(1),
            fp: s,
        }),
        Choice::exact(GrantReconcile {
            placement: s,
            rule: s,
            user_origin: s % 2 == 1,
            digest: s.wrapping_add(1),
            fp: s.wrapping_add(1),
        }),
        Choice::exact(GrantRevokeRule {
            placement: s,
            rule: s,
        }),
        Choice::exact(GrantRevokePlacement { placement: s }),
        Choice::exact(GrantRemovePlacement { placement: s }),
        Choice::exact(GrantZeroConferral {
            src: s,
            dst: s.wrapping_add(1),
        }),
        Choice::exact(GrantRoundTrip),
        Choice::exact(GrantNegativeFiles),
        Choice::exact(GrantRuleIndependence),
    ]
}

fn policy_choices(
    s: u8,
    ticket_slot: usize,
    locked: bool,
) -> Vec<Choice<DesktopPermissionsAction>> {
    use DesktopPermissionsAction::*;
    vec![
        Choice::exact(PolicyActivate {
            placement: s,
            gen_delta: 1,
        }),
        Choice::exact(PolicyDisable { placement: s }),
        Choice::exact(PolicyRemove { placement: s }),
        Choice::exact(PolicySetLocked { locked: !locked }),
        Choice::exact(PolicyRevokeRule {
            placement: s,
            rule: s,
        }),
        Choice::exact(PolicyDispatchActivate {
            placement: s,
            rule: s,
            effect: s,
            node: 0,
            advance_ms: 150,
            min_interval_ms: 250,
        }),
        Choice::exact(PolicyDispatchTimer {
            placement: s,
            rule: 0,
            effect: 0,
            timer_key: 0,
            rev: u64::from(s % 2) + 1,
            advance_ms: 500,
            min_interval_ms: 200,
        }),
        Choice::exact(PolicyBadProvenance { placement: s }),
        Choice::exact(PolicyDeliverTicket {
            slot: ticket_slot,
            use_stale_rev: s % 2 == 1,
        }),
        Choice::exact(PolicyQuotaAndCooldown),
    ]
}

fn ipc_and_service_choices(s: u8) -> Vec<Choice<DesktopPermissionsAction>> {
    use DesktopPermissionsAction::*;
    vec![
        Choice::exact(OutboundMatrix),
        Choice::exact(InboundRegister {
            placement: s,
            action: 0,
            subscribed: !s.is_multiple_of(3),
            granted: s.is_multiple_of(2),
        }),
        Choice::exact(InboundSetState {
            placement: s,
            state: s % 4,
        }),
        Choice::exact(InboundUnregister { placement: s }),
        Choice::exact(InboundSubmit {
            placement: s,
            action: 0,
            caller_ok: !s.is_multiple_of(3),
            peer_auth: s.is_multiple_of(2),
            arg: s % 3,
            payload_bytes: if s.is_multiple_of(5) { 5_000 } else { 128 },
            advance_ms: if s.is_multiple_of(2) { 50 } else { 150 },
        }),
        Choice::exact(InboundEdgeMatrix),
        Choice::exact(ServiceMatrix),
        Choice::exact(ProcessRunnerMatrix),
        Choice::exact(ProcStatMatrix),
    ]
}
