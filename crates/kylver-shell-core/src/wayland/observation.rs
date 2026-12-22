// SPDX-License-Identifier: MIT

use std::os::fd::{AsFd, OwnedFd};
use std::time::Instant;

use kylver_protocol::ipc::broker::scene::HANDSHAKE;
use rustix::net::sockopt::{socket_domain, socket_peercred, socket_type};
use rustix::net::{AddressFamily, SocketType};
use rustix::process::{Pid, geteuid, getppid};
use wayland_client::{Connection, Proxy};

use super::{KylverShellManagerV1, WaylandEvent, WaylandShellState, kylver_shell_manager_v1};

fn trusted_pair(wayland: impl AsFd, reply: impl AsFd, parent: Option<Pid>) -> bool {
    let Ok(peer) = socket_peercred(wayland) else {
        return false;
    };
    Some(peer.pid) == parent
        && peer.uid == geteuid()
        && socket_domain(&reply) == Ok(AddressFamily::UNIX)
        && socket_type(&reply) == Ok(SocketType::DGRAM)
        && socket_peercred(reply) == Ok(peer)
}

impl WaylandShellState {
    pub(super) fn observe_panel(
        &mut self,
        manager: &KylverShellManagerV1,
        connection: &Connection,
        id: u32,
        reply: OwnedFd,
    ) {
        if !self.offline_observations
            || manager.version() < kylver_shell_manager_v1::EVT_OBSERVE_PANEL_SINCE
            || self.manager.as_ref() != Some(manager)
            || self
                .events
                .iter()
                .any(|event| matches!(event, WaylandEvent::ObservePanel { .. }))
            || !trusted_pair(connection, &reply, getppid())
        {
            return;
        }
        if let Some(surface_id) = self
            .surface_to_panel
            .keys()
            .find(|key| key.protocol_id() == id)
        {
            self.events.push_back(WaylandEvent::ObservePanel {
                surface_id: surface_id.clone(),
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
        assert!(trusted_pair(&wayland, &reply, pid));
        assert!(!trusted_pair(&wayland, &peer, pid));
        assert!(!trusted_pair(&wayland, &reply, getppid()));
        assert!(!trusted_pair(
            &wayland,
            UnixDatagram::unbound().expect("unbound"),
            pid
        ));
    }
}
