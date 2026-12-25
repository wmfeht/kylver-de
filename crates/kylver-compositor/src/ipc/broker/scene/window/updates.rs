// SPDX-License-Identifier: MIT

use std::io::ErrorKind;

use kylver_protocol::ipc::broker::scene::{PANEL_READ_LIMIT, WINDOW_REFRESH, WindowScene};

use super::{Event, UnixStream, send};

pub(super) struct Updates {
    revision: u64,
    remaining: u16,
}

impl Updates {
    #[cfg_attr(
        not(debug_assertions),
        expect(dead_code, reason = "updates constructor used by consent flow")
    )]
    pub(super) fn new() -> Self {
        Self {
            revision: 1,
            remaining: PANEL_READ_LIMIT,
        }
    }

    pub(super) fn changed(&mut self) -> Option<()> {
        self.revision = self.revision.checked_add(1)?;
        Some(())
    }

    pub(super) fn reply(&mut self, scene: WindowScene) -> Option<Event> {
        self.remaining = self.remaining.checked_sub(1)?;
        Some(Event::WindowUpdate {
            scene,
            revision: self.revision,
        })
    }

    pub(super) fn poll(&mut self, peer: &mut UnixStream, scene: WindowScene) -> Option<()> {
        let mut bytes = [0; 2];
        #[cfg(debug_assertions)]
        let read = kylver_protocol::ipc::broker::scene::receive_request(&*peer, &mut bytes)
            .map(|(n, fd)| (n, fd.is_some()));
        #[cfg(not(debug_assertions))]
        let read = std::io::Read::read(&mut *peer, &mut bytes).map(|n| (n, false));
        match read {
            Err(err) if err.kind() == ErrorKind::WouldBlock => Some(()),
            Ok((1, false)) if bytes[0] == WINDOW_REFRESH => {
                send(peer, self.reply(scene)?).then_some(())
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::{
        automation::read_frame,
        ipc::broker::scene::{FRAME_BYTES, InspectWindow, VERSION},
    };
    use std::io::{BufReader, Read, Write};

    fn scene() -> WindowScene {
        WindowScene {
            scope: InspectWindow {
                version: VERSION,
                grant: 12.try_into().expect("grant"),
                window: 41,
            },
            structural_revision: 8,
            output_id: 1,
            output_epoch: 2,
            bounds_logical: [5, 6, 800, 600],
            scale_120: 120,
            focused: true,
            keyboard_owner: true,
            pointer_target: false,
            blocking_modal: false,
        }
    }

    fn pair() -> (UnixStream, UnixStream) {
        let (host, peer) = UnixStream::pair().expect("stream pair");
        host.set_nonblocking(true).expect("nonblocking host");
        peer.set_nonblocking(true).expect("nonblocking peer");
        (host, peer)
    }

    fn assert_quiet(peer: &mut UnixStream) {
        assert!(matches!(peer.read(&mut [0]), Err(err) if err.kind() == ErrorKind::WouldBlock));
    }

    #[test]
    fn broker_scene_window_pulls_only_the_latest_revision_and_counts_the_opening_read() {
        let (mut host, mut broker) = pair();
        let mut updates = Updates::new();
        let mut scene = scene();
        assert_eq!(
            updates.reply(scene),
            Some(Event::WindowUpdate { scene, revision: 1 })
        );
        scene.pointer_target = true;
        updates.changed().expect("pointer change");
        updates.changed().expect("content change");
        updates.poll(&mut host, scene).expect("idle");
        assert_quiet(&mut broker);

        for _ in 1..PANEL_READ_LIMIT {
            broker.write_all(&[WINDOW_REFRESH]).expect("request");
            updates.poll(&mut host, scene).expect("reply");
            let event = read_frame(&mut BufReader::new(&broker), FRAME_BYTES).expect("frame");
            assert_eq!(event, Some(Event::WindowUpdate { scene, revision: 3 }));
        }
        broker.write_all(&[WINDOW_REFRESH]).expect("extra request");
        assert!(updates.poll(&mut host, scene).is_none());
        assert_quiet(&mut broker);
    }

    #[test]
    fn broker_scene_window_refresh_rejects_unknown_or_pipelined_requests_and_eof() {
        for request in [&[0][..], &[WINDOW_REFRESH, WINDOW_REFRESH]] {
            let (mut host, mut broker) = pair();
            broker.write_all(request).expect("bad request");
            assert!(Updates::new().poll(&mut host, scene()).is_none());
            assert_quiet(&mut broker);
        }
        let (mut host, broker) = pair();
        drop(broker);
        assert!(Updates::new().poll(&mut host, scene()).is_none());
    }
}
