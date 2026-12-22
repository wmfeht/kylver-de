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
    approval: bool,
    sender: Option<String>,
    reads: mpsc::UnboundedSender<oneshot::Sender<(bool, u32)>>,
}

#[zbus::interface(name = "org.kylver.Shell.AgentConsent")]
impl Service {
    fn begin_audio_inspection(
        &mut self,
        socket: zbus::zvariant::OwnedFd,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> u64 {
        assert_eq!(
            sockopt::socket_type(&socket).expect("socket"),
            SocketType::STREAM
        );
        self.sender = Some(header.sender().expect("broker").to_string());
        if self.approval { TICKET } else { 0 }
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

async fn run(case: Case) {
    let bus = Bus::new();
    let (tx, mut reads) = mpsc::unbounded_channel();
    let service = Service {
        approval: case != Case::Deny,
        sender: None,
        reads: tx,
    };
    let shell = Builder::address(bus.address.clone())
        .expect("bus")
        .serve_at(PATH, service)
        .expect("service")
        .name(NAME)
        .expect("name")
        .build()
        .await
        .expect("connection");
    let exe = std::env::current_exe().expect("binary");
    let host = Host {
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
        "demo".into(),
        json!(3),
        Instant::now() + Duration::from_secs(5),
    );
    let drive = async {
        for marker in [READY, &[], READY] {
            let (mut peer, _) = ready.accept().await.expect("probe");
            peer.write_all(marker).await.expect("marker");
            if case == Case::Deny {
                return;
            }
        }
        let mut watch = badge(&activity).await;
        let shown = Instant::now();
        match case {
            Case::Stop => {
                sleep(Duration::from_millis(50)).await;
                watch.write_all(b"stop").await.expect("stop");
            }
            Case::ReplaceShell => {
                shell.release_name(NAME).await.expect("release");
                shell.request_name(NAME).await.expect("own name");
            }
            Case::Disconnect => client
                .shutdown(std::net::Shutdown::Both)
                .expect("disconnect"),
            _ => {
                let reply = reads.recv().await.expect("read");
                assert!(shown.elapsed() >= Duration::from_millis(950));
                if case == Case::StopDuringRead {
                    watch.write_all(b"stop").await.expect("stop");
                }
                let _ = reply.send((true, if case == Case::InvalidVolume { 151 } else { 50 }));
            }
        }
        assert!(watch.read_u8().await.is_err());
    };
    let (result, ()) = timeout(Duration::from_secs(6), async {
        tokio::join!(deliver, drive)
    })
    .await
    .expect("deadline");
    assert!(reads.try_recv().is_err());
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
