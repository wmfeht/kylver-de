// SPDX-License-Identifier: MIT

use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zbus::{Address, Connection, Message, MessageStream, connection::Builder, zvariant::OwnedFd};

const SERVICE_NAME: &str = "org.kylver.Shell.AgentConsent";
const OBJECT_PATH: &str = "/org/kylver/Shell/AgentConsent";
const MOCK_TEST_FILTER: &str = "shell_protocol::tests::broker::live_e2e::mock_shell_entry";

pub(super) struct MockShellEnv {
    pub(super) allow: bool,
    pub(super) ticket: &'static str,
}

struct MockAgentConsent {
    allow: bool,
    ticket: String,
}

fn emit_event(event: &Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{event}");
    let _ = out.flush();
}

async fn handle_consent_call(conn: &Connection, cfg: &MockAgentConsent, msg: &Message) {
    let header = msg.header();
    if header.interface().map(|i| i.as_str()) != Some(SERVICE_NAME)
        || header.path().map(|p| p.as_str()) != Some(OBJECT_PATH)
    {
        return;
    }
    match header.member().map(|m| m.as_str()) {
        Some("RequestLiveSession") => {
            let Ok(((_fd, isolation, capabilities, duration_s),)) =
                msg.body()
                    .deserialize::<((OwnedFd, String, Vec<String>, u64),)>()
            else {
                return;
            };
            emit_event(&json!({
                "event": "requested",
                "isolation": isolation,
                "capabilities": capabilities,
                "duration_s": duration_s,
                "allow": cfg.allow,
            }));
            let reply = if cfg.allow {
                (true, cfg.ticket.as_str())
            } else {
                (false, "")
            };
            let _ = conn.reply(&header, &reply).await;
        }
        Some("RevokeLiveSession") => {
            if let Ok(ticket) = msg.body().deserialize::<String>() {
                emit_event(&json!({ "event": "revoked", "ticket": ticket }));
            }
            let _ = conn.reply(&header, &()).await;
        }
        _ => {}
    }
}

pub(super) fn run_mock_shell_from_env() {
    let Ok(bus_addr) = std::env::var("KYLVER_E2E_SHELL_BUS") else {
        return;
    };
    let allow = std::env::var("KYLVER_E2E_SHELL_ALLOW").as_deref() == Ok("1");
    let ticket = std::env::var("KYLVER_E2E_SHELL_TICKET").unwrap_or_default();
    let cfg = MockAgentConsent { allow, ticket };
    let address: Address = bus_addr.parse().expect("valid dbus address");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async move {
        let conn = Builder::address(address)
            .expect("zbus builder")
            .name(SERVICE_NAME)
            .expect("claim bus name")
            .build()
            .await
            .expect("zbus connect");
        let mut stream = MessageStream::from(&conn);
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
        thread::spawn(move || {
            let mut line = String::new();
            let _ = io::stdin().read_line(&mut line);
            let _ = done_tx.send(());
        });
        emit_event(&json!({ "event": "ready" }));
        loop {
            let poll_msg = std::future::poll_fn(|cx| {
                zbus::export::futures_core::Stream::poll_next(std::pin::Pin::new(&mut stream), cx)
            });
            tokio::select! {
                _ = &mut done_rx => break,
                next = poll_msg => {
                    if let Some(Ok(msg)) = next {
                        handle_consent_call(&conn, &cfg, &msg).await;
                    }
                }
            }
        }
    });
}

pub(super) struct GuardedChild(pub(super) Child);

impl Drop for GuardedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) struct PrivateBus {
    _daemon: GuardedChild,
    pub(super) address: String,
}

impl PrivateBus {
    pub(super) fn start(dir: &Path) -> Self {
        let bus_path = dir.join("dbus.sock");
        let mut daemon = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .arg(format!("--address=unix:path={}", bus_path.display()))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dbus-daemon");
        let stdout = daemon.stdout.take().expect("dbus stdout");
        let address = BufReader::new(stdout)
            .lines()
            .next()
            .expect("dbus address line")
            .expect("read dbus address");
        Self {
            _daemon: GuardedChild(daemon),
            address,
        }
    }
}

pub(super) struct MockShellProcess {
    _child: GuardedChild,
    events_rx: Receiver<Value>,
    seen: Vec<Value>,
}

impl MockShellProcess {
    pub(super) fn start(
        shell_bin: &Path,
        bus_address: &str,
        cfg: MockShellEnv,
        timeout: Duration,
    ) -> Self {
        let mut cmd = Command::new(shell_bin);
        cmd.args(["--ignored", "--exact", MOCK_TEST_FILTER, "--nocapture"])
            .env("KYLVER_E2E_SHELL_BUS", bus_address)
            .env("KYLVER_E2E_SHELL_ALLOW", if cfg.allow { "1" } else { "0" })
            .env("KYLVER_E2E_SHELL_TICKET", cfg.ticket)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let deadline = Instant::now() + timeout;
        let mut child = spawn_retrying_busy(&mut cmd, deadline);
        let stdout = child.stdout.take().expect("shell stdout");
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    let _ = tx.send(value);
                }
            }
        });
        let mut process = Self {
            _child: GuardedChild(child),
            events_rx: rx,
            seen: Vec::new(),
        };
        process.wait_for(|v| v["event"] == "ready", timeout);
        process
    }

    pub(super) fn drain(&mut self) {
        while let Ok(ev) = self.events_rx.try_recv() {
            self.seen.push(ev);
        }
    }

    pub(super) fn count_event(&mut self, name: &str) -> usize {
        self.drain();
        self.seen.iter().filter(|v| v["event"] == name).count()
    }

    pub(super) fn wait_for(&mut self, predicate: impl Fn(&Value) -> bool, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            self.drain();
            if self.seen.iter().any(&predicate) {
                return;
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| {
                    panic!("timed out waiting for shell event; saw {:?}", self.seen)
                });
            let ev = self
                .events_rx
                .recv_timeout(remaining)
                .unwrap_or_else(|_| panic!("shell stream closed early; saw {:?}", self.seen));
            self.seen.push(ev);
        }
    }

    pub(super) fn wait_revoked(&mut self, ticket: &str, timeout: Duration) {
        self.wait_for(
            |v| v["event"] == "revoked" && v["ticket"] == ticket,
            timeout,
        );
    }
}

pub(super) fn spawn_retrying_busy(command: &mut Command, deadline: Instant) -> Child {
    loop {
        match command.spawn() {
            Ok(child) => return child,
            Err(err)
                if err.kind() == io::ErrorKind::ExecutableFileBusy && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => panic!("spawn failed: {err:?}"),
        }
    }
}
