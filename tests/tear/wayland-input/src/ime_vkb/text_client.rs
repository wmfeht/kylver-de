// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;

use kylver_compositor::state::ClientState;
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::{Format as ShmFormat, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, EventQueue, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};

use kylver_tear_support::wire::IsolatedCompositor;

struct TextDispatch;

trait OnEvent<I: Proxy>: Sized {
    fn on_event(&mut self, proxy: &I, event: I::Event, qh: &QueueHandle<Self>);

    fn on_child(
        _opcode: u16,
        _qh: &QueueHandle<Self>,
    ) -> std::sync::Arc<dyn wayland_client::backend::ObjectData> {
        panic!("unexpected child object for {}", I::interface().name);
    }
}

kylver_tear_support::impl_client_dispatch!(TextDispatch, OnEvent);

#[derive(Debug, Clone, Default)]
pub struct ClientModifiers {
    pub depressed: u32,
    pub latched: u32,
    pub locked: u32,
    pub group: u32,
}

#[derive(Default)]
pub struct TextClientState {
    pub compositor: Option<WlCompositor>,
    pub shm: Option<WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub seat: Option<WlSeat>,
    pub keyboard: Option<WlKeyboard>,
    pub text_input_mgr: Option<ZwpTextInputManagerV3>,
    pub pending_configure: Option<u32>,
    pub kbd_focused: bool,
    pub pressed_keys: BTreeSet<u32>,
    pub kbd_events: Vec<String>,
    pub modifiers: ClientModifiers,
    pub text_entered: bool,
    pub enter_count: usize,
    pub leave_count: usize,
    pub done_serials: Vec<u32>,
    pub preedits: Vec<Option<String>>,
    pub commits: Vec<Option<String>>,
    pub deletes: Vec<(u32, u32)>,
}

wayland_client::delegate_noop!(TextClientState: ignore WlCompositor);
wayland_client::delegate_noop!(TextClientState: ignore WlSurface);
wayland_client::delegate_noop!(TextClientState: ignore WlShm);
wayland_client::delegate_noop!(TextClientState: ignore WlShmPool);
wayland_client::delegate_noop!(TextClientState: ignore WlBuffer);
wayland_client::delegate_noop!(TextClientState: ignore XdgToplevel);
wayland_client::delegate_noop!(TextClientState: ignore ZwpTextInputManagerV3);

wayland_client::delegate_dispatch!(TextClientState: [WlRegistry: ()] => TextDispatch);
impl OnEvent<WlRegistry> for TextClientState {
    fn on_event(&mut self, reg: &WlRegistry, ev: wl_registry::Event, qh: &QueueHandle<Self>) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
            "zwp_text_input_manager_v3" => {
                self.text_input_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(TextClientState: [XdgWmBase: ()] => TextDispatch);
impl OnEvent<XdgWmBase> for TextClientState {
    fn on_event(&mut self, wm: &XdgWmBase, ev: xdg_wm_base::Event, _: &QueueHandle<Self>) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

wayland_client::delegate_dispatch!(TextClientState: [XdgSurface: ()] => TextDispatch);
impl OnEvent<XdgSurface> for TextClientState {
    fn on_event(&mut self, _: &XdgSurface, ev: xdg_surface::Event, _: &QueueHandle<Self>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            self.pending_configure = Some(serial);
        }
    }
}

wayland_client::delegate_dispatch!(TextClientState: [WlSeat: ()] => TextDispatch);
impl OnEvent<WlSeat> for TextClientState {
    fn on_event(&mut self, seat: &WlSeat, ev: wl_seat::Event, qh: &QueueHandle<Self>) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = ev
            && caps.contains(wl_seat::Capability::Keyboard)
            && self.keyboard.is_none()
        {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

wayland_client::delegate_dispatch!(TextClientState: [WlKeyboard: ()] => TextDispatch);
impl OnEvent<WlKeyboard> for TextClientState {
    fn on_event(&mut self, _: &WlKeyboard, ev: wl_keyboard::Event, _: &QueueHandle<Self>) {
        match ev {
            wl_keyboard::Event::Enter { keys, .. } => self.handle_kbd_enter(&keys),
            wl_keyboard::Event::Leave { .. } => {
                self.kbd_focused = false;
                self.pressed_keys.clear();
                self.kbd_events.push("leave".to_owned());
            }
            wl_keyboard::Event::Key { key, state, .. } => self.handle_kbd_key(key, state),
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                self.modifiers = ClientModifiers {
                    depressed: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    group,
                };
            }
            _ => {}
        }
    }
}

impl TextClientState {
    fn handle_kbd_enter(&mut self, keys: &[u8]) {
        self.kbd_focused = true;
        self.pressed_keys.clear();
        for &chunk in keys.as_chunks::<4>().0 {
            self.pressed_keys.insert(u32::from_ne_bytes(chunk));
        }
        self.kbd_events
            .push(format!("enter({:?})", self.pressed_keys));
    }

    fn handle_kbd_key(&mut self, key: u32, key_state: WEnum<wl_keyboard::KeyState>) {
        match key_state {
            WEnum::Value(wl_keyboard::KeyState::Pressed) => {
                self.pressed_keys.insert(key);
                self.kbd_events.push(format!("down({key})"));
            }
            WEnum::Value(wl_keyboard::KeyState::Released) => {
                self.pressed_keys.remove(&key);
                self.kbd_events.push(format!("up({key})"));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_dispatch!(TextClientState: [ZwpTextInputV3: ()] => TextDispatch);
impl OnEvent<ZwpTextInputV3> for TextClientState {
    fn on_event(
        &mut self,
        _: &ZwpTextInputV3,
        ev: zwp_text_input_v3::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwp_text_input_v3::Event::Enter { .. } => {
                self.text_entered = true;
                self.enter_count += 1;
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                self.text_entered = false;
                self.leave_count += 1;
            }
            zwp_text_input_v3::Event::PreeditString { text, .. } => self.preedits.push(text),
            zwp_text_input_v3::Event::CommitString { text } => self.commits.push(text),
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => self.deletes.push((before_length, after_length)),
            zwp_text_input_v3::Event::Done { serial } => self.done_serials.push(serial),
            _ => {}
        }
    }
}

pub struct TextAppClient {
    pub conn: Connection,
    pub queue: EventQueue<TextClientState>,
    pub state: TextClientState,
    pub text_input: ZwpTextInputV3,
    pub commit_serial: u32,
    pub _registry: WlRegistry,
    pub _surface: WlSurface,
    pub _xdg_surface: XdgSurface,
    pub _toplevel: XdgToplevel,
    pub _pool: WlShmPool,
    pub _buffer: WlBuffer,
    pub _memfd: File,
}

impl TextAppClient {
    pub fn connect_and_map(comp: &mut IsolatedCompositor, size: (i32, i32)) -> Self {
        let (_server_client, cli) = comp.insert_client(ClientState::default());
        let conn = Connection::from_socket(cli).expect("client Connection");
        let mut queue = conn.new_event_queue::<TextClientState>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut state = TextClientState::default();

        pump_queue(&conn, &mut queue, &mut state, comp);
        pump_queue(&conn, &mut queue, &mut state, comp);

        let seat = state.seat.clone().expect("wl_seat");
        let text_input = state
            .text_input_mgr
            .clone()
            .expect("zwp_text_input_manager_v3")
            .get_text_input(&seat, &qh, ());
        let compositor = state.compositor.clone().expect("wl_compositor");
        let shm = state.shm.clone().expect("wl_shm");
        let wm = state.wm_base.clone().expect("xdg_wm_base");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        pump_queue(&conn, &mut queue, &mut state, comp);

        let configure_serial = state
            .pending_configure
            .take()
            .expect("initial xdg_surface.configure");
        let (memfd, pool, buffer) = make_shm_buffer(&shm, &qh, size);
        xdg_surface.ack_configure(configure_serial);
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        pump_queue(&conn, &mut queue, &mut state, comp);
        comp.settle_animations();

        Self {
            conn,
            queue,
            state,
            text_input,
            commit_serial: 0,
            _registry: registry,
            _surface: surface,
            _xdg_surface: xdg_surface,
            _toplevel: toplevel,
            _pool: pool,
            _buffer: buffer,
            _memfd: memfd,
        }
    }

    pub fn pump(&mut self, comp: &mut IsolatedCompositor) {
        pump_queue(&self.conn, &mut self.queue, &mut self.state, comp);
    }
}

fn pump_queue(
    conn: &Connection,
    queue: &mut EventQueue<TextClientState>,
    state: &mut TextClientState,
    comp: &mut IsolatedCompositor,
) {
    for _ in 0..5 {
        let _ = conn.flush();
        comp.dispatch();
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(state);
    }
}

fn make_shm_buffer(
    shm: &WlShm,
    qh: &QueueHandle<TextClientState>,
    (width, height): (i32, i32),
) -> (File, WlShmPool, WlBuffer) {
    let fd = memfd_create(c"tear-ime-win", MemfdFlags::CLOEXEC).expect("memfd_create");
    let mut memfd = File::from(fd);
    let stride = width * 4;
    let byte_len = usize::try_from(stride * height).expect("positive byte_len");
    memfd
        .write_all(&vec![0xff_u8; byte_len])
        .expect("write shm buffer");
    let pool = shm.create_pool(memfd.as_fd(), stride * height, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, ShmFormat::Argb8888, qh, ());
    (memfd, pool, buffer)
}
