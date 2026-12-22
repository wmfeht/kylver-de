// SPDX-License-Identifier: MIT

mod accessibility;
mod app;
mod capture;
mod client;
mod command;
mod input;
mod observation;
mod wait;

use std::collections::HashMap;
use std::env;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{
    Environment, ErrorCode as Code, Hello, HelloRequest, Isolation, Limits, Operation as Op,
    OutcomeStrength, Timing, VERSION,
};
use kylver_protocol::ipc::{CompositorSnapshot, ControlRequest, ControlResponse, send_request};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::session::{App, images};

type Response = std::result::Result<Value, Code>;

pub(crate) struct Isolated {
    timing: Timing,
    virtual_ms: u64,
    child: Child,
    app: Option<app::Application>,
    accessibility: Option<accessibility::Bus>,
    runtime: tempfile::TempDir,
    clients: Vec<client::Worker>,
    socket: PathBuf,
    id: String,
    refs: observation::References,
    images: images::Store,
    grants: Vec<String>,
    dry_run: bool,
    history: HashMap<String, (Op, Value, Response)>,
}

impl Drop for Isolated {
    fn drop(&mut self) {
        self.app.take();
        self.clients.clear();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn launch_host(
    runtime: &Path,
    socket: &Path,
    display: &Path,
    private_host: bool,
    timing: Timing,
) -> Result<Child> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let layouts = root.join("layouts");
    let workflows = root.join("workflows");
    let name = if private_host {
        "kylver-test-host"
    } else {
        "kylver"
    };
    let mut host = Command::new(env::current_exe()?.with_file_name(name));
    host.env("XDG_RUNTIME_DIR", runtime);
    if private_host {
        host.arg(display)
            .arg(socket)
            .arg(layouts)
            .arg(workflows)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if timing != Timing::Realtime {
            host.arg("virtual");
        }
    } else {
        host.args([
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
        .arg(socket)
        .arg("--ready-file")
        .arg(runtime.join("ready"))
        .arg("--layouts-dir")
        .arg(layouts)
        .arg("--workflows-dir")
        .arg(workflows)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    }
    host.spawn()
        .with_context(|| format!("could not start {name}"))
}

impl Isolated {
    pub(crate) fn default_timing(has_app: bool) -> Timing {
        if has_app {
            Timing::Hybrid
        } else {
            Timing::Realtime
        }
    }

    fn spawn(
        request: HelloRequest,
        count: usize,
        app: Option<App>,
        timing: Timing,
    ) -> Result<Self> {
        let worker = env::var_os("XDG_RUNTIME_DIR").context("missing worker runtime")?;
        let runtime = tempfile::Builder::new()
            .prefix("compositor-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(worker)?;

        let socket = runtime.path().join("control.sock");
        let display = runtime.path().join("kylver-fixture");
        let id = format!(
            "isolated-{}",
            runtime
                .path()
                .file_name()
                .context("missing runtime name")?
                .to_string_lossy()
        );
        let private_host = app.is_some() || timing == Timing::Virtual;
        let child = launch_host(runtime.path(), &socket, &display, private_host, timing)?;
        let grants = if request.request.is_empty() {
            vec!["inspect".into()]
        } else {
            request
                .request
                .into_iter()
                .filter(|s| {
                    matches!(s.as_str(), "inspect" | "desktop_manage" | "window_manage")
                        || (app.is_some() && matches!(s.as_str(), "foreground_input" | "capture"))
                })
                .collect()
        };
        let mut session = Self {
            timing,
            virtual_ms: 0,
            id,
            refs: observation::References::default(),
            images: images::Store::default(),
            child,
            app: None,
            accessibility: None,
            runtime,
            clients: Vec::new(),
            socket,
            grants,
            dry_run: request.dry_run,
            history: HashMap::new(),
        };
        let deadline = Instant::now() + Duration::from_secs(8);
        while !session.ready(&display, private_host) {
            ensure!(
                session.child.try_wait()?.is_none() && Instant::now() < deadline,
                "compositor startup failed"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let before = session.map_clients(display.clone(), count, deadline)?;
        if let Some(app) = app {
            if session.require("inspect").is_ok() {
                session.accessibility =
                    accessibility::Bus::start(session.runtime.path(), &before).ok();
            }
            session.app = Some(app::Application::start(
                &mut session,
                app,
                &display,
                &before,
                deadline,
            )?);
        }
        Ok(session)
    }

    fn ready(&self, display: &Path, private_host: bool) -> bool {
        if !private_host {
            return self.runtime.path().join("ready").is_file();
        }
        [display, self.socket.as_path()].iter().all(|p| {
            p.symlink_metadata()
                .is_ok_and(|m| m.file_type().is_socket())
        })
    }

    fn map_clients(
        &mut self,
        display: PathBuf,
        count: usize,
        deadline: Instant,
    ) -> Result<CompositorSnapshot> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new().spawn(move || {
            let _ = tx.send(
                (1..=count)
                    .map(|index| client::spawn(&display, index))
                    .collect::<Result<Vec<_>>>(),
            );
        })?;
        self.clients = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
        loop {
            ensure!(Instant::now() < deadline, "clients failed to map");
            let scene = self
                .poll_snapshot(deadline)
                .map_err(|_| anyhow::anyhow!("fixture unavailable"))?;
            ensure!(scene.windows.len() <= count, "unexpected windows");
            if scene.windows.len() == count {
                return Ok(scene);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(crate) fn open(
        request: HelloRequest,
        clients: u8,
        app: Option<App>,
    ) -> Result<(Self, Value), Code> {
        if request.version != VERSION {
            return Err(Code::UnsupportedVersion);
        }
        if request.journal {
            return Err(Code::Unsupported);
        }
        if clients > 4 || (clients < 2 && app.is_none()) {
            return Err(Code::InvalidArgument);
        }
        let timing = request
            .timing
            .unwrap_or_else(|| Self::default_timing(app.is_some()));
        if matches!(
            (timing, app.is_some()),
            (Timing::Virtual, true) | (Timing::Hybrid, false)
        ) {
            return Err(Code::Unsupported);
        }
        let session = Self::spawn(request, usize::from(clients), app, timing).map_err(|err| {
            eprintln!("isolated compositor: {err:#}");
            Code::Unavailable
        })?;
        let hello = Hello {
            version: VERSION,
            session: session.id.clone(),
            environment: Environment::Isolated,
            timing: session.timing,
            isolation: Isolation::Isolated,
            max_outcome_strength: OutcomeStrength::Committed,
            limits: Limits::default(),
            granted: session.grants.clone(),
            expires_in_s: 0,
            delivery_modes: images::modes(&session.grants),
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
            Op::InputPerform => self.input(args),
            Op::UiInspect | Op::UiFind => self.discover(op, args),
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
