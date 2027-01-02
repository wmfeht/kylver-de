// SPDX-License-Identifier: MIT

mod binding_cfg;
mod capture_img;
mod choices;
mod grants_refs;
mod mutations_seq;

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use kylver_broker::capture::auth::CaptureRegistry;
use kylver_broker::grants::{Caller, Grants};
use kylver_broker::images::ImageStore;
use kylver_broker::mutations::History;
use kylver_broker::references::References;
use kylver_protocol::automation::Isolation;
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BrokerAction {
    GrantRequestResolve {
        cap_idx: u8,
        target_idx: u8,
        uses: u16,
        approve: bool,
        ttl_secs: u64,
        wrong_caller: bool,
    },
    GrantAcquireFinish {
        cap_idx: u8,
        target_idx: u8,
        revoke_midflight: bool,
    },
    GrantInvalidateTarget(u8),
    GrantAdvanceTime(u64),
    GrantResetSession {
        sandboxed: bool,
    },
    RefBind {
        surface_idx: u8,
        node: u64,
        revision: u64,
        protected: bool,
        wrong_gen: bool,
    },
    RefResolve {
        expected_rev: Option<u64>,
        live_rev: Option<u64>,
        live_protected: bool,
        supersede_output: bool,
    },
    BindingClassify {
        scenario: u8,
    },
    DecisionsConfigCheck {
        variant: u8,
    },
    MutationHistoryOp {
        req_id: String,
        payload_tag: u8,
        dry_run: bool,
        deliver_mode: u8,
    },
    SequenceExecute {
        req_id: String,
        dry_run: bool,
        interrupt_kind: u8,
        hold_key_and_button: bool,
    },
    CaptureAndImageOp {
        transform: u8,
        protected: bool,
        delivery_mode: u8,
        advance_secs: u64,
    },
}

pub struct BrokerApp {
    pub _tmp: TempDir,
    pub cfg_dir: PathBuf,
    pub clock: Instant,
    pub deadline: Instant,
    pub caller: Caller,
    pub grants: Grants,
    pub refs: References,
    pub ref_grants_caller: Caller,
    pub last_bound_ref: Option<(String, u64)>,
    pub history: History,
    pub capture_reg: CaptureRegistry,
    pub images: ImageStore,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct BrokerSnap {
    pub revoked: bool,
    pub history_len: usize,
    pub image_handles: usize,
    pub image_exports: usize,
    pub has_bound_ref: bool,
}

pub struct BrokerHost;

pub(super) fn make_caller(sandboxed: bool, uid: u32, session: &str) -> Caller {
    Caller {
        uid,
        pid: NonZeroU32::new(4242).expect("nonzero pid"),
        process_generation: 1,
        session: session.to_owned(),
        isolation: if sandboxed {
            Isolation::Sandboxed
        } else {
            Isolation::LocalUnconfined
        },
    }
}

impl Host for BrokerHost {
    type App = BrokerApp;
    type Action = BrokerAction;
    type Reply = ();
    type Snap = BrokerSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<BrokerApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let cfg_dir = tmp.path().join("cfg");
        let export_dir = tmp.path().join("exports");
        capture_img::seed_dirs(&cfg_dir, &export_dir)?;

        let clock = Instant::now();
        let deadline = clock + Duration::from_secs(120);
        let caller = make_caller(true, 1000, "sess-main");
        let grants = Grants::new(caller.clone(), deadline)
            .map_err(|e| Failure::assert("grants-new", format!("{e:?}")))?;
        let ref_grants_caller = make_caller(true, 1000, "sess-refs");
        let ref_grants = Grants::new(ref_grants_caller.clone(), deadline)
            .map_err(|e| Failure::assert("ref-grants-new", format!("{e:?}")))?;
        let refs = References::new(ref_grants);

        Ok(BrokerApp {
            _tmp: tmp,
            cfg_dir,
            clock,
            deadline,
            caller,
            grants,
            refs,
            ref_grants_caller,
            last_bound_ref: None,
            history: History::new(),
            capture_reg: CaptureRegistry::new(),
            images: ImageStore::with_export_dir(export_dir),
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut BrokerApp,
        action: BrokerAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        dispatch_grants_or_other(app, action);
        Ok(())
    }

    fn observe(&self, app: &BrokerApp, _ctx: &HostCtx) -> Option<BrokerSnap> {
        Some(BrokerSnap {
            revoked: app.grants.revocation().is_some(),
            history_len: app.history.len(),
            image_handles: app.images.handle_count(),
            image_exports: app.images.export_count(),
            has_bound_ref: app.last_bound_ref.is_some(),
        })
    }
}

fn dispatch_grants_or_other(app: &mut BrokerApp, action: BrokerAction) {
    match action {
        BrokerAction::GrantRequestResolve {
            cap_idx,
            target_idx,
            uses,
            approve,
            ttl_secs,
            wrong_caller,
        } => grants_refs::request_resolve(
            app,
            grants_refs::RequestSpec {
                cap_idx,
                target_idx,
                uses,
                approve,
                ttl_secs,
                wrong_caller,
            },
        ),
        BrokerAction::GrantAcquireFinish {
            cap_idx,
            target_idx,
            revoke_midflight,
        } => grants_refs::acquire_finish(
            app,
            grants_refs::AcquireSpec {
                cap_idx,
                target_idx,
                revoke_midflight,
            },
        ),
        BrokerAction::GrantInvalidateTarget(target_idx) => {
            grants_refs::invalidate_target(app, target_idx)
        }
        BrokerAction::GrantAdvanceTime(secs) => app.clock += Duration::from_secs(secs),
        BrokerAction::GrantResetSession { sandboxed } => grants_refs::reset_session(app, sandboxed),
        other => dispatch_refs_or_exec(app, other),
    }
}

fn dispatch_refs_or_exec(app: &mut BrokerApp, action: BrokerAction) {
    match action {
        BrokerAction::RefBind {
            surface_idx,
            node,
            revision,
            protected,
            wrong_gen,
        } => grants_refs::bind_ref(
            app,
            grants_refs::BindSpec {
                surface_idx,
                node,
                revision,
                protected,
                wrong_gen,
            },
        ),
        BrokerAction::RefResolve {
            expected_rev,
            live_rev,
            live_protected,
            supersede_output,
        } => grants_refs::resolve_ref(
            app,
            grants_refs::ResolveSpec {
                expected_rev,
                live_rev,
                live_protected,
                supersede_output,
            },
        ),
        BrokerAction::BindingClassify { scenario } => binding_cfg::check_binding(app, scenario),
        BrokerAction::DecisionsConfigCheck { variant } => {
            binding_cfg::check_decisions_config(app, variant)
        }
        other => dispatch_exec(app, other),
    }
}

fn dispatch_exec(app: &mut BrokerApp, action: BrokerAction) {
    match action {
        BrokerAction::MutationHistoryOp {
            req_id,
            payload_tag,
            dry_run,
            deliver_mode,
        } => mutations_seq::history_op(
            app,
            mutations_seq::HistoryInput {
                req_id,
                payload_tag,
                dry_run,
                deliver_mode,
            },
        ),
        BrokerAction::SequenceExecute {
            req_id,
            dry_run,
            interrupt_kind,
            hold_key_and_button,
        } => mutations_seq::execute_seq(
            app,
            mutations_seq::SeqInput {
                req_id,
                dry_run,
                interrupt_kind,
                hold_key_and_button,
            },
        ),
        BrokerAction::CaptureAndImageOp {
            transform,
            protected,
            delivery_mode,
            advance_secs,
        } => capture_img::check_capture_and_images(
            app,
            capture_img::CaptureInput {
                transform,
                protected,
                delivery_mode,
                advance_secs,
            },
        ),
        _ => {}
    }
}

pub struct BrokerAutomationTest;

impl Test for BrokerAutomationTest {
    type State = ();
    type Action = BrokerAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "broker-automation".to_owned(),
            description: Some(
                "kylver-broker grants, references, AT-SPI window binding, decisions config, mutations/sequences, capture & image store".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["broker".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("broker", BrokerHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<BrokerAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: BrokerAction) -> Result<(), Failure> {
        w.send("broker", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<BrokerApp>("broker");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        capture_img::check_invariants(app)
    }
}
