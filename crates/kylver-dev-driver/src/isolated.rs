// SPDX-License-Identifier: MIT

mod accessibility;
mod app;
mod capture;
mod client;
mod command;
mod input;
mod observation;
pub(crate) mod output;
pub(crate) mod private_host;
mod recording;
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
use serde_json::{Value, json};

use crate::session::{App, decode, images};

type Response = std::result::Result<Value, Code>;

// Typed optional fields can collapse explicit nulls into omitted arguments.
fn has_fields(args: &Value, fields: &[&str]) -> bool {
    fields.iter().any(|key| args.get(key).is_some())
}

pub(crate) struct Isolated {
    timing: Timing,
    virtual_ms: u64,
    child: Child,
    recording: bool,
    apps: Vec<app::Application>,
    fixtures: Vec<u64>,
    runtime: tempfile::TempDir,
    clients: Vec<client::Worker>,
    socket: PathBuf,
    id: String,
    refs: observation::References,
    topology: output::Topology,
    images: images::Store,
    grants: Vec<String>,
    dry_run: bool,
    history: HashMap<String, (Op, Value, Response)>,
}

impl Drop for Isolated {
    fn drop(&mut self) {
        let _ = self.finish_recording();
        self.apps.clear();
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
    record: Option<&Path>,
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
        if let Some(output) = record {
            host.arg("--record").arg(output);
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
        apps: Vec<App>,
        timing: Timing,
        record: Option<&Path>,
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
        let private_host = !apps.is_empty() || timing == Timing::Virtual;
        let child = launch_host(
            runtime.path(),
            &socket,
            &display,
            private_host,
            timing,
            record,
        )?;
        let grants = if request.request.is_empty() {
            vec!["inspect".into()]
        } else {
            request
                .request
                .into_iter()
                .filter(|s| {
                    matches!(s.as_str(), "inspect" | "desktop_manage" | "window_manage")
                        || (!apps.is_empty()
                            && matches!(s.as_str(), "foreground_input" | "capture"))
                })
                .collect()
        };
        let mut session = Self {
            timing,
            virtual_ms: 0,
            id,
            refs: observation::References::default(),
            topology: output::Topology::default(),
            images: images::Store::default(),
            child,
            recording: false,
            apps: Vec::new(),
            fixtures: Vec::new(),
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
        if private_host {
            session.start_applications(apps, &display, before, deadline)?;
        }
        if record.is_some() {
            session.start_recording()?;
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
        apps: Vec<App>,
        record: Option<&Path>,
    ) -> Result<(Self, Value), Code> {
        if request.version != VERSION {
            return Err(Code::UnsupportedVersion);
        }
        if request.journal {
            return Err(Code::Unsupported);
        }
        if clients > 4 || apps.len() > 3 || (clients < 2 && apps.is_empty()) {
            return Err(Code::InvalidArgument);
        }
        if record.is_some()
            && (clients != 0
                || apps.is_empty()
                || !["inspect", "capture"]
                    .iter()
                    .all(|grant| request.request.iter().any(|s| s == grant)))
        {
            return Err(Code::Denied);
        }
        let timing = request
            .timing
            .unwrap_or_else(|| Self::default_timing(!apps.is_empty()));
        if matches!(
            (timing, !apps.is_empty()),
            (Timing::Virtual, true) | (Timing::Hybrid, false)
        ) {
            return Err(Code::Unsupported);
        }
        let session =
            Self::spawn(request, usize::from(clients), apps, timing, record).map_err(|err| {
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

    pub(crate) fn route(&mut self, op: Op, args: Value) -> Response {
        private_host::check_require_strength(&args, OutcomeStrength::Committed)?;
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

    fn inspect(&mut self, op: Op, args: Value) -> Response {
        use kylver_protocol::automation::command::Command;
        self.require("inspect")?;
        match decode(Environment::Isolated, op, &args)? {
            Command::UiWait(wait) => return self.wait(wait),
            Command::DesktopSnapshot(_)
                if !has_fields(&args, &["scope", "max_items", "changes_since"]) => {}
            _ => return Err(Code::Unsupported),
        }
        let snapshot = self.snapshot()?;
        self.observation(&snapshot)
    }
}
