// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, HashMap},
    io::Write,
    os::fd::AsFd,
    sync::Arc,
};

use kylver_protocol::wayland::{
    client::{
        kylver_portal_bridge_manager_v1::{
            InhibitFlag, KylverPortalBridgeManagerV1, WallpaperTarget,
        },
        kylver_portal_hotkey_session_v1::{self, KylverPortalHotkeySessionV1},
        kylver_portal_inhibit_v1::KylverPortalInhibitV1,
        kylver_portal_input_capture_v1::{
            self, Axis as CaptureAxis, ButtonState as CaptureButtonState,
            KeyState as CaptureKeyState, KylverPortalInputCaptureV1,
        },
        kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1},
        kylver_portal_wallpaper_request_v1::{self, KylverPortalWallpaperRequestV1},
        zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
        zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
        zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    },
    unpack_u64,
};
use rustix::fs::{MemfdFlags, memfd_create};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    protocol::{
        wl_keyboard::KeymapFormat,
        wl_pointer,
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};

use super::{
    PortalCaptureZone, PortalHotkeyEvent, PortalInputCaptureBridgeError, PortalInputCaptureEvent,
    PortalPointerBarrier, PortalSessionMonitorEvent, PortalWallpaperApplyError, SharedStatus,
    VirtualInputCommand, VirtualPointerAxis, VirtualPointerAxisSource,
};

pub(super) struct DesiredInhibit {
    pub(super) app_id: String,
    pub(super) reason: String,
    pub(super) flags: u32,
}

pub(super) struct DesiredMonitor {
    pub(super) event_tx: mpsc::UnboundedSender<PortalSessionMonitorEvent>,
}

#[derive(Clone)]
pub(super) struct DesiredHotkeyBinding {
    pub(super) description: String,
    pub(super) trigger: String,
}

pub(super) struct DesiredHotkeySession {
    pub(super) app_id: String,
    pub(super) event_tx: mpsc::UnboundedSender<PortalHotkeyEvent>,
    pub(super) bindings: BTreeMap<String, DesiredHotkeyBinding>,
}

pub(super) struct DesiredVirtualInput {
    pub(super) want_pointer: bool,
    pub(super) want_keyboard: bool,
    pub(super) keymap_xkb: Arc<[u8]>,
}

pub(super) struct DesiredInputCaptureSession {
    pub(super) app_id: String,
    pub(super) capabilities: u32,
    pub(super) event_tx: mpsc::UnboundedSender<PortalInputCaptureEvent>,
}

#[derive(Default)]
pub(super) struct DesiredState {
    pub(super) inhibits: BTreeMap<u64, DesiredInhibit>,
    pub(super) monitors: BTreeMap<u64, DesiredMonitor>,
    pub(super) hotkey_sessions: BTreeMap<u64, DesiredHotkeySession>,
    pub(super) virtual_inputs: BTreeMap<u64, DesiredVirtualInput>,
    pub(super) input_captures: BTreeMap<u64, DesiredInputCaptureSession>,
}

#[derive(Default)]
pub(super) struct PortalWaylandGlobals {
    pub(super) bridge_manager: Option<KylverPortalBridgeManagerV1>,
    pub(super) bridge_manager_version: u32,
    bridge_manager_global_name: Option<u32>,
    pub(super) virtual_pointer_manager: Option<ZwlrVirtualPointerManagerV1>,
    virtual_pointer_global_name: Option<u32>,
    pub(super) virtual_keyboard_manager: Option<ZwpVirtualKeyboardManagerV1>,
    virtual_keyboard_global_name: Option<u32>,
    pub(super) seat: Option<WlSeat>,
    seat_global_name: Option<u32>,
    pub(super) available: BTreeMap<String, (u32, u32)>,
}

#[derive(Default)]
pub(super) struct GlobalChanges {
    pub(super) bridge_appeared: bool,
    pub(super) bridge_removed: bool,
    pub(super) virtual_input_appeared: bool,
    pub(super) virtual_pointer_removed: bool,
    pub(super) virtual_keyboard_removed: bool,
}

impl PortalWaylandGlobals {
    fn bind_global(
        &mut self,
        registry: &WlRegistry,
        name: u32,
        interface: &str,
        version: u32,
        qh: &QueueHandle<ConnectionState>,
    ) -> GlobalChanges {
        self.available.insert(interface.to_owned(), (name, version));
        let mut changes = GlobalChanges::default();
        match interface {
            "kylver_portal_bridge_manager_v1" if self.bridge_manager.is_none() => {
                let bound_version = version.min(4);
                self.bridge_manager = Some(registry.bind(name, bound_version, qh, ()));
                self.bridge_manager_version = bound_version;
                self.bridge_manager_global_name = Some(name);
                debug!(
                    global_name = name,
                    version = bound_version,
                    "bound kylver_portal_bridge_manager_v1 on shared portal Wayland connection"
                );
                changes.bridge_appeared = true;
            }
            "zwlr_virtual_pointer_manager_v1" if self.virtual_pointer_manager.is_none() => {
                let bound_version = version.min(2);
                self.virtual_pointer_manager = Some(registry.bind(name, bound_version, qh, ()));
                self.virtual_pointer_global_name = Some(name);
                changes.virtual_input_appeared = true;
            }
            "zwp_virtual_keyboard_manager_v1" if self.virtual_keyboard_manager.is_none() => {
                self.virtual_keyboard_manager = Some(registry.bind(name, 1, qh, ()));
                self.virtual_keyboard_global_name = Some(name);
                changes.virtual_input_appeared = true;
            }
            "wl_seat" if self.seat.is_none() => {
                self.seat = Some(registry.bind(name, version.min(8), qh, ()));
                self.seat_global_name = Some(name);
                changes.virtual_input_appeared = true;
            }
            _ => {}
        }
        changes
    }

    fn remove_global(&mut self, name: u32) -> GlobalChanges {
        self.available
            .retain(|_, (global_name, _)| *global_name != name);
        let mut changes = GlobalChanges::default();
        if self.bridge_manager_global_name == Some(name) {
            if let Some(manager) = self.bridge_manager.take() {
                manager.destroy();
            }
            self.bridge_manager_version = 0;
            self.bridge_manager_global_name = None;
            changes.bridge_removed = true;
        }
        if self.virtual_pointer_global_name == Some(name) {
            if let Some(mgr) = self.virtual_pointer_manager.take() {
                mgr.destroy();
            }
            self.virtual_pointer_global_name = None;
            changes.virtual_pointer_removed = true;
        }
        if self.virtual_keyboard_global_name == Some(name) {
            let _ = self.virtual_keyboard_manager.take();
            self.virtual_keyboard_global_name = None;
            changes.virtual_keyboard_removed = true;
        }
        if self.seat_global_name == Some(name) {
            let _ = self.seat.take();
            self.seat_global_name = None;
            changes.virtual_pointer_removed = true;
            changes.virtual_keyboard_removed = true;
        }
        changes
    }

    fn destroy_all(&mut self) {
        if let Some(manager) = self.bridge_manager.take() {
            manager.destroy();
        }
        if let Some(mgr) = self.virtual_pointer_manager.take() {
            mgr.destroy();
        }
        let _ = self.virtual_keyboard_manager.take();
        let _ = self.seat.take();
        self.bridge_manager_version = 0;
        self.bridge_manager_global_name = None;
        self.virtual_pointer_global_name = None;
        self.virtual_keyboard_global_name = None;
        self.seat_global_name = None;
        self.available.clear();
    }
}

pub(super) struct LiveWallpaperRequest {
    proxy: KylverPortalWallpaperRequestV1,
    reply_tx: oneshot::Sender<Result<(), PortalWallpaperApplyError>>,
}

pub(super) struct LiveVirtualInput {
    pointer: Option<ZwlrVirtualPointerV1>,
    keyboard: Option<ZwpVirtualKeyboardV1>,
}

type PendingBarrierCommit = (
    Vec<u32>,
    oneshot::Sender<Result<Vec<u32>, PortalInputCaptureBridgeError>>,
);

pub(super) struct LiveInputCapture {
    proxy: KylverPortalInputCaptureV1,
    event_tx: mpsc::UnboundedSender<PortalInputCaptureEvent>,
    pending_zones: Vec<PortalCaptureZone>,
    pending_zone_set: u32,
    pending_commits: HashMap<u32, PendingBarrierCommit>,
}

pub(super) struct ConnectionState {
    pub(super) globals: PortalWaylandGlobals,
    pub(super) live_inhibits: HashMap<u64, KylverPortalInhibitV1>,
    pub(super) live_monitors: HashMap<u64, KylverPortalSessionMonitorV1>,
    pub(super) monitor_senders: HashMap<u64, mpsc::UnboundedSender<PortalSessionMonitorEvent>>,
    pub(super) live_wallpapers: HashMap<u64, LiveWallpaperRequest>,
    pub(super) live_hotkey_sessions: HashMap<u64, KylverPortalHotkeySessionV1>,
    pub(super) hotkey_senders: HashMap<u64, mpsc::UnboundedSender<PortalHotkeyEvent>>,
    pub(super) live_virtual_inputs: HashMap<u64, LiveVirtualInput>,
    pub(super) live_input_captures: HashMap<u64, LiveInputCapture>,
    pub(super) status: Arc<SharedStatus>,
    pub(super) manager_appeared: bool,
    pub(super) manager_removed: bool,
    pub(super) virtual_input_appeared: bool,
    pub(super) virtual_pointer_removed: bool,
    pub(super) virtual_keyboard_removed: bool,
}

impl ConnectionState {
    pub(super) fn new(status: Arc<SharedStatus>) -> Self {
        Self {
            globals: PortalWaylandGlobals::default(),
            live_inhibits: HashMap::new(),
            live_monitors: HashMap::new(),
            monitor_senders: HashMap::new(),
            live_wallpapers: HashMap::new(),
            live_hotkey_sessions: HashMap::new(),
            hotkey_senders: HashMap::new(),
            live_virtual_inputs: HashMap::new(),
            live_input_captures: HashMap::new(),
            status,
            manager_appeared: false,
            manager_removed: false,
            virtual_input_appeared: false,
            virtual_pointer_removed: false,
            virtual_keyboard_removed: false,
        }
    }

    pub(super) fn sync_all_desired(
        &mut self,
        desired: &DesiredState,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let mut dirty = self.sync_virtual_inputs(desired, qh);
        let Some(manager) = self.globals.bridge_manager.clone() else {
            return dirty;
        };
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
        if self.globals.bridge_manager_version >= 3 {
            for (&id, entry) in &desired.hotkey_sessions {
                if !self.live_hotkey_sessions.contains_key(&id) {
                    self.create_hotkey_session_with(&manager, id, entry, qh);
                    dirty = true;
                }
            }
        }
        if self.globals.bridge_manager_version >= 4 {
            // Re-create handles to re-sync zones, intentionally never re-enabling capture.
            for (&id, entry) in &desired.input_captures {
                if !self.live_input_captures.contains_key(&id) {
                    self.create_input_capture_with(&manager, id, entry, qh);
                    dirty = true;
                }
            }
        }
        dirty
    }

    pub(super) fn sync_virtual_inputs(
        &mut self,
        desired: &DesiredState,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let mut dirty = false;
        for (&id, entry) in &desired.virtual_inputs {
            dirty |= self.ensure_virtual_input_devices(id, entry, qh);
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

    pub(super) fn create_wallpaper_request(
        &mut self,
        id: u64,
        app_id: String,
        path: String,
        target: u32,
        reply_tx: oneshot::Sender<Result<(), PortalWallpaperApplyError>>,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let Some(manager) = self.globals.bridge_manager.clone() else {
            let _ = reply_tx.send(Err(PortalWallpaperApplyError::Unavailable(
                "kylver_portal_bridge_manager_v1 global is not available".to_owned(),
            )));
            return false;
        };
        if self.globals.bridge_manager_version < 2 {
            let _ = reply_tx.send(Err(PortalWallpaperApplyError::Unavailable(
                "compositor portal bridge does not support set_wallpaper (requires v2)".to_owned(),
            )));
            return false;
        }
        let wire_target = match target {
            1 => WallpaperTarget::Background,
            2 => WallpaperTarget::Lockscreen,
            3 => WallpaperTarget::Both,
            _ => {
                let _ = reply_tx.send(Err(PortalWallpaperApplyError::Rejected {
                    code: 0,
                    message: format!("invalid wallpaper target {target}"),
                }));
                return false;
            }
        };
        let proxy = manager.set_wallpaper(app_id, path, wire_target, qh, id);
        self.live_wallpapers
            .insert(id, LiveWallpaperRequest { proxy, reply_tx });
        true
    }

    pub(super) fn cancel_wallpaper_request(&mut self, id: u64) -> bool {
        if let Some(entry) = self.live_wallpapers.remove(&id) {
            entry.proxy.destroy();
            let _ = entry
                .reply_tx
                .send(Err(PortalWallpaperApplyError::Cancelled));
            return true;
        }
        false
    }

    pub(super) fn create_hotkey_session(
        &mut self,
        id: u64,
        entry: &DesiredHotkeySession,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let Some(manager) = self.globals.bridge_manager.clone() else {
            return false;
        };
        if self.globals.bridge_manager_version < 3 {
            warn!(
                id,
                version = self.globals.bridge_manager_version,
                "compositor portal bridge does not support create_hotkey_session (requires v3)"
            );
            return false;
        }
        self.remove_hotkey_session(id);
        self.create_hotkey_session_with(&manager, id, entry, qh);
        true
    }

    fn create_hotkey_session_with(
        &mut self,
        manager: &KylverPortalBridgeManagerV1,
        id: u64,
        entry: &DesiredHotkeySession,
        qh: &QueueHandle<Self>,
    ) {
        let proxy = manager.create_hotkey_session(entry.app_id.clone(), qh, id);
        for (shortcut_id, binding) in &entry.bindings {
            proxy.bind_shortcut(
                shortcut_id.clone(),
                binding.description.clone(),
                binding.trigger.clone(),
            );
        }
        self.live_hotkey_sessions.insert(id, proxy);
        self.hotkey_senders.insert(id, entry.event_tx.clone());
    }

    pub(super) fn bind_hotkey(
        &self,
        session_id: u64,
        shortcut_id: String,
        description: String,
        trigger: String,
    ) -> bool {
        let Some(proxy) = self.live_hotkey_sessions.get(&session_id) else {
            return false;
        };
        proxy.bind_shortcut(shortcut_id, description, trigger);
        true
    }

    pub(super) fn unbind_hotkey(&self, session_id: u64, shortcut_id: String) -> bool {
        let Some(proxy) = self.live_hotkey_sessions.get(&session_id) else {
            return false;
        };
        proxy.unbind_shortcut(shortcut_id);
        true
    }

    pub(super) fn clear_hotkeys(&self, session_id: u64) -> bool {
        let Some(proxy) = self.live_hotkey_sessions.get(&session_id) else {
            return false;
        };
        proxy.clear_shortcuts();
        true
    }

    pub(super) fn remove_hotkey_session(&mut self, id: u64) -> bool {
        self.hotkey_senders.remove(&id);
        if let Some(proxy) = self.live_hotkey_sessions.remove(&id) {
            proxy.destroy();
            return true;
        }
        false
    }

    pub(super) fn create_input_capture_session(
        &mut self,
        id: u64,
        entry: &DesiredInputCaptureSession,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let Some(manager) = self.globals.bridge_manager.clone() else {
            return false;
        };
        if self.globals.bridge_manager_version < 4 {
            warn!(
                id,
                version = self.globals.bridge_manager_version,
                "compositor portal bridge does not support create_input_capture_session (requires v4)"
            );
            return false;
        }
        self.remove_input_capture_session(id);
        self.create_input_capture_with(&manager, id, entry, qh);
        true
    }

    fn create_input_capture_with(
        &mut self,
        manager: &KylverPortalBridgeManagerV1,
        id: u64,
        entry: &DesiredInputCaptureSession,
        qh: &QueueHandle<Self>,
    ) {
        let proxy =
            manager.create_input_capture_session(entry.app_id.clone(), entry.capabilities, qh, id);
        self.live_input_captures.insert(
            id,
            LiveInputCapture {
                proxy,
                event_tx: entry.event_tx.clone(),
                pending_zones: Vec::new(),
                pending_zone_set: 0,
                pending_commits: HashMap::new(),
            },
        );
    }

    pub(super) fn commit_input_capture_barriers(
        &mut self,
        session_id: u64,
        commit_id: u32,
        zone_set: u32,
        barriers: Vec<PortalPointerBarrier>,
        reply_tx: oneshot::Sender<Result<Vec<u32>, PortalInputCaptureBridgeError>>,
    ) -> bool {
        let Some(live) = self.live_input_captures.get_mut(&session_id) else {
            let _ = reply_tx.send(Err(PortalInputCaptureBridgeError::Unavailable(
                "input capture bridge session is not connected".to_owned(),
            )));
            return false;
        };
        live.proxy.clear_pending_barriers();
        for b in &barriers {
            live.proxy.add_barrier(b.id, b.x1, b.y1, b.x2, b.y2);
        }
        live.proxy.commit_barriers(zone_set, commit_id);
        live.pending_commits
            .insert(commit_id, (Vec::new(), reply_tx));
        true
    }

    pub(super) fn enable_input_capture(&self, id: u64) -> bool {
        let Some(live) = self.live_input_captures.get(&id) else {
            return false;
        };
        live.proxy.enable();
        true
    }

    pub(super) fn disable_input_capture(&self, id: u64) -> bool {
        let Some(live) = self.live_input_captures.get(&id) else {
            return false;
        };
        live.proxy.disable();
        true
    }

    pub(super) fn release_input_capture(
        &self,
        id: u64,
        activation_id: u32,
        cursor_pos: Option<(f64, f64)>,
    ) -> bool {
        let Some(live) = self.live_input_captures.get(&id) else {
            return false;
        };
        let (has_pos, x, y) = match cursor_pos {
            Some((cx, cy)) if cx.is_finite() && cy.is_finite() => (1, cx, cy),
            _ => (0, 0.0, 0.0),
        };
        live.proxy.release(activation_id, has_pos, x, y);
        true
    }

    pub(super) fn remove_input_capture_session(&mut self, id: u64) -> bool {
        if let Some(mut live) = self.live_input_captures.remove(&id) {
            for (_, (_, reply_tx)) in live.pending_commits.drain() {
                let _ = reply_tx.send(Err(PortalInputCaptureBridgeError::Unavailable(
                    "input capture session closed".to_owned(),
                )));
            }
            live.proxy.destroy();
            return true;
        }
        false
    }

    pub(super) fn ensure_virtual_input_devices(
        &mut self,
        id: u64,
        entry: &DesiredVirtualInput,
        qh: &QueueHandle<Self>,
    ) -> bool {
        let mut dirty = false;
        let vp_mgr = self.globals.virtual_pointer_manager.clone();
        let vk_mgr = self.globals.virtual_keyboard_manager.clone();
        let seat = self.globals.seat.clone();
        let live = self
            .live_virtual_inputs
            .entry(id)
            .or_insert(LiveVirtualInput {
                pointer: None,
                keyboard: None,
            });
        if entry.want_pointer
            && live.pointer.is_none()
            && let Some(mgr) = vp_mgr
        {
            live.pointer = Some(mgr.create_virtual_pointer(seat.as_ref(), qh, ()));
            dirty = true;
        }
        if entry.want_keyboard
            && live.keyboard.is_none()
            && !entry.keymap_xkb.is_empty()
            && let (Some(mgr), Some(wl_seat)) = (vk_mgr, seat)
        {
            let vk = mgr.create_virtual_keyboard(&wl_seat, qh, ());
            if upload_virtual_keymap(&vk, &entry.keymap_xkb) {
                live.keyboard = Some(vk);
                dirty = true;
            } else {
                vk.destroy();
            }
        }
        dirty
    }

    pub(super) fn send_virtual_input(&self, id: u64, commands: &[VirtualInputCommand]) -> bool {
        let Some(live) = self.live_virtual_inputs.get(&id) else {
            return false;
        };
        let mut dirty = false;
        for cmd in commands {
            dirty |= apply_virtual_input_command(live, cmd);
        }
        dirty
    }

    pub(super) fn remove_virtual_input_session(&mut self, id: u64) -> bool {
        let Some(live) = self.live_virtual_inputs.remove(&id) else {
            return false;
        };
        let mut dirty = false;
        if let Some(vp) = live.pointer {
            vp.destroy();
            dirty = true;
        }
        if let Some(vk) = live.keyboard {
            vk.destroy();
            dirty = true;
        }
        dirty
    }

    pub(super) fn destroy_live_virtual_pointers(&mut self) {
        for live in self.live_virtual_inputs.values_mut() {
            if let Some(vp) = live.pointer.take() {
                vp.destroy();
            }
        }
    }

    pub(super) fn destroy_live_virtual_keyboards(&mut self) {
        for live in self.live_virtual_inputs.values_mut() {
            if let Some(vk) = live.keyboard.take() {
                vk.destroy();
            }
        }
    }

    pub(super) fn destroy_live_children(&mut self) {
        for (_, handle) in self.live_inhibits.drain() {
            handle.destroy();
        }
        for (_, monitor) in self.live_monitors.drain() {
            monitor.destroy();
        }
        for (_, session) in self.live_hotkey_sessions.drain() {
            session.destroy();
        }
        for (_, entry) in self.live_wallpapers.drain() {
            entry.proxy.destroy();
            let _ = entry
                .reply_tx
                .send(Err(PortalWallpaperApplyError::Unavailable(
                    "compositor portal bridge disconnected before wallpaper request finished"
                        .to_owned(),
                )));
        }
        for (_, mut live) in self.live_input_captures.drain() {
            for (_, (_, reply_tx)) in live.pending_commits.drain() {
                let _ = reply_tx.send(Err(PortalInputCaptureBridgeError::Unavailable(
                    "compositor portal bridge disconnected".to_owned(),
                )));
            }
            let _ = live.event_tx.send(PortalInputCaptureEvent::Disabled);
            live.proxy.destroy();
        }
        self.monitor_senders.clear();
        self.hotkey_senders.clear();
    }

    pub(super) fn destroy_all(&mut self) {
        self.destroy_live_children();
        self.destroy_live_virtual_pointers();
        self.destroy_live_virtual_keyboards();
        self.live_virtual_inputs.clear();
        self.globals.destroy_all();
    }
}

fn upload_virtual_keymap(vk: &ZwpVirtualKeyboardV1, keymap_bytes: &[u8]) -> bool {
    let Ok(fd) = memfd_create(c"kylver-portal-vk", MemfdFlags::CLOEXEC) else {
        return false;
    };
    let mut file = std::fs::File::from(fd);
    let needs_nul = keymap_bytes.last() != Some(&0);
    let total_len = keymap_bytes.len().saturating_add(usize::from(needs_nul));
    let Ok(size) = u32::try_from(total_len) else {
        return false;
    };
    if file.write_all(keymap_bytes).is_err() {
        return false;
    }
    if needs_nul && file.write_all(&[0]).is_err() {
        return false;
    }
    vk.keymap(KeymapFormat::XkbV1 as u32, file.as_fd(), size);
    true
}

const fn map_axis(axis: VirtualPointerAxis) -> wl_pointer::Axis {
    match axis {
        VirtualPointerAxis::Vertical => wl_pointer::Axis::VerticalScroll,
        VirtualPointerAxis::Horizontal => wl_pointer::Axis::HorizontalScroll,
    }
}

const fn map_axis_source(source: VirtualPointerAxisSource) -> wl_pointer::AxisSource {
    match source {
        VirtualPointerAxisSource::Wheel => wl_pointer::AxisSource::Wheel,
        VirtualPointerAxisSource::Finger => wl_pointer::AxisSource::Finger,
        VirtualPointerAxisSource::Continuous => wl_pointer::AxisSource::Continuous,
        VirtualPointerAxisSource::WheelTilt => wl_pointer::AxisSource::WheelTilt,
    }
}

fn apply_virtual_input_command(live: &LiveVirtualInput, cmd: &VirtualInputCommand) -> bool {
    match cmd {
        VirtualInputCommand::PointerMotion { time_ms, dx, dy } => {
            let Some(vp) = live.pointer.as_ref() else {
                return false;
            };
            vp.motion(*time_ms, *dx, *dy);
            true
        }
        VirtualInputCommand::PointerMotionAbsolute {
            time_ms,
            x,
            y,
            x_extent,
            y_extent,
        } => {
            let Some(vp) = live.pointer.as_ref() else {
                return false;
            };
            vp.motion_absolute(*time_ms, *x, *y, *x_extent, *y_extent);
            true
        }
        VirtualInputCommand::PointerButton {
            time_ms,
            button,
            pressed,
        } => {
            let Some(vp) = live.pointer.as_ref() else {
                return false;
            };
            let state = if *pressed {
                wl_pointer::ButtonState::Pressed
            } else {
                wl_pointer::ButtonState::Released
            };
            vp.button(*time_ms, *button, state);
            true
        }
        VirtualInputCommand::PointerAxis {
            time_ms,
            axis,
            value,
        } => {
            let Some(vp) = live.pointer.as_ref() else {
                return false;
            };
            vp.axis(*time_ms, map_axis(*axis), *value);
            true
        }
        VirtualInputCommand::PointerAxisSource { source } => {
            let Some(vp) = live.pointer.as_ref() else {
                return false;
            };
            vp.axis_source(map_axis_source(*source));
            true
        }
        VirtualInputCommand::PointerAxisStop { time_ms, axis } => {
            let Some(vp) = live.pointer.as_ref() else {
                return false;
            };
            vp.axis_stop(*time_ms, map_axis(*axis));
            true
        }
        VirtualInputCommand::PointerAxisDiscrete {
            time_ms,
            axis,
            value,
            discrete,
        } => {
            let Some(vp) = live.pointer.as_ref() else {
                return false;
            };
            vp.axis_discrete(*time_ms, map_axis(*axis), *value, *discrete);
            true
        }
        VirtualInputCommand::PointerFrame => {
            let Some(vp) = live.pointer.as_ref() else {
                return false;
            };
            vp.frame();
            true
        }
        VirtualInputCommand::KeyboardKey {
            time_ms,
            evdev_keycode,
            pressed,
        } => {
            let Some(vk) = live.keyboard.as_ref() else {
                return false;
            };
            vk.key(*time_ms, *evdev_keycode, u32::from(*pressed));
            true
        }
        VirtualInputCommand::KeyboardModifiers {
            depressed,
            latched,
            locked,
            group,
        } => {
            let Some(vk) = live.keyboard.as_ref() else {
                return false;
            };
            vk.modifiers(*depressed, *latched, *locked, *group);
            true
        }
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
                let changes = state
                    .globals
                    .bind_global(registry, name, &interface, version, qh);
                if changes.bridge_appeared {
                    state.manager_appeared = true;
                }
                if changes.virtual_input_appeared {
                    state.virtual_input_appeared = true;
                }
                state.status.update_globals(&state.globals.available);
            }
            wl_registry::Event::GlobalRemove { name } => {
                let changes = state.globals.remove_global(name);
                if changes.bridge_removed {
                    state.manager_appeared = false;
                    state.manager_removed = true;
                }
                if changes.virtual_pointer_removed {
                    state.virtual_pointer_removed = true;
                }
                if changes.virtual_keyboard_removed {
                    state.virtual_keyboard_removed = true;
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

impl Dispatch<KylverPortalWallpaperRequestV1, u64> for ConnectionState {
    fn event(
        state: &mut Self,
        proxy: &KylverPortalWallpaperRequestV1,
        event: kylver_portal_wallpaper_request_v1::Event,
        request_id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(entry) = state.live_wallpapers.remove(request_id) else {
            proxy.destroy();
            return;
        };
        match event {
            kylver_portal_wallpaper_request_v1::Event::Done => {
                let _ = entry.reply_tx.send(Ok(()));
            }
            kylver_portal_wallpaper_request_v1::Event::Failed { code, message } => {
                let raw_code = match code {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                let _ = entry
                    .reply_tx
                    .send(Err(PortalWallpaperApplyError::Rejected {
                        code: raw_code,
                        message,
                    }));
            }
            _ => {
                let _ = entry
                    .reply_tx
                    .send(Err(PortalWallpaperApplyError::Unavailable(
                        "unexpected wallpaper request event".to_owned(),
                    )));
            }
        }
        entry.proxy.destroy();
    }
}

impl Dispatch<KylverPortalHotkeySessionV1, u64> for ConnectionState {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalHotkeySessionV1,
        event: kylver_portal_hotkey_session_v1::Event,
        session_id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(tx) = state.hotkey_senders.get(session_id) else {
            return;
        };
        let mapped = match event {
            kylver_portal_hotkey_session_v1::Event::Bound {
                shortcut_id,
                trigger,
            } => PortalHotkeyEvent::Bound {
                shortcut_id,
                trigger,
            },
            kylver_portal_hotkey_session_v1::Event::BindFailed {
                shortcut_id,
                reason,
                message,
            } => {
                let raw_reason = match reason {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                PortalHotkeyEvent::BindFailed {
                    shortcut_id,
                    reason: raw_reason,
                    message,
                }
            }
            kylver_portal_hotkey_session_v1::Event::Activated {
                shortcut_id,
                timestamp_lo,
                timestamp_hi,
                activation_token,
            } => PortalHotkeyEvent::Activated {
                shortcut_id,
                timestamp_ms: unpack_u64(timestamp_lo, timestamp_hi),
                activation_token,
            },
            kylver_portal_hotkey_session_v1::Event::Deactivated {
                shortcut_id,
                timestamp_lo,
                timestamp_hi,
            } => PortalHotkeyEvent::Deactivated {
                shortcut_id,
                timestamp_ms: unpack_u64(timestamp_lo, timestamp_hi),
            },
            kylver_portal_hotkey_session_v1::Event::Revoked {
                shortcut_id,
                reason,
                message,
            } => {
                let raw_reason = match reason {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                PortalHotkeyEvent::Revoked {
                    shortcut_id,
                    reason: raw_reason,
                    message,
                }
            }
            _ => return,
        };
        let _ = tx.send(mapped);
    }
}

impl Dispatch<KylverPortalInputCaptureV1, u64> for ConnectionState {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalInputCaptureV1,
        event: kylver_portal_input_capture_v1::Event,
        session_id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(live) = state.live_input_captures.get_mut(session_id) else {
            return;
        };
        match event {
            kylver_portal_input_capture_v1::Event::Zone {
                zone_set,
                x,
                y,
                width,
                height,
            } => {
                if live.pending_zone_set != zone_set {
                    live.pending_zones.clear();
                    live.pending_zone_set = zone_set;
                }
                live.pending_zones.push(PortalCaptureZone {
                    x,
                    y,
                    width,
                    height,
                });
            }
            kylver_portal_input_capture_v1::Event::ZonesChanged { zone_set } => {
                let zones = if live.pending_zone_set == zone_set {
                    std::mem::take(&mut live.pending_zones)
                } else {
                    live.pending_zones.clear();
                    Vec::new()
                };
                live.pending_zone_set = 0;
                let _ = live
                    .event_tx
                    .send(PortalInputCaptureEvent::ZonesChanged { zone_set, zones });
            }
            kylver_portal_input_capture_v1::Event::BarrierFailed {
                commit_id,
                barrier_id,
            } => {
                if let Some((failed, _)) = live.pending_commits.get_mut(&commit_id) {
                    failed.push(barrier_id);
                }
            }
            kylver_portal_input_capture_v1::Event::BarriersCommitted { commit_id } => {
                if let Some((failed, reply_tx)) = live.pending_commits.remove(&commit_id) {
                    let _ = reply_tx.send(Ok(failed));
                }
            }
            other => forward_input_capture_event(&live.event_tx, other),
        }
    }
}

fn map_capture_axis(axis: WEnum<CaptureAxis>) -> Option<VirtualPointerAxis> {
    match axis {
        WEnum::Value(CaptureAxis::Vertical) => Some(VirtualPointerAxis::Vertical),
        WEnum::Value(CaptureAxis::Horizontal) => Some(VirtualPointerAxis::Horizontal),
        _ => None,
    }
}

fn forward_input_capture_event(
    tx: &mpsc::UnboundedSender<PortalInputCaptureEvent>,
    event: kylver_portal_input_capture_v1::Event,
) {
    let mapped = match event {
        kylver_portal_input_capture_v1::Event::Activated {
            activation_id,
            barrier_id,
            x,
            y,
        } => PortalInputCaptureEvent::Activated {
            activation_id,
            barrier_id,
            x,
            y,
        },
        kylver_portal_input_capture_v1::Event::Deactivated { activation_id } => {
            PortalInputCaptureEvent::Deactivated { activation_id }
        }
        kylver_portal_input_capture_v1::Event::Disabled => PortalInputCaptureEvent::Disabled,
        kylver_portal_input_capture_v1::Event::PointerMotion { time_ms, dx, dy } => {
            PortalInputCaptureEvent::PointerMotion { time_ms, dx, dy }
        }
        kylver_portal_input_capture_v1::Event::PointerButton {
            time_ms,
            button,
            state,
        } => {
            let pressed = matches!(state, WEnum::Value(CaptureButtonState::Pressed));
            PortalInputCaptureEvent::PointerButton {
                time_ms,
                button,
                pressed,
            }
        }
        kylver_portal_input_capture_v1::Event::PointerAxis {
            time_ms,
            axis,
            value,
        } => {
            let Some(axis) = map_capture_axis(axis) else {
                return;
            };
            PortalInputCaptureEvent::PointerAxis {
                time_ms,
                axis,
                value,
            }
        }
        kylver_portal_input_capture_v1::Event::PointerAxisDiscrete {
            time_ms,
            axis,
            value120,
        } => {
            let Some(axis) = map_capture_axis(axis) else {
                return;
            };
            PortalInputCaptureEvent::PointerAxisDiscrete {
                time_ms,
                axis,
                value120,
            }
        }
        kylver_portal_input_capture_v1::Event::PointerFrame => {
            PortalInputCaptureEvent::PointerFrame
        }
        kylver_portal_input_capture_v1::Event::KeyboardKey {
            time_ms,
            key,
            state,
        } => {
            let pressed = matches!(state, WEnum::Value(CaptureKeyState::Pressed));
            PortalInputCaptureEvent::KeyboardKey {
                time_ms,
                evdev_key: key,
                pressed,
            }
        }
        kylver_portal_input_capture_v1::Event::KeyboardModifiers {
            depressed,
            latched,
            locked,
            group,
        } => PortalInputCaptureEvent::KeyboardModifiers {
            depressed,
            latched,
            locked,
            group,
        },
        _ => return,
    };
    let _ = tx.send(mapped);
}

delegate_noop!(ConnectionState: ignore KylverPortalBridgeManagerV1);
delegate_noop!(ConnectionState: ignore KylverPortalInhibitV1);
delegate_noop!(ConnectionState: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(ConnectionState: ignore ZwlrVirtualPointerV1);
delegate_noop!(ConnectionState: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(ConnectionState: ignore ZwpVirtualKeyboardV1);
delegate_noop!(ConnectionState: ignore WlSeat);
