// SPDX-License-Identifier: MIT

mod choices;
mod invariants;
mod mock_server;
mod ops;
mod probes;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use kylver_services::ServiceError;
use kylver_services::polkit::{
    DEFAULT_UDISKSCTL_PROGRAM, PolkitAgent, PolkitDbusError, PolkitHelperConfig, SubmitOutcome,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;
use tokio::sync::{mpsc, oneshot};

use mock_server::{MockServer, ServerEvent};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HelperMsg {
    Info(String),
    Error(String),
    EmptyInfo,
    EmptyError,
    PromptOff(String),
    PromptOn(String),
    Unknown(String),
    Success,
    Failure,
    CloseEof,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerTarget {
    Front,
    Cookie(String),
    LastStale,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FallbackMode {
    Exit0WithoutSuccess,
    SuccessWithExit1,
    MultiStepSuccess,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LineProbeMode {
    OverLimitNoNewline,
    OverLimitWithNewline,
    OverLimitAfterPrompt,
    ExactLimit,
    InvalidUtf8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum PpsAction {
    EnqueuePolkit {
        cookie: String,
        users: Vec<String>,
    },
    EnqueueDriveUnlock {
        device: String,
        label: String,
    },
    ServerSend {
        target: ServerTarget,
        msg: HelperMsg,
    },
    ServerSendBatch {
        msgs: Vec<HelperMsg>,
    },
    SubmitStart {
        cookie: String,
        username: String,
        secret: String,
    },
    SelectIdentity {
        cookie: String,
        username: String,
    },
    RestartSession {
        cookie: String,
    },
    Cancel {
        cookie: String,
    },
    CancelAll,
    InvalidSubmitProbe {
        cookie: String,
        username: String,
    },
    FallbackProcessProbe {
        mode: FallbackMode,
    },
    HelperLineProbe {
        line: String,
    },
    StartingRaceProbe {
        terminal: HelperMsg,
    },
    RestartAndSelectRaceProbe,
    QueuedSecretEchoOnProbe,
    ClosedWaiterEchoOffProbe,
    IdentitySwitchStaleSuccessProbe,
    DropSubmitCancelProbe {
        from_awaiting_prompt: bool,
    },
    PromptedInfoClearProbe {
        queued_secret: bool,
        send_prompt: bool,
    },
    EmptyIdentitiesProbe,
    OversizedLineProbe {
        mode: LineProbeMode,
    },
    DrainSubmits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnPhase {
    Starting,
    QueuedSecret,
    AwaitingPrompt,
    WaitingReply,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalKind {
    Success,
    Failure,
    Eof,
}

pub struct ConnRecord {
    pub id: u64,
    pub username: String,
    pub cookie: String,
    pub opened_for_front: bool,
    pub explicit_submit: bool,
    pub responses: Vec<String>,
    pub closed_by_agent: bool,
    pub terminal_sent: Option<TerminalKind>,
    pub stale: bool,
    pub phase: ConnPhase,
    pub last_info: Option<String>,
    pub last_error: Option<String>,
    pub last_prompt: Option<(String, bool)>,
    pub had_prompt: bool,
    pub cmd_tx: Option<mpsc::UnboundedSender<mock_server::ServerCmd>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptTerminal {
    Succeeded,
    Cancelled,
}

pub struct PromptRecord {
    pub kind_is_polkit: bool,
    pub identities: Vec<String>,
    pub expected_selected: String,
    pub reply_rx: Option<oneshot::Receiver<Result<(), PolkitDbusError>>>,
    pub expected_terminal: Option<PromptTerminal>,
    pub resolved: bool,
    pub auto_started: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitExpectation {
    Pending,
    Cancelled,
    Succeeded,
    Failed(String),
    NeedsInput {
        prompt_text: String,
        echo_on: bool,
        info_message: Option<String>,
        error_message: Option<String>,
    },
}

pub struct PendingSubmit {
    pub id: u64,
    pub cookie: String,
    pub secret: String,
    pub conn_id: Option<u64>,
    pub queued_while_starting: bool,
    pub expected: SubmitExpectation,
    pub rx: oneshot::Receiver<Result<SubmitOutcome, ServiceError>>,
}

pub struct PpsApp {
    pub _tmp: TempDir,
    pub rt: tokio::runtime::Runtime,
    pub agent: Arc<PolkitAgent>,
    pub _server: MockServer,
    pub event_rx: mpsc::UnboundedReceiver<ServerEvent>,
    pub conns: BTreeMap<u64, ConnRecord>,
    pub active_conn_by_cookie: HashMap<String, u64>,
    pub stale_conn_ids: Vec<u64>,
    pub prompts: BTreeMap<String, PromptRecord>,
    pub pending_submits: Vec<PendingSubmit>,
    pub next_submit_id: u64,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PpsSnap {
    pub queue_len: usize,
    pub active_cookie: Option<String>,
    pub conns_opened: usize,
    pub pending_submits: usize,
}

pub struct PpsHost;

impl Host for PpsHost {
    type App = PpsApp;
    type Action = PpsAction;
    type Reply = ();
    type Snap = PpsSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<PpsApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let sock_path = tmp.path().join("agent-helper.socket");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", format!("tokio runtime failed: {e}")))?;

        let (server, event_rx) = MockServer::start(rt.handle(), &sock_path)
            .map_err(|e| Failure::assert("mock-server-bind", format!("{e}")))?;

        let agent = Arc::new(PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: tmp.path().join("nonexistent-polkit-helper"),
            polkit_helper_socket: Some(sock_path.clone()),
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        }));
        agent.attach_runtime(rt.handle());

        Ok(PpsApp {
            _tmp: tmp,
            rt,
            agent,
            _server: server,
            event_rx,
            conns: BTreeMap::new(),
            active_conn_by_cookie: HashMap::new(),
            stale_conn_ids: Vec::new(),
            prompts: BTreeMap::new(),
            pending_submits: Vec::new(),
            next_submit_id: 1,
            err: None,
        })
    }

    fn act(&self, app: &mut PpsApp, action: PpsAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        ops::dispatch(app, action);
        Ok(())
    }

    fn observe(&self, app: &PpsApp, _ctx: &HostCtx) -> Option<PpsSnap> {
        let snap = app.agent.snapshot();
        Some(PpsSnap {
            queue_len: snap.queue.len(),
            active_cookie: snap.active.map(|p| p.cookie),
            conns_opened: app.conns.len(),
            pending_submits: app.pending_submits.len(),
        })
    }
}

pub struct PolkitPamSessionTest;

impl Test for PolkitPamSessionTest {
    type State = ();
    type Action = PpsAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "polkit-pam-session".to_owned(),
            description: Some(
                "PolkitAgent persistent PAM helper session protocol, queue gating, overlapping submit, identity switch, retry, and cancel invariants"
                    .to_owned(),
            ),
            max_steps: Some(30),
            bug: None,
            services: None,
            hosts: vec!["pps".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("pps", PpsHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<PpsAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: PpsAction) -> Result<(), Failure> {
        w.send("pps", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<PpsApp>("pps");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        invariants::check_all(app)
    }
}
