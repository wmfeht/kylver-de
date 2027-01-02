// SPDX-License-Identifier: MIT

mod attribution;
mod choices;
mod pam;
mod picker;
mod polkit;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use kylver_services::pam::{MockPamAuthenticator, PamAuthWorker, SecretBuffer};
use kylver_services::polkit::{PolkitAgent, PolkitDbusError};
use kylver_services::portal_picker::{PortalPickerReply, PortalPickerService};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;
use tokio::sync::oneshot;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PppAction {
    PolkitEnqueue {
        cookie: String,
        action_id: String,
        users: Vec<String>,
    },
    PolkitUnlockDrive {
        device: String,
        label: String,
    },
    PolkitSelectIdentity {
        cookie: String,
        username: String,
    },
    PolkitCancel(String),
    PolkitCancelAll,
    PolkitCheckValidation {
        cookie: String,
        username: String,
        device: String,
        helper_line: String,
    },
    PolkitCheckIdentitiesAndPasswd,
    PolkitCheckAttribution(attribution::AttributionCase),
    PamSecretOp {
        push_str: String,
        pop_count: usize,
        take_and_clear: bool,
    },
    PamSubmit {
        username: String,
        password: String,
        force_mode: u8,
    },
    PamCheckStatusAndService {
        status: i32,
        err_msg: String,
        info_msg: String,
        override_name: Option<String>,
    },
    PickerCheckValidation {
        req_id: String,
        options_json: String,
        candidates_json: String,
        oversized_candidates: bool,
    },
    PickerEnqueue {
        req_id: String,
        allow_monitors: bool,
        allow_windows: bool,
        multiple: bool,
        allow_persist: bool,
    },
    PickerConfirm {
        req_id: String,
        selected: Vec<String>,
        persist: bool,
    },
    PickerCancel(String),
    PickerStop,
}

pub struct PppApp {
    pub _tmp: TempDir,
    pub pam_dir: PathBuf,
    pub home_dir: PathBuf,
    pub icons_dir: PathBuf,
    pub polkit: PolkitAgent,
    pub polkit_rxs: Vec<(String, oneshot::Receiver<Result<(), PolkitDbusError>>)>,
    pub pam_mock: Arc<MockPamAuthenticator>,
    pub pam_worker: Option<PamAuthWorker>,
    pub pam_req_seq: u64,
    pub secret_buf: SecretBuffer,
    pub secret_model: String,
    pub picker: PortalPickerService,
    pub picker_queue: VecDeque<String>,
    pub picker_rxs: Vec<(String, oneshot::Receiver<PortalPickerReply>)>,
    pub err: Option<(String, String)>,
}

impl Drop for PppApp {
    fn drop(&mut self) {
        if let Some(worker) = self.pam_worker.take() {
            worker.shutdown();
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct PppSnap {
    pub polkit_queue: usize,
    pub pam_calls: u32,
    pub secret_len: usize,
    pub picker_queue: usize,
}

pub struct PppHost;

impl Host for PppHost {
    type App = PppApp;
    type Action = PppAction;
    type Reply = ();
    type Snap = PppSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<PppApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let pam_dir = tmp.path().join("pam.d");
        let home_dir = tmp.path().join("home");
        let icons_dir = tmp.path().join("icons");
        pam::seed_dirs(&pam_dir, &home_dir, &icons_dir)?;

        let pam_mock =
            Arc::new(MockPamAuthenticator::accepting("correct-pw").with_lockout_after(3));
        let pam_worker = PamAuthWorker::spawn(pam_mock.clone())
            .map_err(|e| Failure::assert("pam-worker-spawn", format!("{e}")))?;

        Ok(PppApp {
            _tmp: tmp,
            pam_dir,
            home_dir,
            icons_dir,
            polkit: PolkitAgent::offline(),
            polkit_rxs: Vec::new(),
            pam_mock,
            pam_worker: Some(pam_worker),
            pam_req_seq: 1,
            secret_buf: SecretBuffer::new(),
            secret_model: String::new(),
            picker: PortalPickerService::offline(),
            picker_queue: VecDeque::new(),
            picker_rxs: Vec::new(),
            err: None,
        })
    }

    fn act(&self, app: &mut PppApp, action: PppAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        dispatch_action(app, action);
        Ok(())
    }

    fn observe(&self, app: &PppApp, _ctx: &HostCtx) -> Option<PppSnap> {
        Some(PppSnap {
            polkit_queue: app.polkit.snapshot().queue.len(),
            pam_calls: app.pam_mock.call_count(),
            secret_len: app.secret_buf.len_bytes(),
            picker_queue: app.picker.snapshot().queue_len,
        })
    }
}

fn dispatch_action(app: &mut PppApp, action: PppAction) {
    match action {
        PppAction::PolkitEnqueue {
            cookie,
            action_id,
            users,
        } => polkit::enqueue(
            app,
            polkit::EnqueueSpec {
                cookie,
                action_id,
                users,
            },
        ),
        PppAction::PolkitUnlockDrive { device, label } => {
            polkit::unlock_drive(app, polkit::DriveSpec { device, label })
        }
        PppAction::PolkitSelectIdentity { cookie, username } => {
            polkit::select_identity(app, &polkit::SelectSpec { cookie, username })
        }
        PppAction::PolkitCancel(cookie) => polkit::cancel(app, &cookie),
        PppAction::PolkitCancelAll => polkit::cancel_all(app),
        PppAction::PolkitCheckValidation {
            cookie,
            username,
            device,
            helper_line,
        } => polkit::check_validation(
            app,
            &polkit::ValidationSpec {
                cookie,
                username,
                device,
                helper_line,
            },
        ),
        PppAction::PolkitCheckIdentitiesAndPasswd => polkit::check_identities_and_passwd(app),
        PppAction::PolkitCheckAttribution(case) => attribution::check_attribution(app, case),
        other => dispatch_pam_or_picker(app, other),
    }
}

fn dispatch_pam_or_picker(app: &mut PppApp, action: PppAction) {
    match action {
        PppAction::PamSecretOp {
            push_str,
            pop_count,
            take_and_clear,
        } => pam::secret_op(app, &push_str, pop_count, take_and_clear),
        PppAction::PamSubmit {
            username,
            password,
            force_mode,
        } => pam::submit(app, username, password, force_mode),
        PppAction::PamCheckStatusAndService {
            status,
            err_msg,
            info_msg,
            override_name,
        } => pam::check_status_and_service(
            app,
            &pam::StatusCheckSpec {
                status,
                err_msg,
                info_msg,
                override_name,
            },
        ),
        PppAction::PickerCheckValidation {
            req_id,
            options_json,
            candidates_json,
            oversized_candidates,
        } => picker::check_validation(
            app,
            &picker::ValidationInput {
                req_id,
                options_json,
                candidates_json,
                oversized_candidates,
            },
        ),
        PppAction::PickerEnqueue {
            req_id,
            allow_monitors,
            allow_windows,
            multiple,
            allow_persist,
        } => picker::enqueue(
            app,
            picker::EnqueueInput {
                req_id,
                allow_monitors,
                allow_windows,
                multiple,
                allow_persist,
            },
        ),
        PppAction::PickerConfirm {
            req_id,
            selected,
            persist,
        } => picker::confirm(app, &req_id, selected, persist),
        PppAction::PickerCancel(req_id) => picker::cancel(app, &req_id),
        PppAction::PickerStop => picker::stop(app),
        _ => {}
    }
}

pub struct PolkitPamPickerTest;

impl Test for PolkitPamPickerTest {
    type State = ();
    type Action = PppAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "polkit-pam-picker".to_owned(),
            description: Some(
                "PolkitAgent queue/validation/helpers, PamAuthWorker/SecretBuffer/status mapping, and PortalPickerService lifecycle".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["ppp".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ppp", PppHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<PppAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: PppAction) -> Result<(), Failure> {
        w.send("ppp", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<PppApp>("ppp");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        polkit::check_invariants(app)?;
        pam::check_invariants(app)?;
        picker::check_invariants(app)
    }
}
