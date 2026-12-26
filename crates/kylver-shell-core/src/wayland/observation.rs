// SPDX-License-Identifier: MIT

use std::os::fd::{AsFd, OwnedFd};
use std::time::Instant;

use kylver_protocol::ipc::broker::scene::HANDSHAKE;
use rustix::net::sockopt::{socket_domain, socket_peercred, socket_type};
use rustix::net::{AddressFamily, SocketType};
use rustix::process::{Pid, geteuid, getppid};
use wayland_client::{Connection, Proxy, backend::ObjectId};

use super::{KylverShellManagerV1, WaylandEvent, WaylandShellState, kylver_shell_manager_v1};

fn trusted_pair(
    wayland: impl AsFd,
    reply: impl AsFd,
    kind: SocketType,
    parent: Option<Pid>,
) -> bool {
    let Ok(peer) = socket_peercred(wayland) else {
        return false;
    };
    Some(peer.pid) == parent
        && peer.uid == geteuid()
        && socket_domain(&reply) == Ok(AddressFamily::UNIX)
        && socket_type(&reply) == Ok(kind)
        && socket_peercred(reply) == Ok(peer)
}

impl WaylandShellState {
    fn inspection_surface(
        &self,
        manager: &KylverShellManagerV1,
        since: u32,
        id: u32,
    ) -> Option<ObjectId> {
        if !self.offline_observations
            || manager.version() < since
            || self.manager.as_ref() != Some(manager)
            || self
                .events
                .iter()
                .any(|event| matches!(event, WaylandEvent::ObservePanel { .. }))
        {
            return None;
        }
        self.surface_to_panel
            .keys()
            .find(|key| key.protocol_id() == id)
            .cloned()
    }

    pub(super) fn observe_panel(
        &mut self,
        manager: &KylverShellManagerV1,
        connection: &Connection,
        id: u32,
        reply: OwnedFd,
    ) {
        let Some(surface_id) = self.inspection_surface(
            manager,
            kylver_shell_manager_v1::EVT_OBSERVE_PANEL_SINCE,
            id,
        ) else {
            return;
        };
        if trusted_pair(connection, &reply, SocketType::DGRAM, getppid()) {
            self.events.push_back(WaylandEvent::ObservePanel {
                surface_id,
                reply: reply.into(),
                deadline: Instant::now() + HANDSHAKE,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::process::getpid;
    use std::os::unix::net::{UnixDatagram, UnixStream};

    #[test]
    fn panel_observation_requires_a_datagram_from_the_wayland_parent() {
        let (wayland, peer) = UnixStream::pair().expect("pair");
        let (_reader, reply) = UnixDatagram::pair().expect("pair");
        let pid = Some(getpid());
        assert!(trusted_pair(&wayland, &reply, SocketType::DGRAM, pid));
        assert!(!trusted_pair(&wayland, &peer, SocketType::DGRAM, pid));
        assert!(!trusted_pair(
            &wayland,
            &reply,
            SocketType::DGRAM,
            getppid()
        ));
        assert!(!trusted_pair(
            &wayland,
            UnixDatagram::unbound().expect("unbound"),
            SocketType::DGRAM,
            pid
        ));
    }
}
