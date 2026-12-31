// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use kylver_protocol::wayland::client::{
    kylver_portal_bridge_manager_v1::{InhibitFlag, KylverPortalBridgeManagerV1},
    kylver_portal_inhibit_v1::KylverPortalInhibitV1,
    kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1},
};
use tokio::sync::mpsc;
use tracing::{debug, warn};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    protocol::wl_registry::{self, WlRegistry},
};

use super::{PortalSessionMonitorEvent, SharedStatus};

pub(super) struct DesiredInhibit {
    pub(super) app_id: String,
    pub(super) reason: String,
    pub(super) flags: u32,
}

pub(super) struct DesiredMonitor {
    pub(super) event_tx: mpsc::UnboundedSender<PortalSessionMonitorEvent>,
}

#[derive(Default)]
pub(super) struct DesiredState {
    pub(super) inhibits: BTreeMap<u64, DesiredInhibit>,
    pub(super) monitors: BTreeMap<u64, DesiredMonitor>,
}

#[derive(Default)]
pub(super) struct PortalWaylandGlobals {
    pub(super) bridge_manager: Option<KylverPortalBridgeManagerV1>,
    bridge_manager_global_name: Option<u32>,
    pub(super) available: BTreeMap<String, (u32, u32)>,
}

impl PortalWaylandGlobals {
    // Future portal backends (#886, #880, #882, #894) bind sibling globals here
    // (such as virtual pointer/keyboard managers) on the same shared connection.
    fn bind_global(
        &mut self,
        registry: &WlRegistry,
        name: u32,
        interface: &str,
        version: u32,
        qh: &QueueHandle<ConnectionState>,
    ) -> bool {
        self.available.insert(interface.to_owned(), (name, version));
        if interface == "kylver_portal_bridge_manager_v1" && self.bridge_manager.is_none() {
            self.bridge_manager = Some(registry.bind(name, version.min(1), qh, ()));
            self.bridge_manager_global_name = Some(name);
            debug!(
                global_name = name,
                version = version.min(1),
                "bound kylver_portal_bridge_manager_v1 on shared portal Wayland connection"
            );
            return true;
        }
        false
    }

    fn remove_global(&mut self, name: u32) -> bool {
        self.available
            .retain(|_, (global_name, _)| *global_name != name);
        if self.bridge_manager_global_name == Some(name) {
            if let Some(manager) = self.bridge_manager.take() {
                manager.destroy();
            }
            self.bridge_manager_global_name = None;
            return true;
        }
        false
    }

    fn destroy_all(&mut self) {
        if let Some(manager) = self.bridge_manager.take() {
            manager.destroy();
        }
        self.bridge_manager_global_name = None;
        self.available.clear();
    }
}

pub(super) struct ConnectionState {
    pub(super) globals: PortalWaylandGlobals,
    pub(super) live_inhibits: HashMap<u64, KylverPortalInhibitV1>,
    pub(super) live_monitors: HashMap<u64, KylverPortalSessionMonitorV1>,
    pub(super) monitor_senders: HashMap<u64, mpsc::UnboundedSender<PortalSessionMonitorEvent>>,
    pub(super) status: Arc<SharedStatus>,
    pub(super) manager_appeared: bool,
    pub(super) manager_removed: bool,
}

impl ConnectionState {
    pub(super) fn new(status: Arc<SharedStatus>) -> Self {
        Self {
            globals: PortalWaylandGlobals::default(),
            live_inhibits: HashMap::new(),
            live_monitors: HashMap::new(),
            monitor_senders: HashMap::new(),
            status,
            manager_appeared: false,
            manager_removed: false,
        }
    }

    pub(super) fn sync_all_desired(
        &mut self,
        desired: &DesiredState,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let Some(manager) = self.globals.bridge_manager.clone() else {
            return false;
        };
        let mut dirty = false;
        for (&id, entry) in &desired.inhibits {
            if !self.live_inhibits.contains_key(&id) {
                dirty |= self.create_inhibit_with(&manager, id, entry, qh);
            }
        }
        for (&id, entry) in &desired.monitors {
            if !self.live_monitors.contains_key(&id) {
                self.create_monitor_with(&manager, id, &entry.event_tx, qh);
                dirty = true;
            }
        }
        dirty
    }

    pub(super) fn create_inhibit(
        &mut self,
        id: u64,
        entry: &DesiredInhibit,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let Some(manager) = self.globals.bridge_manager.clone() else {
            return false;
        };
        self.remove_inhibit(id);
        self.create_inhibit_with(&manager, id, entry, qh)
    }

    fn create_inhibit_with(
        &mut self,
        manager: &KylverPortalBridgeManagerV1,
        id: u64,
        entry: &DesiredInhibit,
        qh: &QueueHandle<Self>,
    ) -> bool {
        const VALID_MASK: u32 = InhibitFlag::Logout as u32
            | InhibitFlag::UserSwitch as u32
            | InhibitFlag::Suspend as u32
            | InhibitFlag::Idle as u32;
        if entry.flags == 0 || (entry.flags & !VALID_MASK) != 0 {
            warn!(
                id,
                flags = entry.flags,
                "skipping invalid portal inhibit flags"
            );
            return false;
        }
        let handle = manager.create_inhibit_handle(
            entry.app_id.clone(),
            entry.reason.clone(),
            entry.flags,
            qh,
            (),
        );
        self.live_inhibits.insert(id, handle);
        true
    }

    pub(super) fn remove_inhibit(&mut self, id: u64) -> bool {
        if let Some(handle) = self.live_inhibits.remove(&id) {
            handle.destroy();
            return true;
        }
        false
    }

    pub(super) fn create_monitor(
        &mut self,
        id: u64,
        event_tx: &mpsc::UnboundedSender<PortalSessionMonitorEvent>,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let Some(manager) = self.globals.bridge_manager.clone() else {
            return false;
        };
        self.remove_monitor(id);
        self.create_monitor_with(&manager, id, event_tx, qh);
        true
    }

    fn create_monitor_with(
        &mut self,
        manager: &KylverPortalBridgeManagerV1,
        id: u64,
        event_tx: &mpsc::UnboundedSender<PortalSessionMonitorEvent>,
        qh: &QueueHandle<Self>,
    ) {
        let monitor = manager.create_session_monitor(qh, id);
        self.live_monitors.insert(id, monitor);
        self.monitor_senders.insert(id, event_tx.clone());
    }

    pub(super) fn query_end_response(&self, id: u64) -> bool {
        if let Some(monitor) = self.live_monitors.get(&id) {
            monitor.query_end_response();
            return true;
        }
        false
    }

    pub(super) fn remove_monitor(&mut self, id: u64) -> bool {
        self.monitor_senders.remove(&id);
        if let Some(monitor) = self.live_monitors.remove(&id) {
            monitor.destroy();
            return true;
        }
        false
    }

    pub(super) fn destroy_live_children(&mut self) {
        for (_, handle) in self.live_inhibits.drain() {
            handle.destroy();
        }
        for (_, monitor) in self.live_monitors.drain() {
            monitor.destroy();
        }
        self.monitor_senders.clear();
    }

    pub(super) fn destroy_all(&mut self) {
        self.destroy_live_children();
        self.globals.destroy_all();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ConnectionState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if state
                    .globals
                    .bind_global(registry, name, &interface, version, qh)
                {
                    state.manager_appeared = true;
                }
                state.status.update_globals(&state.globals.available);
            }
            wl_registry::Event::GlobalRemove { name } => {
                if state.globals.remove_global(name) {
                    state.manager_removed = true;
                }
                state.status.update_globals(&state.globals.available);
            }
            _ => {}
        }
    }
}

impl Dispatch<KylverPortalSessionMonitorV1, u64> for ConnectionState {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalSessionMonitorV1,
        event: kylver_portal_session_monitor_v1::Event,
        monitor_id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(tx) = state.monitor_senders.get(monitor_id) else {
            return;
        };
        match event {
            kylver_portal_session_monitor_v1::Event::StateChanged {
                state: WEnum::Value(next_state),
            } => {
                let _ = tx.send(PortalSessionMonitorEvent::StateChanged {
                    state: next_state as u32,
                });
            }
            kylver_portal_session_monitor_v1::Event::ScreensaverActiveChanged { active } => {
                let _ = tx.send(PortalSessionMonitorEvent::ScreensaverActiveChanged {
                    active: active != 0,
                });
            }
            _ => {}
        }
    }
}

delegate_noop!(ConnectionState: ignore KylverPortalBridgeManagerV1);
delegate_noop!(ConnectionState: ignore KylverPortalInhibitV1);
