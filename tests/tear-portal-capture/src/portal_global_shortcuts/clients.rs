// SPDX-License-Identifier: MIT

use std::{os::unix::net::UnixStream, sync::Arc};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_protocol::wayland::{
    client::{
        kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
        kylver_portal_hotkey_session_v1::{self, KylverPortalHotkeySessionV1},
        xx_hotkey_manager_v1::XxHotkeyManagerV1,
        xx_hotkey_v1::{self, DenyReason as XxDenyReason, XxHotkeyV1},
    },
    unpack_u64,
};
use smithay::reexports::wayland_server::{Client, Display};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    protocol::wl_registry::{self, WlRegistry},
};

#[derive(Default)]
pub struct ClientData {
    pub globals: Vec<(String, u32)>,
    pub xx_mgr: Option<XxHotkeyManagerV1>,
    pub bridge_mgr: Option<KylverPortalBridgeManagerV1>,
    pub triggered: Vec<(u32, String)>,
    pub released: Vec<u32>,
    pub revoked: Vec<(u32, String)>,
    pub portal_bound: Vec<(String, String)>,
    pub portal_failed: Vec<(String, u32, String)>,
    pub portal_activated: Vec<(String, u64, String)>,
    pub portal_deactivated: Vec<(String, u64)>,
    pub portal_revoked: Vec<(String, u32, String)>,
}

impl Dispatch<WlRegistry, ()> for ClientData {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((interface.clone(), version));
            match interface.as_str() {
                "xx_hotkey_manager_v1" if state.xx_mgr.is_none() => {
                    state.xx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "kylver_portal_bridge_manager_v1" if state.bridge_mgr.is_none() => {
                    state.bridge_mgr = Some(registry.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<XxHotkeyV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &XxHotkeyV1,
        event: xx_hotkey_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xx_hotkey_v1::Event::Triggered {
                time_msec,
                activation_token,
            } => state.triggered.push((time_msec, activation_token)),
            xx_hotkey_v1::Event::Released { time_msec } => state.released.push(time_msec),
            xx_hotkey_v1::Event::Revoked { reason, message } => {
                let raw = match reason {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                state.revoked.push((raw, message));
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverPortalHotkeySessionV1, ()> for ClientData {
    fn event(
        state: &mut Self,
        _: &KylverPortalHotkeySessionV1,
        event: kylver_portal_hotkey_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_portal_hotkey_session_v1::Event::Bound {
                shortcut_id,
                trigger,
            } => state.portal_bound.push((shortcut_id, trigger)),
            kylver_portal_hotkey_session_v1::Event::BindFailed {
                shortcut_id,
                reason,
                message,
            } => {
                let raw = match reason {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                state.portal_failed.push((shortcut_id, raw, message));
            }
            kylver_portal_hotkey_session_v1::Event::Activated {
                shortcut_id,
                timestamp_lo,
                timestamp_hi,
                activation_token,
            } => state.portal_activated.push((
                shortcut_id,
                unpack_u64(timestamp_lo, timestamp_hi),
                activation_token,
            )),
            kylver_portal_hotkey_session_v1::Event::Deactivated {
                shortcut_id,
                timestamp_lo,
                timestamp_hi,
            } => state
                .portal_deactivated
                .push((shortcut_id, unpack_u64(timestamp_lo, timestamp_hi))),
            kylver_portal_hotkey_session_v1::Event::Revoked {
                shortcut_id,
                reason,
                message,
            } => {
                let raw = match reason {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                state.portal_revoked.push((shortcut_id, raw, message));
            }
            _ => {}
        }
    }
}

delegate_noop!(ClientData: ignore XxHotkeyManagerV1);
delegate_noop!(ClientData: ignore KylverPortalBridgeManagerV1);

pub struct ConnectedClient {
    pub _server_client: Client,
    pub conn: Connection,
    pub queue: EventQueue<ClientData>,
    pub qh: QueueHandle<ClientData>,
    pub data: ClientData,
    pub _registry: WlRegistry,
}

impl ConnectedClient {
    pub fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        client_state: Arc<ClientState>,
    ) -> Result<Self, String> {
        let (srv, cli) = UnixStream::pair().map_err(|e| e.to_string())?;
        let server_client = display
            .handle()
            .insert_client(srv, client_state)
            .map_err(|e| e.to_string())?;
        let conn = Connection::from_socket(cli).map_err(|e| e.to_string())?;
        let queue = conn.new_event_queue::<ClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut client = Self {
            _server_client: server_client,
            conn,
            queue,
            qh,
            data: ClientData::default(),
            _registry: registry,
        };
        client.pump(display, state);
        Ok(client)
    }

    pub fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.data);
            let _ = self.conn.flush();
        }
    }

    pub fn clear_events(&mut self) {
        self.data.triggered.clear();
        self.data.released.clear();
        self.data.revoked.clear();
        self.data.portal_bound.clear();
        self.data.portal_failed.clear();
        self.data.portal_activated.clear();
        self.data.portal_deactivated.clear();
        self.data.portal_revoked.clear();
    }
}

pub fn has_deny_reason(events: &[(u32, String)], expected: XxDenyReason) -> bool {
    events.iter().any(|(code, _)| *code == expected as u32)
}
