// SPDX-License-Identifier: MIT

use std::path::Path;
use std::time::Duration;

use kylver_protocol::ipc::{
    broker::{READY, TrustedExecutable, readiness_path},
    default_socket_path,
};
use tokio::{io::AsyncReadExt, net::UnixStream, time::timeout};

use kylver_protocol::automation::{
    DoctorAutomationReport, Isolation, MAX_INLINE_PNG_BYTES, VERSION,
};
use zbus::{
    Address, Connection, Proxy, address::Transport, connection::Builder, proxy::MethodFlags,
};

pub fn report(expires_in_s: u64) -> DoctorAutomationReport {
    let (compositor_ready, (atspi_bus, atspi_registry)) = probe().unwrap_or_default();
    DoctorAutomationReport {
        compositor_ready,
        version: VERSION,
        isolation: Isolation::LocalUnconfined,
        granted: Vec::new(),
        expires_in_s,
        atspi_bus,
        atspi_registry,
        delivery_modes: Vec::new(),
        max_inline_png_bytes: MAX_INLINE_PNG_BYTES,
        private_exports: false,
        foreground_input: false,
        physical_abort: false,
        windows: Vec::new(),
    }
}

fn probe() -> Option<(bool, (bool, bool))> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        let path = readiness_path(&default_socket_path());
        let (compositor, atspi) = tokio::join!(
            compositor_ready(&path, TrustedExecutable::sibling("kylver", None)),
            timeout(Duration::from_millis(500), accessibility())
        );
        Some((compositor, atspi.ok().flatten().unwrap_or_default()))
    })
}

async fn compositor_ready(path: &Path, executable: Option<TrustedExecutable>) -> bool {
    let Some(executable) = executable else {
        return false;
    };
    let ready = timeout(Duration::from_millis(500), async {
        let peer = UnixStream::connect(path).await.ok()?;
        if !executable.authenticates(&peer) {
            return None;
        }
        let mut response = Vec::new();
        peer.take((READY.len() + 1) as u64)
            .read_to_end(&mut response)
            .await
            .ok()?;
        Some(response == READY)
    })
    .await;
    matches!(ready, Ok(Some(true)))
}

async fn connect(address: Address) -> Option<Connection> {
    if !matches!(address.transport(), Transport::Unix(_)) {
        return None;
    }
    Builder::address(address).ok()?.build().await.ok()
}

async fn accessibility() -> Option<(bool, bool)> {
    let session = connect(Address::session().ok()?).await?;
    let bus = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
        .await
        .ok()?;
    let address: String = bus
        .call_with_flags("GetAddress", MethodFlags::NoAutoStart.into(), &())
        .await
        .ok()??;
    let atspi = connect(address.parse().ok()?).await?;
    let registry = registry_running(&atspi).await.unwrap_or(false);
    Some((true, registry))
}

async fn registry_running(bus: &Connection) -> zbus::Result<bool> {
    zbus::fdo::DBusProxy::new(bus)
        .await?
        .name_has_owner("org.a11y.atspi.Registry".try_into()?)
        .await
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncWriteExt, net::UnixListener};

    async fn sample(expected: &Path, marker: &[u8]) -> bool {
        let dir = tempfile::tempdir().expect("private directory");
        let socket = dir.path().join("readiness");
        let listener = UnixListener::bind(&socket).expect("bind");
        let trusted = TrustedExecutable::sibling("kylver", Some(expected)).expect("fixture binary");
        let send = async {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let _ = stream.write_all(marker).await;
        };
        let (ready, ()) = tokio::join!(compositor_ready(&socket, Some(trusted)), send);
        ready
    }

    #[tokio::test]
    async fn broker_readiness_authenticates_compositor_and_exact_marker() {
        let exe = std::env::current_exe().expect("test binary");
        assert!(sample(&exe, READY).await);
        assert!(!sample(Path::new("/usr/bin/false"), READY).await);
        assert!(!sample(&exe, &[]).await);
        assert!(!sample(&exe, &[READY, b"other"].concat()).await);
        assert!(!sample(&exe, &READY[1..]).await);
    }
}
