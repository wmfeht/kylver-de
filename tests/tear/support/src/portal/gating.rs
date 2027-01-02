// SPDX-License-Identifier: MIT

use kylver_compositor::state::{ClientState, KylverState};
use kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::{
    self, KylverPortalBridgeManagerV1,
};
use smithay::reexports::wayland_server::Display;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

use crate::wayland::{RegistryOnlyClient, connect_pair, pump_queue};

type Server<'a> = (&'a mut Display<KylverState>, &'a mut KylverState);
type Listing = (
    Connection,
    EventQueue<RegistryOnlyClient>,
    WlRegistry,
    RegistryOnlyClient,
);

fn list_globals(
    (display, comp_state): Server<'_>,
    client_state: ClientState,
    label: &str,
) -> Result<Listing, (String, String)> {
    let conn = connect_pair(display, client_state).map_err(|e| (format!("{label}-conn"), e))?;
    let mut queue = conn.new_event_queue::<RegistryOnlyClient>();
    let reg = conn.display().get_registry(&queue.handle(), ());
    let mut list = RegistryOnlyClient::default();
    pump_queue(&conn, &mut queue, &mut list, (display, comp_state))
        .map_err(|e| (format!("{label}-pump"), e))?;
    Ok((conn, queue, reg, list))
}

fn bind_rejected(
    conn: &Connection,
    queue: &mut EventQueue<RegistryOnlyClient>,
    list: &mut RegistryOnlyClient,
    (display, comp_state): Server<'_>,
) -> bool {
    let _ = conn.flush();
    for _ in 0..8 {
        let _ = display.dispatch_clients(comp_state);
        let _ = display.flush_clients();
        let _ = queue.dispatch_pending(list);
        if let Some(guard) = queue.prepare_read()
            && let Err(err) = guard.read()
            && !matches!(&err, WaylandError::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock)
        {
            return true;
        }
        let _ = queue.dispatch_pending(list);
        if conn.protocol_error().is_some() {
            return true;
        }
    }
    false
}

impl Dispatch<KylverPortalBridgeManagerV1, ()> for RegistryOnlyClient {
    fn event(
        _state: &mut Self,
        _proxy: &KylverPortalBridgeManagerV1,
        _event: kylver_portal_bridge_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

pub fn find_portal_bridge_global(
    display: &mut Display<KylverState>,
    comp_state: &mut KylverState,
) -> Result<(u32, u32), (String, String)> {
    let (_, _, _, list) = list_globals(
        (display, comp_state),
        ClientState::trusted_portal(),
        "portal-global",
    )?;
    list.ids
        .get("kylver_portal_bridge_manager_v1")
        .copied()
        .ok_or_else(|| {
            (
                "portal-global-missing".to_owned(),
                format!(
                    "trusted_portal client missing kylver_portal_bridge_manager_v1: {:?}",
                    list.globals
                ),
            )
        })
}

pub fn assert_client_cannot_see_or_bind_portal_bridge(
    display: &mut Display<KylverState>,
    comp_state: &mut KylverState,
    client_state: ClientState,
    label: &str,
    global_name: u32,
    global_version: u32,
) -> Result<(), (String, String)> {
    let (conn, mut queue, reg, mut list) =
        list_globals((display, comp_state), client_state, label)?;
    let qh = queue.handle();
    if !list.globals.contains("wl_compositor") {
        return Err((
            format!("{label}-missing-wl"),
            format!("{label} missing wl_compositor: {:?}", list.globals),
        ));
    }
    if list.globals.contains("kylver_portal_bridge_manager_v1") {
        return Err((
            format!("{label}-bridge-exposed"),
            format!("{label} must not see kylver_portal_bridge_manager_v1"),
        ));
    }
    let _: KylverPortalBridgeManagerV1 = reg.bind(global_name, global_version.min(4), &qh, ());
    let rejected = bind_rejected(&conn, &mut queue, &mut list, (display, comp_state));
    if !rejected {
        return Err((
            format!("{label}-bind-allowed"),
            format!("{label} was not rejected binding kylver_portal_bridge_manager_v1"),
        ));
    }
    Ok(())
}
