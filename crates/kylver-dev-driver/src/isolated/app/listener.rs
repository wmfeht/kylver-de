// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Instant;

use anyhow::Result;
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry,
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

struct Registry;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Registry {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(Registry: ignore WpSecurityContextManagerV1);
delegate_noop!(Registry: ignore WpSecurityContextV1);

pub(super) struct Listener {
    pub(super) slot: usize,
    pub(super) path: PathBuf,
    _close: UnixStream,
}

impl Listener {
    pub(super) fn start(
        display: &Path,
        root: &Path,
        slot: usize,
        deadline: Instant,
    ) -> Result<Self> {
        let stream = UnixStream::connect(display)?;
        let path = root.join("wayland");
        let (tx, rx) = mpsc::sync_channel(1);
        std::thread::Builder::new().spawn(move || {
            let _ = tx.send(Self::register(stream, path, slot));
        })?;
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))?
    }

    fn register(stream: UnixStream, path: PathBuf, slot: usize) -> Result<Self> {
        let connection = Connection::from_socket(stream)?;
        let (globals, mut queue) = registry_queue_init::<Registry>(&connection)?;
        let handle = queue.handle();
        let manager: WpSecurityContextManagerV1 = globals.bind(&handle, 1..=1, ())?;
        let listener = UnixListener::bind(&path)?;
        let (reader, writer) = UnixStream::pair()?;
        let context = manager.create_listener(listener.as_fd(), reader.as_fd(), &handle, ());
        context.set_sandbox_engine("kylver-dev-driver".into());
        context.set_app_id("org.kylver.DevelopmentApplication".into());
        context.set_instance_id(slot.to_string());
        context.commit();
        context.destroy();
        queue.roundtrip(&mut Registry)?;
        Ok(Self {
            slot,
            path,
            _close: writer,
        })
    }
}
