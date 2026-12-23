// SPDX-License-Identifier: MIT

use std::hash::{BuildHasher, RandomState};
use std::os::fd::AsFd;

use kylver_protocol::ipc::broker::scene::{
    ConsentWindow, ConsentWindowUpdates, WINDOW_REFRESH, WindowScene, send_window_consent,
    send_window_updates_consent,
};

use super::*;
use crate::window::WindowMode;

impl Channel {
    pub(crate) async fn consent_window(
        socket: &Path,
        compositor: TrustedExecutable,
        client: &std::os::unix::net::UnixStream,
        deadline: Instant,
        mode: WindowMode,
    ) -> Option<(Self, WindowScene)> {
        let mut peer = UnixStream::connect(socket).await.ok()?;
        if !compositor.authenticates(&peer) || Instant::now() >= deadline {
            return None;
        }
        let grant = NonZeroU64::new(RandomState::new().hash_one(0u8))?;
        match mode {
            WindowMode::Fixed => send_window_consent(
                &peer,
                ConsentWindow {
                    version: VERSION,
                    focused_window: grant,
                },
                client.as_fd(),
            ),
            WindowMode::Updates => send_window_updates_consent(
                &peer,
                ConsentWindowUpdates {
                    version: VERSION,
                    focused_window_updates: grant,
                },
                client.as_fd(),
            ),
        }
        .ok()?;
        let scene = match (mode, receive(&mut peer, FRAME_BYTES).await?) {
            (WindowMode::Fixed, Event::Window(scene))
            | (WindowMode::Updates, Event::WindowUpdate { scene, revision: 1 }) => scene,
            _ => return None,
        };
        let channel = Self {
            peer,
            compositor,
            deadline,
        };
        (scene.scope.version == VERSION
            && scene.scope.grant == grant
            && scene.focused
            && channel.current())
        .then_some((channel, scene))
    }

    pub(crate) async fn refresh_window(&mut self) -> Option<(WindowScene, u64)> {
        let end = self.deadline.min(Instant::now() + HANDSHAKE);
        let read = async {
            self.peer.write_u8(WINDOW_REFRESH).await.ok()?;
            receive(&mut self.peer, FRAME_BYTES).await
        };
        let Event::WindowUpdate { scene, revision } = timeout_at(end.into(), read).await.ok()??
        else {
            return None;
        };
        (Instant::now() < end && self.current()).then_some((scene, revision))
    }
}
