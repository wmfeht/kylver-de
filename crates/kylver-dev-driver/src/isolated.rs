// SPDX-License-Identifier: MIT

mod client;
mod command;
mod input;
mod observation;

use std::collections::HashMap;
use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{
    Environment, ErrorCode as Code, Hello, HelloRequest, Isolation, Limits, Operation as Op,
    OutcomeStrength, VERSION,
};
use kylver_protocol::ipc::{CompositorSnapshot, ControlRequest, ControlResponse, send_request};
use serde::Deserialize;
use serde_json::{Value, json};

type Response = std::result::Result<Value, Code>;

pub(crate) struct Isolated {
    child: Child,
    _runtime: tempfile::TempDir,
    clients: Vec<client::Worker>,
    socket: PathBuf,
    id: String,
    refs: observation::References,
    grants: Vec<String>,
    dry_run: bool,
    history: HashMap<String, (Op, Value, Response)>,
}

impl Drop for Isolated {
    fn drop(&mut self) {
        self.clients.clear();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Isolated {
    fn spawn(request: HelloRequest, count: usize) -> Result<Self> {
        let worker = env::var_os("XDG_RUNTIME_DIR").context("missing worker runtime")?;
        let runtime = tempfile::Builder::new()
            .prefix("compositor-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(worker)?;
        let executable = env::current_exe()?.with_file_name("kylver");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let socket = runtime.path().join("control.sock");
        let ready = runtime.path().join("ready");
        let display = runtime.path().join("kylver-fixture");
        let id = format!(
            "isolated-{}",
            runtime
                .path()
                .file_name()
                .context("missing runtime name")?
                .to_string_lossy()
        );
        let child = Command::new(executable)
            .env("XDG_RUNTIME_DIR", runtime.path())
            .args([
                "--backend",
                "headless",
                "--no-shell",
                "--no-systemd",
                "--no-keyring",
                "--no-autostart",
                "--socket",
                "kylver-fixture",
            ])
            .arg("--control-socket")
            .arg(&socket)
            .arg("--ready-file")
            .arg(&ready)
            .arg("--layouts-dir")
            .arg(root.join("layouts"))
            .arg("--workflows-dir")
            .arg(root.join("workflows"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()?;
        let grants = if request.request.is_empty() {
            vec!["inspect".into()]
        } else {
            request
                .request
                .into_iter()
                .filter(|s| matches!(s.as_str(), "inspect" | "desktop_manage" | "window_manage"))
                .collect()
        };
        let mut session = Self {
            id,
            refs: observation::References::default(),
            child,
            _runtime: runtime,
            clients: Vec::new(),
            socket,
            grants,
            dry_run: request.dry_run,
            history: HashMap::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(8);
        while !ready.is_file() {
            ensure!(
                session.child.try_wait()?.is_none() && Instant::now() < deadline,
                "compositor startup failed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new().spawn(move || {
            let _ = tx.send(
                (1..=count)
                    .map(|index| client::spawn(&display, index))
                    .collect::<Result<Vec<_>>>(),
            );
        })?;
        session.clients = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        while session.snapshot().is_ok_and(|s| s.windows.len() < count) {
            ensure!(Instant::now() < deadline, "clients failed to map");
            std::thread::sleep(Duration::from_millis(10));
        }
        ensure!(
            session.snapshot().is_ok_and(|s| s.windows.len() == count),
            "missing clients"
        );
        Ok(session)
    }

    pub(crate) fn open(request: HelloRequest, clients: u8) -> Result<(Self, Value), Code> {
        if request.version != VERSION {
            return Err(Code::UnsupportedVersion);
        }
        if request.journal {
            return Err(Code::Unsupported);
        }
        if !(2..=4).contains(&clients) {
            return Err(Code::InvalidArgument);
        }
        let session = Self::spawn(request, usize::from(clients)).map_err(|err| {
            eprintln!("isolated compositor: {err:#}");
            Code::Unavailable
        })?;
        let hello = Hello {
            version: VERSION,
            session: session.id.clone(),
            environment: Environment::Isolated,
            isolation: Isolation::Isolated,
            max_outcome_strength: OutcomeStrength::Committed,
            limits: Limits::default(),
            granted: session.grants.clone(),
            expires_in_s: 0,
            delivery_modes: vec![],
        };
        Ok((
            session,
            serde_json::to_value(hello).map_err(|_| Code::Internal)?,
        ))
    }

    fn control(&mut self, request: &ControlRequest) -> Response {
        if self
            .child
            .try_wait()
            .map_err(|_| Code::Unavailable)?
            .is_some()
        {
            return Err(Code::Revoked);
        }
        match send_request(&self.socket, request).map_err(|_| Code::Unavailable)? {
            ControlResponse::Ok { data, .. } => Ok(data.unwrap_or(Value::Null)),
            ControlResponse::Err { .. } => Err(Code::Blocked),
        }
    }

    fn snapshot(&mut self) -> Result<CompositorSnapshot, Code> {
        observation::snapshot(self.control(&ControlRequest::Status)?)
    }

    fn require(&self, capability: &str) -> Result<(), Code> {
        self.grants
            .iter()
            .any(|s| s == capability)
            .then_some(())
            .ok_or(Code::Denied)
    }

    fn window(&mut self, id: u64) -> String {
        self.refs.window(&self.id, id)
    }
    fn output(&self, index: usize) -> String {
        format!("o{}-{index}", self.id)
    }

    pub(crate) fn route(&mut self, op: Op, args: Value) -> Response {
        match op {
            Op::DesktopSnapshot | Op::UiWait => self.inspect(op, args),
            Op::DesktopManage | Op::WindowManage => self.manage(op, args),
            Op::InputPerform => self.input(args, None),
            _ => Err(Code::Unsupported),
        }
    }

    fn with_history(
        &mut self,
        op: Op,
        args: Value,
        run: impl FnOnce(&mut Self, &Value) -> Response,
    ) -> Response {
        let id = args["request_id"].as_str().ok_or(Code::InvalidArgument)?;
        if id.is_empty() || id.len() > 128 {
            return Err(Code::InvalidArgument);
        }
        if let Some((prior_op, prior_args, result)) = self.history.get(id) {
            if *prior_op != op || *prior_args != args {
                return Err(Code::RequestConflict);
            }
            return result.clone();
        }
        if self.history.len() >= 256 {
            return Err(Code::Unavailable);
        }
        let result = run(self, &args);
        self.history
            .insert(id.to_owned(), (op, args, result.clone()));
        result
    }

    fn inspect(&mut self, op: Op, mut args: Value) -> Response {
        if let Some(value) = args
            .as_object_mut()
            .and_then(|a| a.remove("require_strength"))
        {
            let strength =
                OutcomeStrength::deserialize(value).map_err(|_| Code::InvalidArgument)?;
            if !OutcomeStrength::Committed.supports(strength) {
                return Err(Code::Unsupported);
            }
        }
        self.require("inspect")?;
        if op == Op::UiWait {
            return self.wait(args);
        }
        if args != json!({}) {
            return Err(Code::Unsupported);
        }
        let snapshot = self.snapshot()?;
        self.observation(&snapshot)
    }
}
