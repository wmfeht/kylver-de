// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeSet,
    os::unix::net::UnixListener,
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::Size;
use kylver_protocol::wayland::client::{
    kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
    kylver_portal_inhibit_v1::KylverPortalInhibitV1,
    kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1, SessionState},
};
use smithay::reexports::wayland_server::Display;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_compositor::WlCompositor, wl_registry, wl_seat::WlSeat, wl_surface::WlSurface},
};
use wayland_protocols::{
    ext::idle_notify::v1::client::{
        ext_idle_notification_v1::{self, ExtIdleNotificationV1},
        ext_idle_notifier_v1::ExtIdleNotifierV1,
    },
    wp::{
        idle_inhibit::zv1::client::{
            zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
            zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
        },
        security_context::v1::client::{
            wp_security_context_manager_v1::WpSecurityContextManagerV1,
            wp_security_context_v1::WpSecurityContextV1,
        },
    },
};

use crate::wayland_util::init_headless_compositor;

#[derive(Default)]
pub struct BridgeClientState {
    pub globals: BTreeSet<String>,
    pub manager: Option<KylverPortalBridgeManagerV1>,
    pub compositor: Option<WlCompositor>,
    pub seat: Option<WlSeat>,
    pub idle_notifier: Option<ExtIdleNotifierV1>,
    pub idle_inhibit_mgr: Option<ZwpIdleInhibitManagerV1>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
    pub session_states: Vec<SessionState>,
    pub screensaver_states: Vec<bool>,
    pub respect_is_idle: bool,
    pub raw_is_idle: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for BridgeClientState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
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
            state.globals.insert(interface.clone());
            match interface.as_str() {
                "kylver_portal_bridge_manager_v1" if state.manager.is_none() => {
                    state.manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "ext_idle_notifier_v1" if state.idle_notifier.is_none() => {
                    state.idle_notifier = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "zwp_idle_inhibit_manager_v1" if state.idle_inhibit_mgr.is_none() => {
                    state.idle_inhibit_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wp_security_context_manager_v1" if state.sec_ctx_mgr.is_none() => {
                    state.sec_ctx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<KylverPortalSessionMonitorV1, ()> for BridgeClientState {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalSessionMonitorV1,
        event: kylver_portal_session_monitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_portal_session_monitor_v1::Event::StateChanged {
                state: WEnum::Value(next),
            } => state.session_states.push(next),
            kylver_portal_session_monitor_v1::Event::ScreensaverActiveChanged { active } => {
                state.screensaver_states.push(active != 0);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtIdleNotificationV1, bool> for BridgeClientState {
    fn event(
        state: &mut Self,
        _proxy: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        respects_inhibitors: &bool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let target = if *respects_inhibitors {
            &mut state.respect_is_idle
        } else {
            &mut state.raw_is_idle
        };
        match event {
            ext_idle_notification_v1::Event::Idled => *target = true,
            ext_idle_notification_v1::Event::Resumed => *target = false,
            _ => {}
        }
    }
}

delegate_noop!(BridgeClientState: ignore KylverPortalBridgeManagerV1);
delegate_noop!(BridgeClientState: ignore KylverPortalInhibitV1);
delegate_noop!(BridgeClientState: ignore WlCompositor);
delegate_noop!(BridgeClientState: ignore WlSurface);
delegate_noop!(BridgeClientState: ignore WlSeat);
delegate_noop!(BridgeClientState: ignore ExtIdleNotifierV1);
delegate_noop!(BridgeClientState: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(BridgeClientState: ignore ZwpIdleInhibitorV1);
delegate_noop!(BridgeClientState: ignore WpSecurityContextManagerV1);
delegate_noop!(BridgeClientState: ignore WpSecurityContextV1);

#[derive(Default)]
pub struct RegistryOnlyClient {
    pub globals: BTreeSet<String>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for RegistryOnlyClient {
    fn event(
        state: &mut Self,
        _registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { interface, .. } = event {
            state.globals.insert(interface);
        }
    }
}

pub struct BridgePeer {
    pub conn: Connection,
    pub queue: EventQueue<BridgeClientState>,
    pub qh: QueueHandle<BridgeClientState>,
    pub state: BridgeClientState,
    _registry: wl_registry::WlRegistry,
}

impl BridgePeer {
    pub fn connect(server: &mut CompositorServer) -> Result<Self, String> {
        let conn =
            crate::wayland_util::connect_pair(&mut server.display, ClientState::trusted_portal())?;
        let mut queue: EventQueue<BridgeClientState> = conn.new_event_queue();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = BridgeClientState::default();
        let _ = conn.flush();
        for _ in 0..6 {
            server.pump_once()?;
            let _ = queue.dispatch_pending(&mut state);
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(&mut state);
        }
        Ok(Self {
            conn,
            queue,
            qh,
            state,
            _registry: registry,
        })
    }

    pub fn pump(&mut self, server: &mut CompositorServer) -> Result<(), String> {
        for _ in 0..4 {
            let _ = self.conn.flush();
            server.pump_once()?;
            let _ = self.queue.dispatch_pending(&mut self.state);
            if let Some(guard) = self.queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.state);
        }
        Ok(())
    }

    pub fn manager(&self) -> Result<KylverPortalBridgeManagerV1, String> {
        self.state
            .manager
            .clone()
            .ok_or_else(|| "kylver_portal_bridge_manager_v1 not advertised".to_owned())
    }
}

pub struct CompositorServer {
    pub display: Display<KylverState>,
    pub state: KylverState,
    pub _tmp: TempDir,
    listener: UnixListener,
    pub socket_path: std::path::PathBuf,
}

impl CompositorServer {
    pub fn start(socket_path: std::path::PathBuf, label: &str) -> Result<Self, String> {
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)
            .map_err(|e| format!("bind {} failed: {e}", socket_path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking failed: {e}"))?;
        let (display, state, tmp) = init_headless_compositor(label, Size::new(1280, 720))
            .map_err(|e| format!("init_headless_compositor failed: {e:?}"))?;
        Ok(Self {
            display,
            state,
            _tmp: tmp,
            listener,
            socket_path,
        })
    }

    pub fn pump_once(&mut self) -> Result<(), String> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    self.display
                        .handle()
                        .insert_client(stream, Arc::new(ClientState::trusted_portal()))
                        .map_err(|e| format!("insert_client failed: {e}"))?;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) => return Err(format!("accept failed: {err}")),
            }
        }
        self.display
            .dispatch_clients(&mut self.state)
            .map_err(|e| format!("dispatch_clients failed: {e}"))?;
        self.display
            .flush_clients()
            .map_err(|e| format!("flush_clients failed: {e}"))?;
        Ok(())
    }

    pub fn pump_until(
        &mut self,
        timeout: Duration,
        mut pred: impl FnMut(&Self) -> bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_once()?;
            if pred(self) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("timed out pumping compositor server".to_owned());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn pump_ms(&mut self, dur: Duration) -> Result<(), String> {
        let deadline = Instant::now() + dur;
        while Instant::now() < deadline {
            self.pump_once()?;
            std::thread::sleep(Duration::from_millis(2));
        }
        self.pump_once()
    }
}

impl Drop for CompositorServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
