// SPDX-License-Identifier: MIT

use std::path::Path;
use std::time::Instant;

use kylver_protocol::automation::{read_frame, write_frame};
use kylver_protocol::ipc::{
    broker::{
        TrustedExecutable,
        scene::{Event, FRAME_BYTES, HANDSHAKE, InspectPanel, PanelScene, VERSION, path},
    },
    default_socket_path,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::timeout_at;

pub struct SceneWatch {
    scene: PanelScene,
    peer: UnixStream,
    compositor: TrustedExecutable,
    deadline: Instant,
}

impl SceneWatch {
    pub async fn inspect(scope: InspectPanel, deadline: Instant) -> Option<Self> {
        let compositor = TrustedExecutable::sibling("kylver", None)?;
        Self::open(&path(&default_socket_path()), compositor, scope, deadline).await
    }

    async fn open(
        socket: &Path,
        compositor: TrustedExecutable,
        scope: InspectPanel,
        deadline: Instant,
    ) -> Option<Self> {
        if scope.version != VERSION || Instant::now() >= deadline {
            return None;
        }
        let handshake = deadline.min(Instant::now() + HANDSHAKE);
        let connect = async {
            let mut peer = UnixStream::connect(socket).await.ok()?;
            if !compositor.authenticates(&peer) || Instant::now() >= handshake {
                return None;
            }
            let mut frame = Vec::new();
            write_frame(&mut frame, &scope, FRAME_BYTES).ok()?;
            peer.write_all(&frame).await.ok()?;
            let scene = receive(&mut peer).await?;
            let watch = Self {
                scene,
                peer,
                compositor,
                deadline,
            };
            (Instant::now() < handshake && watch.current()?.scope == scope).then_some(watch)
        };
        timeout_at(handshake.into(), connect).await.ok()?
    }

    pub fn current(&self) -> Option<&PanelScene> {
        let mut fds = [PollFd::new(&self.peer, PollFlags::IN | PollFlags::RDHUP)];
        (self.compositor.authenticates(&self.peer)
            && matches!(poll(&mut fds, Some(&Timespec::default())), Ok(0))
            && Instant::now() < self.deadline)
            .then_some(&self.scene)
    }

    pub async fn revoked(mut self) {
        // Any further bytes, EOF or transport error revoke the one-shot snapshot.
        let _ = timeout_at(self.deadline.into(), self.peer.read_u8()).await;
    }
}

async fn receive(peer: &mut UnixStream) -> Option<PanelScene> {
    let mut bytes = [0; FRAME_BYTES];
    let mut len = 0;
    while len < bytes.len() {
        let count = peer.read(&mut bytes[len..]).await.ok()?;
        if count == 0 {
            return None;
        }
        len += count;
        if bytes[..len].contains(&b'\n') {
            let mut input = &bytes[..len];
            let Event::Panel(scene) = read_frame(&mut input, FRAME_BYTES).ok()?? else {
                return None;
            };
            return input.is_empty().then_some(scene);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    fn scene() -> PanelScene {
        PanelScene {
            scope: InspectPanel {
                version: VERSION,
                grant: 11.try_into().expect("lease"),
                panel: 2.try_into().expect("panel"),
            },
            structural_revision: 3,
            shell_generation: 4,
            origin_logical: [10, 20],
            size_logical: [50, 60],
            scale_120: 120,
            last_frame_seq: Some(9),
        }
    }

    async fn sample(expected: &Path, event: Event) -> (Option<SceneWatch>, UnixStream) {
        let dir = tempfile::tempdir().expect("directory");
        let path = dir.path().join("scene");
        let socket = UnixListener::bind(&path).expect("listener");
        let trusted = TrustedExecutable::sibling("kylver", Some(expected)).expect("binary");
        let deadline = Instant::now() + HANDSHAKE;
        let client = SceneWatch::open(&path, trusted, scene().scope, deadline);
        let response = async {
            let (mut peer, _) = socket.accept().await.expect("peer");
            let mut bytes = Vec::new();
            write_frame(&mut bytes, &event, FRAME_BYTES).expect("event");
            let _ = peer.write_all(&bytes).await;
            peer
        };
        tokio::join!(client, response)
    }

    #[tokio::test]
    async fn broker_scene_verifies_compositor_scope_and_revocation() {
        let expected = std::env::current_exe().expect("binary");
        let (watch, mut peer) = sample(&expected, Event::Panel(scene())).await;
        let watch = watch.expect("trusted scene");
        assert_eq!(watch.current(), Some(&scene()));
        peer.write_all(b"{\"event\":\"revoked\"}\n")
            .await
            .expect("revocation");
        assert!(watch.current().is_none());
        watch.revoked().await;
        let mut wrong = scene();
        wrong.scope.grant = 3.try_into().expect("grant");
        assert!(sample(&expected, Event::Panel(wrong)).await.0.is_none());
        assert!(sample(&expected, Event::Revoked).await.0.is_none());
        let (watch, mut other) = sample(Path::new("/usr/bin/false"), Event::Panel(scene())).await;
        assert!(watch.is_none());
        let mut bytes = Vec::new();
        let _ = other.read_to_end(&mut bytes).await;
        assert!(bytes.is_empty());
    }
}
