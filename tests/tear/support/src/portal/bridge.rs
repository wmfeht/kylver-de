// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use kylver_compositor::state::ClientState;
use kylver_protocol::wayland::client::{
    kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
    kylver_portal_inhibit_v1::KylverPortalInhibitV1,
    kylver_portal_session_monitor_v1::{self, KylverPortalSessionMonitorV1, SessionState},
    kylver_portal_wallpaper_request_v1::{self, KylverPortalWallpaperRequestV1},
};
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

use super::{CompositorServer, PortalPeer};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WallpaperReply {
    Done,
    Failed(u32, String),
}

#[derive(Default)]
pub struct BridgeClientState {
    manager_version: u32,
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
    pub wallpaper_replies: Vec<(u64, WallpaperReply)>,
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
                    state.manager =
                        Some(registry.bind(name, version.min(state.manager_version), qh, ()));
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

impl Dispatch<KylverPortalWallpaperRequestV1, u64> for BridgeClientState {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalWallpaperRequestV1,
        event: kylver_portal_wallpaper_request_v1::Event,
        tag: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_portal_wallpaper_request_v1::Event::Done => {
                state.wallpaper_replies.push((*tag, WallpaperReply::Done));
            }
            kylver_portal_wallpaper_request_v1::Event::Failed { code, message } => {
                let raw = match code {
                    WEnum::Value(val) => val as u32,
                    WEnum::Unknown(raw) => raw,
                };
                state
                    .wallpaper_replies
                    .push((*tag, WallpaperReply::Failed(raw, message)));
            }
            _ => {}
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
        Self::connect_with_version(server, 1)
    }

    pub fn connect_with_version(
        server: &mut CompositorServer,
        manager_version: u32,
    ) -> Result<Self, String> {
        let state = BridgeClientState {
            manager_version,
            ..BridgeClientState::default()
        };
        let peer = PortalPeer::connect(server, ClientState::trusted_portal(), state)?;
        Ok(Self {
            conn: peer.conn,
            queue: peer.queue,
            qh: peer.qh,
            state: peer.data,
            _registry: peer.registry,
        })
    }

    pub fn pump(&mut self, server: &mut CompositorServer) -> Result<(), String> {
        for _ in 0..4 {
            let _ = self.conn.flush();
            server.pump_once()?;
            crate::wayland::read_events(&mut self.queue, &mut self.state);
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
