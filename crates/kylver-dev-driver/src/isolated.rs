// SPDX-License-Identifier: MIT

mod client;
mod command;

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
    fn spawn(request: HelloRequest) -> Result<Self> {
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
            id: format!("isolated-{}", child.id()),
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
                (1..=2)
                    .map(|index| client::spawn(&display, index))
                    .collect::<Result<Vec<_>>>(),
            );
        })?;
        session.clients = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        while session.snapshot().is_ok_and(|s| s.windows.len() < 2) {
            ensure!(Instant::now() < deadline, "clients failed to map");
            std::thread::sleep(Duration::from_millis(10));
        }
        ensure!(
            session.snapshot().is_ok_and(|s| s.windows.len() == 2),
            "missing clients"
        );
        Ok(session)
    }

    pub(crate) fn open(request: HelloRequest) -> Result<(Self, Value), Code> {
        if request.version != VERSION {
            return Err(Code::UnsupportedVersion);
        }
        if request.journal {
            return Err(Code::Unsupported);
        }
        let session = Self::spawn(request).map_err(|err| {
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
        let snapshot = CompositorSnapshot::deserialize(self.control(&ControlRequest::Status)?)
            .map_err(|_| Code::Internal)?;
        if snapshot.locked {
            return Err(Code::SessionLocked);
        }
        Ok(snapshot)
    }

    fn require(&self, capability: &str) -> Result<(), Code> {
        self.grants
            .iter()
            .any(|s| s == capability)
            .then_some(())
            .ok_or(Code::Denied)
    }

    fn window(&self, id: u64) -> String {
        format!("w{}-{id}", self.id)
    }
    fn output(&self, index: usize) -> String {
        format!("o{}-{index}", self.id)
    }

    fn observation(&self, snapshot: &CompositorSnapshot) -> Response {
        let outputs:Vec<_>=snapshot.outputs.iter().enumerate().map(|(index,o)|json!({
            "ref":self.output(index),"active_layout":o.active_layout,"active_workspace":o.active_workspace,
            "bounds_logical":[o.x,o.y,o.width,o.height],"scale_120":o.scale_120
        })).collect();
        let windows:Vec<_>=snapshot.windows.iter().map(|w|json!({
            "ref":self.window(w.id),"app_id":w.app_id,"workspace":w.workspace_id,"floating":w.floating,"stashed":w.stashed,
            "bounds_logical":w.geometry,"focused":w.focused
        })).collect();
        Ok(
            json!({"session":self.id,"environment":"isolated","max_outcome_strength":"committed",
            "outputs":outputs,"windows":windows,"focused_window":snapshot.focused_window_id.map(|id|self.window(id)),
            "overview":snapshot.overview.as_ref().is_some_and(|o|o.active),"locked":false}),
        )
    }

    pub(crate) fn route(&mut self, op: Op, args: Value) -> Response {
        match op {
            Op::DesktopSnapshot => self.inspect(args),
            Op::DesktopManage | Op::WindowManage => self.manage(op, args),
            _ => Err(Code::Unsupported),
        }
    }

    fn inspect(&mut self, mut args: Value) -> Response {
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
        if args != json!({}) {
            return Err(Code::Unsupported);
        }
        self.require("inspect")?;
        let snapshot = self.snapshot()?;
        self.observation(&snapshot)
    }
}
