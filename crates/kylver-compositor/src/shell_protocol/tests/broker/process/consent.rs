// SPDX-License-Identifier: MIT

use std::io::Write;
use std::process::{Command, Stdio};

use kylver_broker::consent::panel::{PanelPrompt, PanelSession, PendingPanel};
use kylver_core::OutputId;
use kylver_protocol::automation::{ErrorCode, Request, read_frame, write_frame};
use kylver_protocol::ipc::broker::scene::PANEL_READ_SECONDS;
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{
    EVT_REQUEST_PANEL_UPDATES_CONSENT_SINCE, PanelRole as ServerRole,
};
use serde_json::{Value, json};
use smithay::backend::input::KeyState;
use smithay::reexports::wayland_server::backend::ObjectId;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

use super::*;

mod native;

async fn cli(dir: &Path) -> (Process, UnixStream) {
    let dir = tempfile::tempdir_in(dir).expect("client directory");
    let socket = dir.path().join("client");
    let listener = tokio::net::UnixListener::bind(&socket).expect("private listener");
    let mut child = Process(
        Command::new(env::var_os("KYLVERCTL_BIN").expect("run mise run test-panel-inspection"))
            .args(["drive", "--stdio", "--socket"])
            .arg(socket)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("CLI"),
    );
    let hello = json!({"id":1,"op":"hello","version":1,"request":["inspect"]});
    write_frame(child.0.stdin.as_mut().expect("stdin"), &hello, 512).expect("send hello");
    let stream = tokio::time::timeout(TTL, async {
        let (mut stream, _) = listener.accept().await.expect("accept CLI");
        let pid = stream.peer_cred().expect("credentials").pid().expect("pid");
        assert_eq!(u32::try_from(pid).expect("positive PID"), child.0.id());
        let mut line = Vec::new();
        BufReader::new((&mut stream).take(512))
            .read_until(b'\n', &mut line)
            .await
            .expect("CLI request");
        assert_eq!(
            read_frame(&mut line.as_slice(), 512).expect("frame"),
            Some(hello)
        );
        stream.into_std().expect("client socket")
    })
    .await
    .expect("CLI timeout");
    (child, stream)
}

#[derive(PartialEq)]
struct Target {
    scope: InspectPanel,
    generation: u64,
    surface: ObjectId,
    output: OutputId,
    epoch: u32,
}

struct Offer {
    pending: PendingPanel,
    target: Target,
    deadline: Instant,
}

impl Fixture {
    fn bar_output(&self, bar: &ShellPanelRecord) -> Option<OutputId> {
        let output = bar.effective_output_id()?;
        let display = self.state.outputs.get(output)?;
        (display.is_independent()
            && display.pending_change.is_none()
            && display.info.scale_120 == bar.scale_120
            && display.info.name == "DP-1"
            && bar.output_name.as_deref() == Some("DP-1"))
        .then_some(output)
    }

    fn target(&self, grant: u64) -> Option<Target> {
        let bar = self.bar()?;
        let shell = &self.state.shell;
        let (owner, manager) = shell.sole_live_manager()?;
        if self.state.capture_blocked()
            || manager.version() < EVT_REQUEST_PANEL_UPDATES_CONSENT_SINCE
            || *owner != bar.client_id
            || bar.client_id != bar.surface.client()?.id()
            || !bar.resource.is_alive()
            || !bar.surface.is_alive()
            || bar.role != ServerRole::Bar
            || bar.protection.blocked()
            || bar.pending_commit.is_some()
        {
            return None;
        }
        Some(Target {
            scope: self.scope(grant),
            generation: shell.manager_connect_seq(),
            surface: bar.surface.id(),
            output: self.bar_output(bar)?,
            epoch: self.state.output_management.serial(),
        })
    }

    async fn offer(&mut self, grant: u64) -> (Process, Offer, PanelPrompt) {
        let (child, client) = cli(self._dir.path()).await;
        self.pump();
        let target = self.target(grant).expect("eligible bar");
        let deadline = Instant::now() + Duration::from_secs(18);
        let (pending, prompt) =
            PendingPanel::begin(client, target.scope, target.generation, deadline).expect("offer");
        (
            child,
            Offer {
                pending,
                target,
                deadline,
            },
            prompt,
        )
    }

    async fn resolve(&mut self, offer: Offer) -> Option<PanelSession> {
        let approved = self.drive(offer.pending.approve()).await?;
        let deadline = offer
            .deadline
            .min(Instant::now() + Duration::from_secs(PANEL_READ_SECONDS));
        self.pump();
        let scope = offer.target.scope;
        if self.target(scope.grant.get())? != offer.target || Instant::now() >= deadline {
            return None;
        }
        self.server
            .grant_panel_for_test(&self.state, scope, deadline);
        self.drive(approved.open(&path(self.server.socket_path()), compositor()))
            .await
    }

    fn stop(&mut self) {
        const SUPER: u32 = 125;
        const ESC: u32 = 1;
        let mut press = |code: u32| {
            self.server.intercept_broker_key(
                &self.state,
                (code + 8).into(),
                KeyState::Pressed,
                || "fixture".into(),
            )
        };
        assert!(!press(SUPER));
        assert!(press(ESC));
    }
}

fn mock_approval(prompt: PanelPrompt) {
    UnixStream::from(prompt.decision)
        .write_all(&[1])
        .expect("mock approval");
}

fn request(value: Value) -> Request {
    serde_json::from_value(value).expect("request")
}

#[tokio::test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and shell"]
async fn panel_process_mock_approval_scopes_cli_session_and_stop_interrupts_wait() {
    let mut fixture = Fixture::new();
    let _shell = fixture.launch(BUNDLED).await;
    let (_cli, offer, prompt) = fixture.offer(5).await;
    let scope = prompt.scope;
    mock_approval(prompt);
    let mut session = fixture.resolve(offer).await.expect("approved panel");
    let surface = session.surface().to_owned();
    let inspect = request(json!({"id":2,"op":"ui.inspect","scope":surface}));
    let reply = session.query(inspect.clone()).await.expect("read");
    assert!(reply.ok);
    assert_eq!(reply.fields["surface"], surface);
    assert!(
        !reply.fields["controls"]
            .as_array()
            .expect("controls")
            .is_empty()
    );
    let other = request(json!({"id":3,"op":"ui.inspect","scope":"other"}));
    assert!(matches!(session.query(other).await, Err(ErrorCode::Denied)));

    let wait = request(json!({"id":4,"op":"ui.wait","until":{"surface":surface,"stable_ms":1500}}));
    let (result, ()) = tokio::join!(biased; session.query(wait), async { fixture.stop() });
    assert!(matches!(result, Err(ErrorCode::Revoked)));
    assert!(matches!(
        session.query(inspect).await,
        Err(ErrorCode::Denied)
    ));
    assert!(fixture.open(scope).await.is_none());
}

#[tokio::test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and shell"]
async fn panel_process_mock_approval_cannot_transfer_after_output_change() {
    let mut fixture = Fixture::new();
    let _shell = fixture.launch(BUNDLED).await;
    let (_cli, offer, prompt) = fixture.offer(6).await;
    let scope = prompt.scope;
    let id = offer.target.output;
    let mut display = fixture.state.outputs.get(id).expect("display").info.clone();
    display.width -= 100;
    fixture
        .state
        .reconfigure_output(id, display)
        .expect("resize");
    fixture.wait_for_settled_bar().await;
    let current = fixture.target(scope.grant.get()).expect("resized bar");
    assert_eq!(offer.target.scope, current.scope);
    assert_eq!(offer.target.surface, current.surface);
    assert_ne!(offer.target.epoch, current.epoch);
    mock_approval(prompt);
    assert!(fixture.resolve(offer).await.is_none());
    assert!(fixture.open(scope).await.is_none());
}
