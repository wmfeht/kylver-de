// SPDX-License-Identifier: MIT

//! Typed application client, including the xdg-shell window and its backing store.
use kylver_compositor::{focus::FocusTarget, state::ClientState, xwayland::ManagedWindow};
use kylver_core::{Action, Rect, WindowId};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::{
    input::keyboard::xkb,
    reexports::wayland_server::protocol::wl_surface::WlSurface as ServerSurface,
    utils::SERIAL_COUNTER,
};
use std::{
    collections::BTreeSet,
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
};
use wayland_client::{
    Connection, QueueHandle, WEnum,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_keyboard::WlKeyboard,
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{Format as ShmFormat, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
        wl_touch::{self, WlTouch},
    },
};
use wayland_protocols::{
    wp::{
        pointer_gestures::zv1::client::{
            zwp_pointer_gesture_hold_v1::{self, ZwpPointerGestureHoldV1},
            zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
            zwp_pointer_gesture_swipe_v1::{self, ZwpPointerGestureSwipeV1},
            zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
        },
        text_input::zv3::client::{
            zwp_text_input_manager_v3::ZwpTextInputManagerV3,
            zwp_text_input_v3::{self, ZwpTextInputV3},
        },
    },
    xdg::shell::client::{
        xdg_popup::{self, XdgPopup},
        xdg_positioner::XdgPositioner,
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    },
};

use super::{
    Client, Server,
    keyboard::{KeyDelivery, ModifierDelivery, ModifierDeliveryState},
};

pub(crate) type App = Client<FullInputClient>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TextInputLog {
    Enter,
    Leave,
    Preedit {
        text: Option<String>,
        cursor_begin: i32,
        cursor_end: i32,
    },
    Commit(Option<String>),
    DeleteSurrounding {
        before: u32,
        after: u32,
    },
    Done(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TouchLog {
    Down { id: i32, x: f64, y: f64 },
    Motion { id: i32, x: f64, y: f64 },
    Up { id: i32 },
    Frame,
    Cancel,
}

#[derive(Default)]
pub(crate) struct GestureLog<T> {
    pub(crate) begins: Vec<u32>,
    pub(crate) updates: Vec<T>,
    pub(crate) ends: Vec<i32>,
}

#[derive(Default)]
pub(crate) struct PinchUpdate {
    pub(crate) dx: f64,
    pub(crate) dy: f64,
    pub(crate) scale: f64,
    pub(crate) rotation: f64,
}

#[derive(Default)]
pub(crate) struct FullInputClient {
    pub(crate) globals: BTreeSet<String>,
    pub(crate) compositor: Option<WlCompositor>,
    pub(crate) shm: Option<WlShm>,
    pub(crate) wm_base: Option<XdgWmBase>,
    pub(crate) seat: Option<WlSeat>,
    pub(crate) keyboard: Option<WlKeyboard>,
    pub(crate) pointer: Option<WlPointer>,
    pub(crate) touch: Option<WlTouch>,
    pub(crate) text_input_mgr: Option<ZwpTextInputManagerV3>,
    pub(crate) gestures: Option<ZwpPointerGesturesV1>,
    pub(crate) swipe: Option<ZwpPointerGestureSwipeV1>,
    pub(crate) pinch: Option<ZwpPointerGesturePinchV1>,
    pub(crate) hold: Option<ZwpPointerGestureHoldV1>,

    pub(crate) pending_configure: Option<u32>,
    pub(crate) xkb_state: Option<xkb::State>,
    pub(crate) last_mods: ModifierDeliveryState,
    pub(crate) keys: Vec<KeyDelivery>,
    pub(crate) modifiers_log: Vec<ModifierDelivery>,
    pub(crate) text_input_log: Vec<TextInputLog>,
    pub(crate) touch_log: Vec<TouchLog>,

    pub(crate) swipe_log: GestureLog<(f64, f64)>,
    pub(crate) pinch_log: GestureLog<PinchUpdate>,
    pub(crate) hold_begins: Vec<u32>,
    pub(crate) hold_ends: Vec<i32>,
    pub(crate) pointer_buttons: Vec<(u32, u32, bool)>,
    pub(crate) popup_done_tags: Vec<u32>,
    pub(crate) popup_configured_tags: Vec<u32>,
}

wayland_client::delegate_noop!(FullInputClient: ignore WlCompositor);
wayland_client::delegate_noop!(FullInputClient: ignore WlSurface);
wayland_client::delegate_noop!(FullInputClient: ignore WlShm);
wayland_client::delegate_noop!(FullInputClient: ignore WlShmPool);
wayland_client::delegate_noop!(FullInputClient: ignore WlBuffer);
wayland_client::delegate_noop!(FullInputClient: ignore XdgToplevel);
wayland_client::delegate_noop!(FullInputClient: ignore XdgPositioner);
wayland_client::delegate_noop!(FullInputClient: ignore ZwpTextInputManagerV3);
wayland_client::delegate_noop!(FullInputClient: ignore ZwpPointerGesturesV1);

dispatch!(FullInputClient, XdgWmBase, (), |_, wm, event, _, _| pong(
    wm, event
));
fn pong(wm: &XdgWmBase, event: xdg_wm_base::Event) {
    if let xdg_wm_base::Event::Ping { serial } = event {
        wm.pong(serial);
    }
}
dispatch!(
    FullInputClient,
    WlRegistry,
    (),
    |client, registry, event, _, qh| client.registry_event(event, registry, qh)
);
impl FullInputClient {
    fn registry_event(
        &mut self,
        event: wl_registry::Event,
        registry: &WlRegistry,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            self.globals.insert(interface.clone());
            match interface.as_str() {
                "wl_compositor" => {
                    self.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    self.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    self.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_seat" => {
                    self.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                "zwp_text_input_manager_v3" => {
                    self.text_input_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_pointer_gestures_v1" => {
                    self.gestures = Some(registry.bind(name, version.min(3), qh, ()));
                }
                _ => {}
            }
        }
    }
}

dispatch!(FullInputClient, XdgSurface, surface_event);
impl FullInputClient {
    fn surface_event(&mut self, event: xdg_surface::Event) {
        if let xdg_surface::Event::Configure { serial } = event {
            self.pending_configure = Some(serial);
        }
    }
}

dispatch!(
    FullInputClient,
    XdgPopup,
    u32,
    |client, _, event, tag, _| client.popup_event(event, tag)
);
impl FullInputClient {
    fn popup_event(&mut self, event: xdg_popup::Event, tag: &u32) {
        match event {
            xdg_popup::Event::Configure { .. } => {
                self.popup_configured_tags.push(*tag);
            }
            xdg_popup::Event::PopupDone => {
                self.popup_done_tags.push(*tag);
            }
            _ => {}
        }
    }
}

dispatch!(FullInputClient, WlSeat, (), |client, seat, event, _, qh| {
    client.seat_event(event, seat, qh)
});
impl FullInputClient {
    fn seat_event(&mut self, event: wl_seat::Event, seat: &WlSeat, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Keyboard) && self.keyboard.is_none() {
                self.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Pointer) && self.pointer.is_none() {
                self.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Touch) && self.touch.is_none() {
                self.touch = Some(seat.get_touch(qh, ()));
            }
        }
    }
}

dispatch!(FullInputClient, WlPointer, pointer_event);
impl FullInputClient {
    fn pointer_event(&mut self, event: wl_pointer::Event) {
        if let wl_pointer::Event::Button {
            serial,
            button,
            state: btn_state,
            ..
        } = event
        {
            let pressed = matches!(btn_state, WEnum::Value(wl_pointer::ButtonState::Pressed));
            self.pointer_buttons.push((serial, button, pressed));
        }
    }
}

dispatch!(FullInputClient, WlTouch, touch_event);
impl FullInputClient {
    fn touch_event(&mut self, event: wl_touch::Event) {
        match event {
            wl_touch::Event::Down { id, x, y, .. } => {
                self.touch_log.push(TouchLog::Down { id, x, y });
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                self.touch_log.push(TouchLog::Motion { id, x, y });
            }
            wl_touch::Event::Up { id, .. } => {
                self.touch_log.push(TouchLog::Up { id });
            }
            wl_touch::Event::Frame => {
                self.touch_log.push(TouchLog::Frame);
            }
            wl_touch::Event::Cancel => {
                self.touch_log.push(TouchLog::Cancel);
            }
            _ => {}
        }
    }
}

dispatch!(FullInputClient, ZwpTextInputV3, text_input_event);
impl FullInputClient {
    fn text_input_event(&mut self, event: zwp_text_input_v3::Event) {
        match event {
            zwp_text_input_v3::Event::Enter { .. } => {
                self.text_input_log.push(TextInputLog::Enter);
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                self.text_input_log.push(TextInputLog::Leave);
            }
            zwp_text_input_v3::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                self.text_input_log.push(TextInputLog::Preedit {
                    text,
                    cursor_begin,
                    cursor_end,
                });
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                self.text_input_log.push(TextInputLog::Commit(text));
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                self.text_input_log.push(TextInputLog::DeleteSurrounding {
                    before: before_length,
                    after: after_length,
                });
            }
            zwp_text_input_v3::Event::Done { serial } => {
                self.text_input_log.push(TextInputLog::Done(serial));
            }
            _ => {}
        }
    }
}

dispatch!(FullInputClient, ZwpPointerGestureSwipeV1, swipe_event);
impl FullInputClient {
    fn swipe_event(&mut self, event: zwp_pointer_gesture_swipe_v1::Event) {
        match event {
            zwp_pointer_gesture_swipe_v1::Event::Begin { fingers, .. } => {
                self.swipe_log.begins.push(fingers);
            }
            zwp_pointer_gesture_swipe_v1::Event::Update { dx, dy, .. } => {
                self.swipe_log.updates.push((dx, dy));
            }
            zwp_pointer_gesture_swipe_v1::Event::End { cancelled, .. } => {
                self.swipe_log.ends.push(cancelled);
            }
            _ => {}
        }
    }
}

dispatch!(FullInputClient, ZwpPointerGesturePinchV1, pinch_event);
impl FullInputClient {
    fn pinch_event(&mut self, event: zwp_pointer_gesture_pinch_v1::Event) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { fingers, .. } => {
                self.pinch_log.begins.push(fingers);
            }
            zwp_pointer_gesture_pinch_v1::Event::Update {
                dx,
                dy,
                scale,
                rotation,
                ..
            } => {
                self.pinch_log.updates.push(PinchUpdate {
                    dx,
                    dy,
                    scale,
                    rotation,
                });
            }
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                self.pinch_log.ends.push(cancelled);
            }
            _ => {}
        }
    }
}

dispatch!(FullInputClient, ZwpPointerGestureHoldV1, hold_event);
impl FullInputClient {
    fn hold_event(&mut self, event: zwp_pointer_gesture_hold_v1::Event) {
        match event {
            zwp_pointer_gesture_hold_v1::Event::Begin { fingers, .. } => {
                self.hold_begins.push(fingers);
            }
            zwp_pointer_gesture_hold_v1::Event::End { cancelled, .. } => {
                self.hold_ends.push(cancelled);
            }
            _ => {}
        }
    }
}

pub(crate) struct MappedClientWindow {
    _surface: WlSurface,
    pub(crate) xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _pool: WlShmPool,
    _buffer: WlBuffer,
    _memfd: File,
}

impl App {
    pub(crate) fn connect(server: &mut Server, client_state: ClientState) -> Self {
        let (srv, cli) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = server
            .display
            .handle()
            .insert_client(srv, Arc::new(client_state))
            .expect("insert Wayland client");
        let conn = Connection::from_socket(cli).expect("Connection::from_socket");
        let queue = conn.new_event_queue::<FullInputClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let events = FullInputClient::default();

        let mut app = Self {
            conn,
            queue,
            events,
        };
        app.pump(server);
        // Second pump ensures seat capabilities & keyboard/pointer/touch child objects settle.
        app.pump(server);
        app
    }

    pub(crate) fn map_window(
        &mut self,
        server: &mut Server,
        width: i32,
        height: i32,
    ) -> MappedClientWindow {
        let qh = self.queue.handle();
        let comp = self.events.compositor.clone().expect("wl_compositor");
        let shm = self.events.shm.clone().expect("wl_shm");
        let wm = self.events.wm_base.clone().expect("xdg_wm_base");

        let surface = comp.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        self.pump(server);

        let serial = self
            .events
            .pending_configure
            .take()
            .expect("initial xdg_surface.configure");

        let fd = memfd_create(c"kylver-e2e-win", MemfdFlags::CLOEXEC).expect("memfd_create");
        let mut memfd = File::from(fd);
        let stride = width * 4;
        let byte_len = (stride * height) as usize;
        memfd
            .write_all(&vec![0xff_u8; byte_len])
            .expect("write shm buffer");

        let pool = shm.create_pool(memfd.as_fd(), stride * height, &qh, ());
        let buffer = pool.create_buffer(0, width, height, stride, ShmFormat::Argb8888, &qh, ());

        xdg_surface.ack_configure(serial);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.pump(server);
        server.settle_animations();

        MappedClientWindow {
            _surface: surface,
            xdg_surface,
            _toplevel: toplevel,
            _pool: pool,
            _buffer: buffer,
            _memfd: memfd,
        }
    }

    fn focus(&mut self, server: &mut Server, surface: ServerSurface) {
        let kbd = server.state.keyboard.clone();
        kbd.set_focus(
            &mut server.state,
            Some(FocusTarget::Wayland(surface)),
            SERIAL_COUNTER.next_serial(),
        );
        self.pump(server);
    }

    pub(crate) fn focused(server: &mut Server, surface_label: &str) -> (Self, MappedClientWindow) {
        let mut app = Self::connect(server, ClientState::default());
        let window = app.map_window(server, 640, 480);
        let win_id = *server.state.windows.keys().next().expect("app window");
        let surface = server
            .state
            .windows
            .get(&win_id)
            .and_then(ManagedWindow::wl_surface)
            .expect(surface_label);
        app.focus(server, surface);
        (app, window)
    }
}

pub(crate) struct TextApp {
    pub(crate) window: MappedClientWindow,
    pub(crate) id: WindowId,
    pub(crate) surface: ServerSurface,
    pub(crate) input: ZwpTextInputV3,
    pub(crate) seat: WlSeat,
    pub(crate) app: App,
}

impl TextApp {
    pub(crate) fn connect(server: &mut Server, floating: bool) -> Self {
        let mut app = App::connect(server, ClientState::default());
        let seat = app.events.seat.clone().expect("app wl_seat");
        let manager = app
            .events
            .text_input_mgr
            .clone()
            .expect("app zwp_text_input_manager_v3");
        let input = manager.get_text_input(&seat, &app.queue.handle(), ());
        app.pump(server);
        let window = app.map_window(server, 800, 500);
        let id = *server.state.windows.keys().next().expect("Client A window");
        if floating {
            server.state.dispatch(Action::SetFloatingRect {
                id,
                rect: Rect::new(40.0, 30.0, 800.0, 500.0),
            });
            server.settle_animations();
        }
        let surface = server
            .state
            .windows
            .get(&id)
            .and_then(ManagedWindow::wl_surface)
            .expect("Client A server wl_surface");
        app.focus(server, surface.clone());
        Self {
            window,
            id,
            surface,
            input,
            seat,
            app,
        }
    }
}
