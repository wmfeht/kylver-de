// SPDX-License-Identifier: MIT

use super::*;
use crate::consent::tests::Bus;
use kylver_protocol::{automation::read_frame, ipc::broker::READY};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const TICKET: u64 = 87;

struct Service {
    prompt: Option<oneshot::Sender<oneshot::Sender<bool>>>,
    sender: Option<String>,
    reads: mpsc::UnboundedSender<oneshot::Sender<(bool, u32)>>,
}

#[zbus::interface(name = "org.kylver.Shell.AgentConsent")]
impl Service {
    async fn begin_audio_inspection(
        &mut self,
        socket: zbus::zvariant::OwnedFd,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> u64 {
        assert_eq!(
            sockopt::socket_type(&socket).expect("socket"),
            SocketType::STREAM
        );
        self.sender = Some(header.sender().expect("broker").to_string());
        let (reply, rx) = oneshot::channel();
        self.prompt
            .take()
            .expect("one prompt")
            .send(reply)
            .expect("prompt");
        if rx.await.expect("answer") { TICKET } else { 0 }
    }

    async fn read_audio_inspection(
        &self,
        ticket: u64,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> (bool, u32) {
        assert_eq!(
            self.sender.as_deref(),
            Some(header.sender().expect("broker").as_str())
        );
        assert_eq!(ticket, TICKET);
        let (reply, rx) = oneshot::channel();
        self.reads.send(reply).expect("read");
        rx.await.unwrap_or_default()
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Case {
    Allow,
    Deny,
    Stop,
    StopDuringRead,
    ReplaceShell,
    Disconnect,
    InvalidVolume,
    OtherSession,
}

async fn badge(listener: &UnixListener) -> tokio::net::UnixStream {
    let (mut peer, _) = listener.accept().await.expect("activity");
    let mut bytes = Vec::new();
    BufReader::new(&mut peer)
        .read_until(b'\n', &mut bytes)
        .await
        .expect("request");
    let request: scene::ShowActivity = serde_json::from_slice(&bytes).expect("activity");
    let event = scene::Event::Presented {
        activity: request.activity,
    };
    bytes.clear();
    write_frame(&mut bytes, &event, scene::FRAME_BYTES).expect("receipt");
    peer.write_all(&bytes).await.expect("presented");
    peer
}

async fn serve_shell(address: Address, path: PathBuf) {
    let (prompt, decision) = oneshot::channel();
    let (tx, mut reads) = mpsc::unbounded_channel();
    let service = Service {
        prompt: Some(prompt),
        sender: None,
        reads: tx,
    };
    let shell = Builder::address(address)
        .expect("bus")
        .serve_at(PATH, service)
        .expect("service")
        .name(NAME)
        .expect("name")
        .build()
        .await
        .expect("connection");
    let mut link = tokio::net::UnixStream::connect(path).await.expect("link");
    let reply = tokio::select! {
        reply = decision => reply.expect("prompt"),
        result = link.read_u8() => {
            assert!(result.is_err());
            return;
        }
    };
    link.write_u8(b'?').await.expect("prompt");
    reply
        .send(link.read_u8().await.expect("decision") == b'y')
        .expect("answer");
    tokio::select! {
        reply = reads.recv() => {
            link.write_u8(b'r').await.expect("read");
            let volume = link.read_u8().await.expect("volume");
            let _ = reply.expect("read").send((true, u32::from(volume)));
        }
        result = link.read_u8() => {
            if result.is_err() { return; }
            assert_eq!(result.expect("replace"), b'x');
            shell.release_name(NAME).await.expect("release");
            shell.request_name(NAME).await.expect("own name");
        }
    }
    assert!(link.read_u8().await.is_err());
    assert!(reads.try_recv().is_err());
}

#[tokio::test]
#[ignore = "private child of the audio demo test"]
async fn audio_demo_shell_child() {
    let Ok(raw) = std::env::var("TEST_AUDIO_BUS") else {
        return;
    };
    let address = raw.parse().expect("bus");
    let path = std::env::var_os("TEST_AUDIO_LINK").expect("path");
    serve_shell(address, path.into()).await;
}

async fn start_shell(
    bus: &Bus,
    case: Case,
) -> (tokio::net::UnixStream, Option<tokio::process::Child>) {
    let path = bus.dir.path().join("link");
    let listener = UnixListener::bind(&path).expect("link");
    let child = if case == Case::OtherSession {
        tokio::spawn(serve_shell(bus.address.clone(), path));
        None
    } else {
        Some(
            tokio::process::Command::new(std::env::current_exe().expect("binary"))
                .args([
                    "--ignored",
                    "--exact",
                    "consent::demo::tests::audio_demo_shell_child",
                ])
                .env("TEST_AUDIO_BUS", bus.address.to_string())
                .env("TEST_AUDIO_LINK", path)
                .stdout(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .expect("shell"),
        )
    };
    let (link, _) = timeout(Duration::from_secs(3), listener.accept())
        .await
        .expect("child deadline")
        .expect("link");
    (link, child)
}

async fn run(case: Case) {
    exercise(case, false).await;
}

struct DriveContext<'a> {
    case: Case,
    rehearsal: bool,
    ready: &'a UnixListener,
    activity: &'a UnixListener,
    link: &'a mut tokio::net::UnixStream,
    client: &'a UnixStream,
}

async fn drive_case(mut ctx: DriveContext<'_>) {
    let (mut peer, _) = ctx.ready.accept().await.expect("probe");
    peer.write_all(READY).await.expect("marker");
    drop(peer);
    if ctx.case == Case::OtherSession {
        return;
    }
    assert_eq!(ctx.link.read_u8().await.expect("prompt"), b'?');
    if ctx.case == Case::Deny {
        ctx.link.write_u8(b'n').await.expect("deny");
        return;
    }
    ctx.link.write_u8(b'y').await.expect("allow");
    for marker in [&[][..], READY] {
        let (mut peer, _) = ctx.ready.accept().await.expect("probe");
        peer.write_all(marker).await.expect("marker");
    }
    let mut watch = badge(ctx.activity).await;
    let shown = Instant::now();
    match ctx.case {
        Case::Stop => {
            let delay_ms = if ctx.rehearsal { 3500 } else { 50 };
            sleep(Duration::from_millis(delay_ms)).await;
            watch.write_all(b"stop").await.expect("stop");
        }
        Case::ReplaceShell => ctx.link.write_u8(b'x').await.expect("replace"),
        Case::Disconnect => ctx
            .client
            .shutdown(std::net::Shutdown::Both)
            .expect("disconnect"),
        _ => drive_read_step(&mut ctx, &mut watch, shown).await,
    }
    assert!(watch.read_u8().await.is_err());
}

async fn drive_read_step(
    ctx: &mut DriveContext<'_>,
    watch: &mut tokio::net::UnixStream,
    shown: Instant,
) {
    assert_eq!(ctx.link.read_u8().await.expect("read"), b'r');
    let minimum_ms = if ctx.rehearsal { 4950 } else { 950 };
    assert!(shown.elapsed() >= Duration::from_millis(minimum_ms));
    if ctx.case == Case::StopDuringRead {
        watch.write_all(b"stop").await.expect("stop");
    }
    let volume = if ctx.case == Case::InvalidVolume {
        151
    } else {
        50
    };
    ctx.link.write_u8(volume).await.expect("volume");
}

async fn exercise(case: Case, rehearsal: bool) {
    let bus = Bus::new();
    let (mut link, child) = start_shell(&bus, case).await;
    let exe = std::env::current_exe().expect("binary");
    let host = Host {
        rehearsal,
        address: bus.address.clone(),
        control: bus.dir.path().join("control"),
        compositor: TrustedExecutable::sibling("kylver", Some(&exe)).expect("binary"),
        shell: exe,
    };
    let ready = UnixListener::bind(readiness_path(&host.control)).expect("ready");
    let activity = UnixListener::bind(scene::path(&host.control)).expect("activity");
    let (server, client) = bus.pair();
    let deliver = host.deliver(
        &server,
        DeliverRequest {
            session: "demo".into(),
            id: json!(3),
            deadline: Instant::now() + Duration::from_secs(10),
        },
    );
    let drive = drive_case(DriveContext {
        case,
        rehearsal,
        ready: &ready,
        activity: &activity,
        link: &mut link,
        client: &client,
    });
    let (result, ()) = timeout(Duration::from_secs(11), async {
        tokio::join!(deliver, drive)
    })
    .await
    .expect("deadline");
    timeout(Duration::from_secs(2), async {
        link.shutdown().await.expect("finish");
        assert!(link.read_u8().await.is_err(), "unexpected prompt or read");
        if let Some(mut child) = child {
            assert!(child.wait().await.expect("child status").success());
        }
    })
    .await
    .expect("shell exit");
    drop(server);
    client
        .set_read_timeout(Some(Duration::from_millis(250)))
        .expect("timeout");
    let actual =
        read_frame::<Value>(&mut io::BufReader::new(client), MAX_REPLY_BYTES).expect("read client");
    if case == Case::Allow {
        result.expect("allowed").expect("write");
        assert_eq!(
            actual,
            Some(json!({"id":3,"ok":true,"muted":true,"volume_pct":50}))
        );
    } else {
        assert!(result.is_none());
        assert_eq!(actual, None);
    }
}

#[tokio::test]
async fn audio_demo_releases_only_a_valid_observation_from_the_pinned_shell() {
    run(Case::Allow).await;
    run(Case::InvalidVolume).await;
}

#[tokio::test]
async fn audio_demo_denial_stop_and_peer_loss_prevent_read_and_disclosure() {
    for case in [
        Case::Deny,
        Case::Stop,
        Case::ReplaceShell,
        Case::Disconnect,
        Case::StopDuringRead,
    ] {
        run(case).await;
    }
}

#[tokio::test]
async fn audio_demo_does_not_forward_socket_to_another_sessions_shell() {
    run(Case::OtherSession).await;
}

#[tokio::test]
async fn audio_demo_rehearsal_waits_five_seconds_and_honors_late_stop() {
    exercise(Case::Stop, true).await;
    exercise(Case::Allow, true).await;
}
