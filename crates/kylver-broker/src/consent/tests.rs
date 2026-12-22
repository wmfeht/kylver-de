// SPDX-License-Identifier: MIT

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::process::{Child, Command, Stdio};

use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use super::*;

const WAIT: Duration = Duration::from_secs(3);

struct Prompt {
    socket: OwnedFd,
    response: oneshot::Sender<bool>,
}

struct Service(mpsc::UnboundedSender<Prompt>);

#[zbus::interface(name = "org.kylver.Shell.AgentConsent")]
impl Service {
    async fn request_audio_inspection(&self, socket: zbus::zvariant::OwnedFd) -> bool {
        let (response, decision) = oneshot::channel();
        let _ = self.0.send(Prompt {
            socket: socket.into(),
            response,
        });
        decision.await.unwrap_or(false)
    }
}

pub(super) struct Bus {
    child: Child,
    pub(super) address: Address,
    pub(super) dir: tempfile::TempDir,
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Bus {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().expect("private bus");
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .arg(format!("--address=unix:path={}/bus", dir.path().display()))
            .stdout(Stdio::piped())
            .spawn()
            .expect("start private bus");
        let address = BufReader::new(child.stdout.take().expect("stdout"))
            .lines()
            .next()
            .expect("started")
            .expect("address")
            .parse()
            .expect("unix address");
        Self {
            child,
            address,
            dir,
        }
    }

    async fn service(&self) -> (Connection, mpsc::UnboundedReceiver<Prompt>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let conn = Builder::address(self.address.clone())
            .expect("bus")
            .serve_at(PATH, Service(tx))
            .expect("interface")
            .name(NAME)
            .expect("name")
            .build()
            .await
            .expect("own name");
        (conn, rx)
    }

    pub(super) fn pair(&self) -> (UnixStream, UnixStream) {
        let path = self.dir.path().join("client");
        let listener = UnixListener::bind(&path).expect("bind");
        let peer = UnixStream::connect(&path).expect("connect");
        let (client, _) = listener.accept().expect("accepted");
        (client, peer)
    }

    async fn request(&self, client: &UnixStream, limit: Duration) -> bool {
        let expected = std::env::current_exe().expect("mock shell");
        bounded(
            self.address.clone(),
            client,
            &expected,
            Instant::now() + limit,
        )
        .await
    }
}

async fn prompt(rx: &mut mpsc::UnboundedReceiver<Prompt>) -> Prompt {
    timeout(WAIT, rx.recv())
        .await
        .expect("prompt deadline")
        .expect("prompt")
}

#[tokio::test]
async fn consent_forwards_only_the_accepted_socket_and_requires_approval() {
    let bus = Bus::new();
    let (_shell, mut rx) = bus.service().await;
    let (client, _peer) = bus.pair();
    for answer in [true, false] {
        let (approved, ()) = tokio::join!(bus.request(&client, WAIT), async {
            let request = prompt(&mut rx).await;
            let inode = |fd: &dyn AsFd| rustix::fs::fstat(fd).expect("socket").st_ino;
            assert_eq!(inode(&request.socket), inode(&client));
            request.response.send(answer).expect("reply");
        });
        assert_eq!(approved, answer);
    }
}

#[tokio::test]
async fn consent_rejects_impostors_and_invalid_clients_before_sending_any_fd() {
    let bus = Bus::new();
    let (_shell, mut rx) = bus.service().await;
    let (client, peer) = bus.pair();
    let wrong = Path::new("/usr/bin/false");
    assert!(!bounded(bus.address.clone(), &client, wrong, Instant::now() + WAIT).await);
    assert!(!bus.request(&client, Duration::ZERO).await);
    assert!(!bus.request(&peer, WAIT).await);
    drop(peer);
    assert!(!bus.request(&client, WAIT).await);
    assert!(rx.try_recv().is_err());
    assert!(Peer::pin(rustix::process::getpid(), geteuid().as_raw() ^ 1, None).is_none());
}

#[tokio::test]
async fn consent_losing_and_reacquiring_name_invalidates_pending_request() {
    let bus = Bus::new();
    let (shell, mut rx) = bus.service().await;
    let (client, _peer) = bus.pair();
    let (approved, ()) = tokio::join!(bus.request(&client, WAIT), async {
        let request = prompt(&mut rx).await;
        shell.release_name(NAME).await.expect("release");
        let (replacement, mut other) = bus.service().await;
        replacement.release_name(NAME).await.expect("release");
        shell.request_name(NAME).await.expect("reacquire");
        let _ = request.response.send(true);
        assert!(other.try_recv().is_err());
    });
    assert!(!approved);
}

#[tokio::test]
async fn consent_exits_on_client_disconnect_even_with_pending_prompt() {
    let bus = Bus::new();
    let (_shell, mut rx) = bus.service().await;
    let (client, peer) = bus.pair();
    let (approved, pending) = tokio::join!(timeout(WAIT / 2, bus.request(&client, WAIT)), async {
        let request = prompt(&mut rx).await;
        drop(peer);
        request
    });
    assert!(!approved.expect("disconnect cancels"));
    let _ = pending.response.send(true);
}

#[tokio::test]
async fn consent_late_approval_does_not_apply_to_next_request() {
    let bus = Bus::new();
    let (_shell, mut rx) = bus.service().await;
    let (client, _peer) = bus.pair();
    let (approved, first) = tokio::join!(bus.request(&client, WAIT / 6), prompt(&mut rx));
    assert!(!approved);
    let (approved, ()) = tokio::join!(bus.request(&client, WAIT), async {
        let second = prompt(&mut rx).await;
        let _ = first.response.send(true);
        second.response.send(false).expect("reply");
    });
    assert!(!approved);
}

#[test]
fn consent_pinned_process_expires_on_exit() {
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .spawn()
        .expect("child");
    let pid = Pid::from_raw(child.id().try_into().expect("pid")).expect("pid");
    let peer = Peer::pin(pid, geteuid().as_raw(), None).expect("pin");
    assert!(peer.current());
    drop(child.stdin.take());
    child.wait().expect("exit");
    assert!(!peer.current());
}
