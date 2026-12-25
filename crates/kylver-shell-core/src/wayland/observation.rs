// SPDX-License-Identifier: MIT

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::broker::scene::{HANDSHAKE, PANEL_PROMPT_SECONDS};
use rustix::net::sockopt::{socket_domain, socket_peercred, socket_type};
use rustix::net::{AddressFamily, SocketType};
use rustix::process::{Pid, geteuid, getppid};
use wayland_client::{Connection, Proxy, backend::ObjectId};

use super::{
    InspectionTarget, KylverShellManagerV1, WaylandEvent, WaylandShellState,
    kylver_shell_manager_v1,
};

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

fn consent_streams(
    wayland: impl AsFd,
    client: &UnixStream,
    decision: &UnixStream,
    parent: Option<Pid>,
) -> bool {
    trusted_pair(wayland, decision, SocketType::STREAM, parent)
        && decision.local_addr().is_ok_and(|addr| addr.is_unnamed())
        && decision.peer_addr().is_ok_and(|addr| addr.is_unnamed())
        && socket_domain(client) == Ok(AddressFamily::UNIX)
        && socket_type(client) == Ok(SocketType::STREAM)
        && client
            .local_addr()
            .is_ok_and(|addr| addr.as_pathname().is_some())
        && client.peer_addr().is_ok()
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
            || self.events.iter().any(|event| {
                matches!(
                    event,
                    WaylandEvent::ObservePanel { .. } | WaylandEvent::PanelConsent { .. }
                )
            })
        {
            return None;
        }
        self.surface_to_panel
            .keys()
            .find(|key| key.protocol_id() == id)
            .cloned()
    }

    pub(super) fn panel_consent(
        &mut self,
        manager: &KylverShellManagerV1,
        connection: &Connection,
        id: u32,
        target: InspectionTarget,
        client: OwnedFd,
        decision: OwnedFd,
    ) {
        let since = match target {
            InspectionTarget::StatusBar => {
                kylver_shell_manager_v1::EVT_REQUEST_PANEL_UPDATES_CONSENT_SINCE
            }
            #[cfg(debug_assertions)]
            InspectionTarget::FocusedWindow => {
                kylver_shell_manager_v1::EVT_REQUEST_WINDOW_CONSENT_SINCE
            }
            #[cfg(debug_assertions)]
            InspectionTarget::FocusedWindowUpdates => {
                kylver_shell_manager_v1::EVT_REQUEST_WINDOW_UPDATES_CONSENT_SINCE
            }
            #[cfg(debug_assertions)]
            InspectionTarget::XWaylandWindow => {
                kylver_shell_manager_v1::EVT_REQUEST_XWAYLAND_WINDOW_CONSENT_SINCE
            }
            #[cfg(debug_assertions)]
            InspectionTarget::XWaylandWindowUpdates => {
                kylver_shell_manager_v1::EVT_REQUEST_XWAYLAND_WINDOW_UPDATES_CONSENT_SINCE
            }
            #[cfg(debug_assertions)]
            InspectionTarget::Launcher => {
                kylver_shell_manager_v1::EVT_REQUEST_LAUNCHER_CONSENT_SINCE
            }
        };
        let Some(surface_id) = self.inspection_surface(manager, since, id) else {
            return;
        };
        let client = UnixStream::from(client);
        let decision = UnixStream::from(decision);
        if consent_streams(connection, &client, &decision, getppid()) {
            self.events.push_back(WaylandEvent::PanelConsent {
                target,
                surface_id,
                client: OwnedFd::from(client).into(),
                decision: OwnedFd::from(decision).into(),
                deadline: Instant::now() + Duration::from_secs(PANEL_PROMPT_SECONDS),
            });
        }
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
    use std::os::unix::net::{UnixDatagram, UnixListener};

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

    #[test]
    fn panel_consent_requires_a_named_client_and_private_stream_from_the_wayland_parent() {
        let (wayland, _peer) = UnixStream::pair().expect("pair");
        let (_reader, decision) = UnixStream::pair().expect("pair");
        let dir = tempfile::tempdir().expect("directory");
        let path = dir.path().join("broker");
        let listener = UnixListener::bind(&path).expect("bind");
        let caller = UnixStream::connect(path).expect("connect");
        let (client, _) = listener.accept().expect("accept");
        let pid = Some(getpid());
        assert!(consent_streams(&wayland, &client, &decision, pid));
        assert!(!consent_streams(&wayland, &client, &decision, getppid()));
        assert!(!consent_streams(&wayland, &decision, &client, pid));
        assert!(!consent_streams(&wayland, &client, &caller, pid));
        assert!(!consent_streams(&wayland, &caller, &decision, pid));
        let (_, reply) = UnixDatagram::pair().expect("pair");
        let reply = UnixStream::from(OwnedFd::from(reply));
        assert!(!consent_streams(&wayland, &client, &reply, pid));
    }
}
