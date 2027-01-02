// SPDX-License-Identifier: MIT

use std::{
    fs,
    os::unix::{fs::symlink, net::UnixStream},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::shell_protocol::test_client::{HandleEvent, TestDispatch};
use kylver_core::Size;
use kylver_protocol::{
    ipc::CompositorSnapshot,
    wayland::client::kylver_shell_manager_v1::{
        Event as ClientManagerEvent, KylverShellManagerV1 as ClientManager,
    },
};
use rustix::process::{Uid, getuid};
use smithay::reexports::wayland_server::Display;
use tempfile::TempDir;
use wayland_client::{Connection, QueueHandle, delegate_dispatch, protocol::wl_registry};

use super::{
    ExternalShellTrustConfig, TrustDecision, TrustRejectionReason, classify_accepted_client,
    payloads::{MAX_APP_CATALOG_BYTES, read_shell_reply_memfd},
    peer::{cgroup_mentions_unit, effective_expected_exe},
    spawn_trusted_shell_with_args, verify_peer_identity,
};
use crate::{
    shell_supervisor::{ShellOwnershipMode, SupervisorStatus},
    state::{ClientState, KylverState},
};

mod broker;
mod catalog;
mod dpms;
mod frames;
mod hardware;
mod hdr;
mod hdr_notice;
mod hdr_pinning;
mod input_region;
mod keyboard;
mod manager;
mod outputs;
mod peer;
mod repeat;
mod session_lock;
mod stacking;

type Server<'a> = (&'a mut Display<KylverState>, &'a mut KylverState);
type ClientQueue<'a, C> = (
    &'a Connection,
    &'a mut wayland_client::EventQueue<C>,
    &'a mut C,
);

fn pump<C: 'static>(
    (display, state): Server<'_>,
    (conn, queue, client): ClientQueue<'_, C>,
    rounds: usize,
) {
    for _ in 0..rounds {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
        for _ in 0..16 {
            let read_more = queue
                .prepare_read()
                .is_some_and(|guard| matches!(guard.read(), Ok(n) if n > 0));
            queue.dispatch_pending(client).expect("dispatch client");
            if !read_more {
                break;
            }
        }
    }
}

// Panel tests drain events already queued before reading from the connection.
fn pump_panels<C: 'static>(
    (display, state): Server<'_>,
    (conn, queue, client): ClientQueue<'_, C>,
) {
    for _ in 0..8 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("server dispatch");
        display.flush_clients().expect("server flush");
        for _ in 0..16 {
            let _ = queue.dispatch_pending(client);
            let read_more = conn
                .prepare_read()
                .is_some_and(|guard| matches!(guard.read(), Ok(n) if n > 0));
            let _ = queue.dispatch_pending(client);
            if !read_more {
                break;
            }
        }
    }
}

struct Fixture<'a, C> {
    display: &'a mut Display<KylverState>,
    state: &'a mut KylverState,
    conn: &'a Connection,
    queue: &'a mut wayland_client::EventQueue<C>,
    client: &'a mut C,
}

impl<C: 'static> Fixture<'_, C> {
    fn pump(&mut self) {
        pump(
            (self.display, self.state),
            (self.conn, self.queue, self.client),
            4,
        );
    }

    fn pump_panels(&mut self) {
        pump_panels(
            (self.display, self.state),
            (self.conn, self.queue, self.client),
        );
    }
}
