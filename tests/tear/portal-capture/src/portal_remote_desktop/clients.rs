// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    future::poll_fn,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    pin::Pin,
    time::{Duration, Instant},
};

use kylver_compositor::state::ClientState;
use kylver_portal::remote_desktop::KeysymMapper;
use kylver_protocol::wayland::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use reis::{
    ei,
    event::{DeviceCapability, EiEvent},
    tokio::EiConvertEventStream,
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    protocol::{
        wl_keyboard::KeymapFormat,
        wl_output::WlOutput,
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};
use zbus::export::futures_core::Stream;

use kylver_tear_support::portal::{CompositorServer, PortalPeer, SurfacePeer, SurfaceSpec};
use kylver_tear_support::wayland::{ShmSpec, memfd_with_bytes};

use super::actions::{DEVICE_KEYBOARD, DEVICE_POINTER, DEVICE_TOUCH};
pub fn connect_and_focus(server: &mut CompositorServer) -> Result<SurfacePeer, String> {
    let spec = SurfaceSpec {
        app_id: "org.tear.RemoteTarget",
        title: "Remote Target",
        buffer: ShmSpec::argb(640, 480, [0x22, 0x44, 0x88, 0xff]),
        // Focused tiled window spans the 1280x720 output; place pointer at center.
        pointer: (640.0, 360.0),
    };
    SurfacePeer::connect_and_focus(server, spec)
}

#[derive(Default)]
pub struct VpClientData {
    pub globals: BTreeMap<String, u32>,
    pub vp_mgr: Option<ZwlrVirtualPointerManagerV1>,
    pub vk_mgr: Option<ZwpVirtualKeyboardManagerV1>,
    pub seat: Option<WlSeat>,
    pub output: Option<WlOutput>,
    pub sec_ctx_mgr: Option<WpSecurityContextManagerV1>,
}

impl Dispatch<WlRegistry, ()> for VpClientData {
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
            state.globals.insert(interface.clone(), version);
            match interface.as_str() {
                "zwlr_virtual_pointer_manager_v1" if state.vp_mgr.is_none() => {
                    state.vp_mgr = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "zwp_virtual_keyboard_manager_v1" if state.vk_mgr.is_none() => {
                    state.vk_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_output" if state.output.is_none() => {
                    state.output = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wp_security_context_manager_v1" if state.sec_ctx_mgr.is_none() => {
                    state.sec_ctx_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(VpClientData: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(VpClientData: ignore ZwlrVirtualPointerV1);
delegate_noop!(VpClientData: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(VpClientData: ignore ZwpVirtualKeyboardV1);
delegate_noop!(VpClientData: ignore WlSeat);
delegate_noop!(VpClientData: ignore WlOutput);
delegate_noop!(VpClientData: ignore WpSecurityContextManagerV1);
delegate_noop!(VpClientData: ignore WpSecurityContextV1);

pub struct DirectVpPeer {
    peer: PortalPeer<VpClientData>,
    pub vp: ZwlrVirtualPointerV1,
}

impl std::ops::Deref for DirectVpPeer {
    type Target = PortalPeer<VpClientData>;

    fn deref(&self) -> &Self::Target {
        &self.peer
    }
}

impl std::ops::DerefMut for DirectVpPeer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.peer
    }
}

impl DirectVpPeer {
    pub fn connect(server: &mut CompositorServer, with_output: bool) -> Result<Self, String> {
        let peer = PortalPeer::connect(server, ClientState::default(), VpClientData::default())?;
        let mgr = peer
            .data
            .vp_mgr
            .clone()
            .ok_or("missing zwlr_virtual_pointer_manager_v1")?;
        let vp = if with_output {
            mgr.create_virtual_pointer_with_output(
                peer.data.seat.as_ref(),
                peer.data.output.as_ref(),
                &peer.qh,
                (),
            )
        } else {
            mgr.create_virtual_pointer(peer.data.seat.as_ref(), &peer.qh, ())
        };
        peer.flush_out();
        server.pump_once()?;
        Ok(Self { peer, vp })
    }
}

impl Drop for DirectVpPeer {
    fn drop(&mut self) {
        self.vp.destroy();
        self.peer.flush_out();
    }
}

pub struct DirectVkPeer {
    peer: PortalPeer<VpClientData>,
    pub vk: ZwpVirtualKeyboardV1,
}

impl std::ops::Deref for DirectVkPeer {
    type Target = PortalPeer<VpClientData>;

    fn deref(&self) -> &Self::Target {
        &self.peer
    }
}

impl std::ops::DerefMut for DirectVkPeer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.peer
    }
}

impl DirectVkPeer {
    pub fn connect(server: &mut CompositorServer) -> Result<Self, String> {
        let peer = PortalPeer::connect(server, ClientState::default(), VpClientData::default())?;
        let mgr = peer
            .data
            .vk_mgr
            .clone()
            .ok_or("missing zwp_virtual_keyboard_manager_v1")?;
        let seat = peer.data.seat.clone().ok_or("missing wl_seat")?;
        let vk = mgr.create_virtual_keyboard(&seat, &peer.qh, ());
        let mapper = KeysymMapper::default_us();
        let keymap = mapper.keymap_bytes();
        let fd = memfd_with_bytes("kylver-tear-vk", &keymap)?;
        let size = u32::try_from(keymap.len()).map_err(|e| format!("keymap len overflow: {e}"))?;
        vk.keymap(KeymapFormat::XkbV1 as u32, fd.as_fd(), size);
        peer.flush_out();
        server.pump_once()?;
        Ok(Self { peer, vk })
    }
}

impl Drop for DirectVkPeer {
    fn drop(&mut self) {
        self.vk.destroy();
        self.peer.flush_out();
    }
}

pub struct EisSenderClient {
    ctx: ei::Context,
    _events: EiConvertEventStream,
    pointer: Option<reis::event::Device>,
    keyboard: Option<reis::event::Device>,
    serial: u32,
}

impl EisSenderClient {
    pub async fn connect_and_negotiate(
        fd: OwnedFd,
        expected_granted: u32,
    ) -> Result<Self, (String, String)> {
        let stream = UnixStream::from(fd);
        stream
            .set_nonblocking(true)
            .map_err(|e| ("eis-nonblock".to_owned(), e.to_string()))?;
        let ctx = ei::Context::new(stream).map_err(|e| ("eis-ctx".to_owned(), e.to_string()))?;
        let (_conn, mut events) = tokio::time::timeout(
            Duration::from_secs(4),
            ctx.handshake_tokio("kylver-tear-rd-client", ei::handshake::ContextType::Sender),
        )
        .await
        .map_err(|_| ("eis-handshake-timeout".to_owned(), "timeout".to_owned()))?
        .map_err(|e| ("eis-handshake".to_owned(), e.to_string()))?;

        let mut pointer = None;
        let mut keyboard = None;
        let mut serial = 0_u32;
        let expect_ptr = (expected_granted & DEVICE_POINTER) != 0;
        let expect_kbd = (expected_granted & DEVICE_KEYBOARD) != 0;
        let expect_touch = (expected_granted & DEVICE_TOUCH) != 0;
        let mut saw_seat = false;
        let deadline = Instant::now() + Duration::from_secs(4);
        while !saw_seat || (expect_ptr && pointer.is_none()) || (expect_kbd && keyboard.is_none()) {
            let maybe_ev = tokio::time::timeout(Duration::from_secs(2), next_ei_event(&mut events))
                .await
                .map_err(|_| {
                    (
                        "eis-ev-timeout".to_owned(),
                        "timed out waiting for EIS devices".to_owned(),
                    )
                })?;
            let Some(Ok(ev)) = maybe_ev else {
                return Err((
                    "eis-ev-closed".to_owned(),
                    "EIS stream closed during negotiation".to_owned(),
                ));
            };
            match ev {
                EiEvent::SeatAdded(seat_ev) => {
                    saw_seat = true;
                    // Request every capability; verify DeviceResumed only returns granted ones.
                    seat_ev.seat.bind_capabilities(
                        DeviceCapability::Keyboard
                            | DeviceCapability::Text
                            | DeviceCapability::Pointer
                            | DeviceCapability::PointerAbsolute
                            | DeviceCapability::Button
                            | DeviceCapability::Scroll
                            | DeviceCapability::Touch,
                    );
                    let _ = ctx.flush();
                }
                EiEvent::DeviceResumed(dev_ev) => {
                    serial = dev_ev.serial;
                    if dev_ev.device.interface::<ei::Pointer>().is_some() {
                        if !expect_ptr {
                            return Err((
                                "eis-ungranted-pointer".to_owned(),
                                format!(
                                    "EIS resumed pointer without POINTER grant ({expected_granted})"
                                ),
                            ));
                        }
                        dev_ev.device.device().start_emulating(dev_ev.serial, 1);
                        pointer = Some(dev_ev.device);
                    } else if dev_ev.device.interface::<ei::PointerAbsolute>().is_some() {
                        if !expect_ptr {
                            return Err((
                                "eis-ungranted-pointer-abs".to_owned(),
                                format!(
                                    "EIS resumed pointer_abs without POINTER grant ({expected_granted})"
                                ),
                            ));
                        }
                    } else if dev_ev.device.interface::<ei::Keyboard>().is_some() {
                        if !expect_kbd {
                            return Err((
                                "eis-ungranted-keyboard".to_owned(),
                                format!(
                                    "EIS resumed keyboard without KEYBOARD grant ({expected_granted})"
                                ),
                            ));
                        }
                        dev_ev.device.device().start_emulating(dev_ev.serial, 1);
                        keyboard = Some(dev_ev.device);
                    } else if dev_ev.device.interface::<ei::Touchscreen>().is_some()
                        && !expect_touch
                    {
                        return Err((
                            "eis-ungranted-touch".to_owned(),
                            format!(
                                "EIS resumed touchscreen without TOUCHSCREEN grant ({expected_granted})"
                            ),
                        ));
                    }
                    let _ = ctx.flush();
                }
                EiEvent::Disconnected(disc) => {
                    return Err((
                        "eis-disconnected".to_owned(),
                        format!("EIS disconnected early: {disc:?}"),
                    ));
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err((
                    "eis-negotiate-deadline".to_owned(),
                    "deadline exceeded".to_owned(),
                ));
            }
        }

        Ok(Self {
            ctx,
            _events: events,
            pointer,
            keyboard,
            serial,
        })
    }

    pub fn send_motion(&self, dx: f32, dy: f32, time_us: u64) -> bool {
        let Some(dev) = self.pointer.as_ref() else {
            return false;
        };
        let Some(ptr) = dev.interface::<ei::Pointer>() else {
            return false;
        };
        ptr.motion_relative(dx, dy);
        dev.device().frame(self.serial, time_us);
        let _ = self.ctx.flush();
        true
    }

    pub fn send_button(&self, button: u32, pressed: bool, time_us: u64) -> bool {
        let Some(dev) = self.pointer.as_ref() else {
            return false;
        };
        let Some(btn) = dev.interface::<ei::Button>() else {
            return false;
        };
        let st = if pressed {
            ei::button::ButtonState::Press
        } else {
            ei::button::ButtonState::Released
        };
        btn.button(button, st);
        dev.device().frame(self.serial, time_us);
        let _ = self.ctx.flush();
        true
    }

    pub fn send_key(&self, key: u32, pressed: bool, time_us: u64) -> bool {
        let Some(dev) = self.keyboard.as_ref() else {
            return false;
        };
        let Some(kbd) = dev.interface::<ei::Keyboard>() else {
            return false;
        };
        let st = if pressed {
            ei::keyboard::KeyState::Press
        } else {
            ei::keyboard::KeyState::Released
        };
        kbd.key(key, st);
        dev.device().frame(self.serial, time_us);
        let _ = self.ctx.flush();
        true
    }

    pub fn send_scroll_discrete(&self, dx: i32, dy: i32, time_us: u64) -> bool {
        let Some(dev) = self.pointer.as_ref() else {
            return false;
        };
        let Some(scroll) = dev.interface::<ei::Scroll>() else {
            return false;
        };
        scroll.scroll_discrete(dx, dy);
        dev.device().frame(self.serial, time_us);
        let _ = self.ctx.flush();
        true
    }
}

pub async fn next_ei_event(
    events: &mut EiConvertEventStream,
) -> Option<Result<EiEvent, reis::Error>> {
    poll_fn(|cx| Pin::new(&mut *events).poll_next(cx)).await
}
