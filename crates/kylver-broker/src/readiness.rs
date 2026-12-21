// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_protocol::automation::{
    DoctorAutomationReport, Isolation, MAX_INLINE_PNG_BYTES, VERSION,
};
use zbus::{
    Address, Connection, Proxy, address::Transport, connection::Builder, proxy::MethodFlags,
};

pub fn report(expires_in_s: u64) -> DoctorAutomationReport {
    let (atspi_bus, atspi_registry) = probe().unwrap_or_default();
    DoctorAutomationReport {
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

fn probe() -> Option<(bool, bool)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_millis(500), accessibility())
            .await
            .ok()?
    })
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
