// SPDX-License-Identifier: MIT

use std::time::Duration;

use tokio::time::timeout;
use zbus::{
    Address, Connection, Proxy, address::Transport, connection::Builder, proxy::MethodFlags,
};

use crate::binding::AtSpiSnapshot;

const ATSPI_TIMEOUT: Duration = Duration::from_millis(500);

pub fn probe_atspi_snapshot() -> AtSpiSnapshot {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return AtSpiSnapshot::unavailable();
    };
    runtime
        .block_on(async { timeout(ATSPI_TIMEOUT, probe_async()).await })
        .ok()
        .flatten()
        .unwrap_or_else(AtSpiSnapshot::unavailable)
}

async fn connect(address: Address) -> Option<Connection> {
    if !matches!(address.transport(), Transport::Unix(_)) {
        return None;
    }
    Builder::address(address).ok()?.build().await.ok()
}

async fn probe_async() -> Option<AtSpiSnapshot> {
    let session = connect(Address::session().ok()?).await?;
    let bus = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
        .await
        .ok()?;
    let address: String = bus
        .call_with_flags("GetAddress", MethodFlags::NoAutoStart.into(), &())
        .await
        .ok()??;
    let atspi = connect(address.parse().ok()?).await?;
    let registry = zbus::fdo::DBusProxy::new(&atspi)
        .await
        .ok()?
        .name_has_owner("org.a11y.atspi.Registry".try_into().ok()?)
        .await
        .unwrap_or(false);
    Some(AtSpiSnapshot {
        bus_reachable: true,
        registry_reachable: registry,
        windows: Vec::new(),
    })
}
