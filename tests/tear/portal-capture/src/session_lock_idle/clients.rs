// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_compositor::state::{ClientState, KylverState};
use smithay::reexports::wayland_server::Display;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    ext::{
        idle_notify::v1::client::{
            ext_idle_notification_v1::{self, ExtIdleNotificationV1},
            ext_idle_notifier_v1::ExtIdleNotifierV1,
        },
        session_lock::v1::client::{
            ext_session_lock_manager_v1::ExtSessionLockManagerV1,
            ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
            ext_session_lock_v1::{self, ExtSessionLockV1},
        },
    },
    wp::idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
        zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
};

use kylver_tear_support::wayland::{connect_pair, pump_queue};

#[derive(Default)]
pub struct InputCounters {
    pub keys: usize,
    pub pointer: usize,
}

#[derive(Default)]
pub struct SeatState {
    pub seat: Option<wl_seat::WlSeat>,
    pub keyboard: Option<wl_keyboard::WlKeyboard>,
    pub pointer: Option<wl_pointer::WlPointer>,
    pub input: InputCounters,
}

impl SeatState {
    fn on_seat_event<C>(
        &mut self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        qh: &QueueHandle<C>,
    ) where
        C: Dispatch<wl_keyboard::WlKeyboard, ()> + Dispatch<wl_pointer::WlPointer, ()> + 'static,
    {
        if !matches!(event, wl_seat::Event::Capabilities { .. }) {
            return;
        }
        if self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if self.pointer.is_none() {
            self.pointer = Some(seat.get_pointer(qh, ()));
        }
    }

    fn on_key_event(&mut self, event: wl_keyboard::Event) {
        if matches!(event, wl_keyboard::Event::Key { .. }) {
            self.input.keys += 1;
        }
    }

    fn on_pointer_event(&mut self, event: wl_pointer::Event) {
        if matches!(
            event,
            wl_pointer::Event::Motion { .. } | wl_pointer::Event::Button { .. }
        ) {
            self.input.pointer += 1;
        }
    }
}

trait ClientEvent<I: Proxy, Data = ()>: Sized {
    fn on_event(&mut self, event: I::Event, ctx: (&I, &Data, &QueueHandle<Self>));
}

struct EventRouter;

macro_rules! impl_event_router {
    ($router:ty) => {
        impl<I: Proxy, D, C: Dispatch<I, D> + ClientEvent<I, D>> Dispatch<I, D, C> for $router {
            fn event(
                state: &mut C,
                proxy: &I,
                event: I::Event,
                data: &D,
                _: &Connection,
                qh: &QueueHandle<C>,
            ) {
                state.on_event(event, (proxy, data, qh));
            }
        }
    };
}

impl_event_router!(EventRouter);

#[derive(Default)]
pub struct AppClientState {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub seat_state: SeatState,
    pub inhibit_mgr: Option<ZwpIdleInhibitManagerV1>,
    pub configured: bool,
}

impl AppClientState {
    pub fn input(&self) -> &InputCounters {
        &self.seat_state.input
    }
}

delegate_dispatch!(AppClientState: [wl_registry::WlRegistry: ()] => EventRouter);
delegate_dispatch!(AppClientState: [wl_seat::WlSeat: ()] => EventRouter);
delegate_dispatch!(AppClientState: [wl_keyboard::WlKeyboard: ()] => EventRouter);
delegate_dispatch!(AppClientState: [wl_pointer::WlPointer: ()] => EventRouter);
delegate_dispatch!(AppClientState: [xdg_wm_base::XdgWmBase: ()] => EventRouter);
delegate_dispatch!(AppClientState: [xdg_surface::XdgSurface: ()] => EventRouter);
delegate_noop!(AppClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(AppClientState: ignore wl_surface::WlSurface);
delegate_noop!(AppClientState: ignore wl_shm::WlShm);
delegate_noop!(AppClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(AppClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(AppClientState: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(AppClientState: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(AppClientState: ignore ZwpIdleInhibitorV1);

impl ClientEvent<wl_registry::WlRegistry> for AppClientState {
    fn on_event(
        &mut self,
        event: wl_registry::Event,
        (reg, _, qh): (&wl_registry::WlRegistry, &(), &QueueHandle<Self>),
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(5), qh, ())),
            "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
            "wl_seat" => self.seat_state.seat = Some(reg.bind(name, version.min(7), qh, ())),
            "zwp_idle_inhibit_manager_v1" => {
                self.inhibit_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

impl ClientEvent<wl_seat::WlSeat> for AppClientState {
    fn on_event(
        &mut self,
        event: wl_seat::Event,
        (seat, _, qh): (&wl_seat::WlSeat, &(), &QueueHandle<Self>),
    ) {
        self.seat_state.on_seat_event(seat, event, qh);
    }
}

impl ClientEvent<wl_keyboard::WlKeyboard> for AppClientState {
    fn on_event(
        &mut self,
        event: wl_keyboard::Event,
        _: (&wl_keyboard::WlKeyboard, &(), &QueueHandle<Self>),
    ) {
        self.seat_state.on_key_event(event);
    }
}

impl ClientEvent<wl_pointer::WlPointer> for AppClientState {
    fn on_event(
        &mut self,
        event: wl_pointer::Event,
        _: (&wl_pointer::WlPointer, &(), &QueueHandle<Self>),
    ) {
        self.seat_state.on_pointer_event(event);
    }
}

impl ClientEvent<xdg_wm_base::XdgWmBase> for AppClientState {
    fn on_event(
        &mut self,
        event: xdg_wm_base::Event,
        (wm, _, _): (&xdg_wm_base::XdgWmBase, &(), &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl ClientEvent<xdg_surface::XdgSurface> for AppClientState {
    fn on_event(
        &mut self,
        event: xdg_surface::Event,
        (xdg, _, _): (&xdg_surface::XdgSurface, &(), &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            self.configured = true;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleKind {
    Standard,
    InputOnly,
}

#[derive(Default)]
pub struct IdleClientState {
    pub seat: Option<wl_seat::WlSeat>,
    pub notifier: Option<ExtIdleNotifierV1>,
    pub standard_is_idle: bool,
    pub input_is_idle: bool,
    pub standard_idled: usize,
    pub standard_resumed: usize,
    pub input_idled: usize,
    pub input_resumed: usize,
    pub protocol_violation: Option<String>,
}

impl IdleClientState {
    fn mark_idled(&mut self, label: &str, flag: &mut bool, count: &mut usize) {
        if *flag {
            self.protocol_violation = Some(format!("duplicate {label} idled without resumed"));
        }
        *flag = true;
        *count += 1;
    }

    fn mark_resumed(&mut self, label: &str, flag: &mut bool, count: &mut usize) {
        if !*flag {
            self.protocol_violation = Some(format!("{label} resumed without preceding idled"));
        }
        *flag = false;
        *count += 1;
    }
}

delegate_dispatch!(IdleClientState: [wl_registry::WlRegistry: ()] => EventRouter);
delegate_dispatch!(IdleClientState: [ExtIdleNotificationV1: IdleKind] => EventRouter);
delegate_noop!(IdleClientState: ignore wl_seat::WlSeat);
delegate_noop!(IdleClientState: ignore ExtIdleNotifierV1);

impl ClientEvent<wl_registry::WlRegistry> for IdleClientState {
    fn on_event(
        &mut self,
        event: wl_registry::Event,
        (reg, _, qh): (&wl_registry::WlRegistry, &(), &QueueHandle<Self>),
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
            "ext_idle_notifier_v1" => self.notifier = Some(reg.bind(name, version.min(2), qh, ())),
            _ => {}
        }
    }
}

impl ClientEvent<ExtIdleNotificationV1, IdleKind> for IdleClientState {
    fn on_event(
        &mut self,
        event: ext_idle_notification_v1::Event,
        (_, kind, _): (&ExtIdleNotificationV1, &IdleKind, &QueueHandle<Self>),
    ) {
        match (kind, event) {
            (IdleKind::Standard, ext_idle_notification_v1::Event::Idled) => {
                let mut flag = self.standard_is_idle;
                let mut count = self.standard_idled;
                self.mark_idled("standard", &mut flag, &mut count);
                self.standard_is_idle = flag;
                self.standard_idled = count;
            }
            (IdleKind::Standard, ext_idle_notification_v1::Event::Resumed) => {
                let mut flag = self.standard_is_idle;
                let mut count = self.standard_resumed;
                self.mark_resumed("standard", &mut flag, &mut count);
                self.standard_is_idle = flag;
                self.standard_resumed = count;
            }
            (IdleKind::InputOnly, ext_idle_notification_v1::Event::Idled) => {
                let mut flag = self.input_is_idle;
                let mut count = self.input_idled;
                self.mark_idled("input-only", &mut flag, &mut count);
                self.input_is_idle = flag;
                self.input_idled = count;
            }
            (IdleKind::InputOnly, ext_idle_notification_v1::Event::Resumed) => {
                let mut flag = self.input_is_idle;
                let mut count = self.input_resumed;
                self.mark_resumed("input-only", &mut flag, &mut count);
                self.input_is_idle = flag;
                self.input_resumed = count;
            }
            _ => {}
        }
    }
}

#[derive(Default)]
pub struct LockAttemptRecord {
    pub locked: bool,
    pub finished: bool,
    pub duplicate_event: bool,
}

#[derive(Default)]
pub struct LockerClientState {
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shm: Option<wl_shm::WlShm>,
    pub seat_state: SeatState,
    pub lock_mgr: Option<ExtSessionLockManagerV1>,
    pub outputs: Vec<(u32, wl_output::WlOutput)>,
    pub attempts: Vec<LockAttemptRecord>,
    pub surface_configures: HashMap<usize, (u32, u32)>,
}

impl LockerClientState {
    pub fn alloc_attempt(&mut self) -> usize {
        let idx = self.attempts.len();
        self.attempts.push(LockAttemptRecord::default());
        idx
    }
}

delegate_dispatch!(LockerClientState: [wl_registry::WlRegistry: ()] => EventRouter);
delegate_dispatch!(LockerClientState: [wl_seat::WlSeat: ()] => EventRouter);
delegate_dispatch!(LockerClientState: [wl_keyboard::WlKeyboard: ()] => EventRouter);
delegate_dispatch!(LockerClientState: [wl_pointer::WlPointer: ()] => EventRouter);
delegate_dispatch!(LockerClientState: [ExtSessionLockV1: usize] => EventRouter);
delegate_dispatch!(LockerClientState: [ExtSessionLockSurfaceV1: usize] => EventRouter);
delegate_noop!(LockerClientState: ignore wl_compositor::WlCompositor);
delegate_noop!(LockerClientState: ignore wl_surface::WlSurface);
delegate_noop!(LockerClientState: ignore wl_shm::WlShm);
delegate_noop!(LockerClientState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(LockerClientState: ignore wl_buffer::WlBuffer);
delegate_noop!(LockerClientState: ignore wl_output::WlOutput);
delegate_noop!(LockerClientState: ignore ExtSessionLockManagerV1);

impl ClientEvent<wl_registry::WlRegistry> for LockerClientState {
    fn on_event(
        &mut self,
        event: wl_registry::Event,
        (reg, _, qh): (&wl_registry::WlRegistry, &(), &QueueHandle<Self>),
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_shm" => self.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "wl_seat" => self.seat_state.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "ext_session_lock_manager_v1" => {
                    self.lock_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => self
                    .outputs
                    .push((name, reg.bind(name, version.min(4), qh, ()))),
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => self.outputs.retain(|(n, _)| *n != name),
            _ => {}
        }
    }
}

impl ClientEvent<wl_seat::WlSeat> for LockerClientState {
    fn on_event(
        &mut self,
        event: wl_seat::Event,
        (seat, _, qh): (&wl_seat::WlSeat, &(), &QueueHandle<Self>),
    ) {
        self.seat_state.on_seat_event(seat, event, qh);
    }
}

impl ClientEvent<wl_keyboard::WlKeyboard> for LockerClientState {
    fn on_event(
        &mut self,
        event: wl_keyboard::Event,
        _: (&wl_keyboard::WlKeyboard, &(), &QueueHandle<Self>),
    ) {
        self.seat_state.on_key_event(event);
    }
}

impl ClientEvent<wl_pointer::WlPointer> for LockerClientState {
    fn on_event(
        &mut self,
        event: wl_pointer::Event,
        _: (&wl_pointer::WlPointer, &(), &QueueHandle<Self>),
    ) {
        self.seat_state.on_pointer_event(event);
    }
}

impl ClientEvent<ExtSessionLockV1, usize> for LockerClientState {
    fn on_event(
        &mut self,
        event: ext_session_lock_v1::Event,
        (_, &slot, _): (&ExtSessionLockV1, &usize, &QueueHandle<Self>),
    ) {
        let Some(rec) = self.attempts.get_mut(slot) else {
            return;
        };
        match event {
            ext_session_lock_v1::Event::Locked => {
                rec.duplicate_event |= rec.locked || rec.finished;
                rec.locked = true;
            }
            ext_session_lock_v1::Event::Finished => {
                rec.duplicate_event |= rec.finished;
                rec.finished = true;
            }
            _ => {}
        }
    }
}

impl ClientEvent<ExtSessionLockSurfaceV1, usize> for LockerClientState {
    fn on_event(
        &mut self,
        event: ext_session_lock_surface_v1::Event,
        (surf, &slot, _): (&ExtSessionLockSurfaceV1, &usize, &QueueHandle<Self>),
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            surf.ack_configure(serial);
            self.surface_configures.insert(slot, (width, height));
        }
    }
}

pub struct Peer<S> {
    pub conn: Connection,
    pub queue: EventQueue<S>,
    pub _registry: wl_registry::WlRegistry,
    pub state: S,
}

impl<S: Default + Dispatch<wl_registry::WlRegistry, ()> + 'static> Peer<S> {
    pub fn connect(
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
    ) -> Result<Self, String> {
        let conn = connect_pair(display, ClientState::default())?;
        let queue = conn.new_event_queue::<S>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut peer = Self {
            conn,
            queue,
            _registry: registry,
            state: S::default(),
        };
        peer.pump(display, comp_state)?;
        Ok(peer)
    }

    pub fn pump(
        &mut self,
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
    ) -> Result<(), String> {
        pump_queue(
            &self.conn,
            &mut self.queue,
            &mut self.state,
            (display, comp_state),
        )
    }
}
