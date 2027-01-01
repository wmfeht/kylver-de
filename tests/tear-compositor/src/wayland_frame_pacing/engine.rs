// SPDX-License-Identifier: MIT

use std::{
    collections::{HashSet, VecDeque},
    fs::File,
    io::{ErrorKind, Write},
    os::fd::AsFd,
    os::unix::net::UnixStream,
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_compositor::{
    frame_pacing::{active_fifo_barrier_id_from_states, commit_timing_latch_cutoff},
    monitors::MonitorConfigStore,
    night_light::NightLightManager,
    presentation::{PendingPresentationFeedbacks, current_clock_duration},
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Size, WindowId};
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::{
    reexports::wayland_server::{
        Client as ServerClient, Display, Resource, backend::ObjectId,
        protocol::wl_surface::WlSurface as ServerSurface,
    },
    wayland::compositor::{Barrier, add_blocker, with_states},
};
use wayland_client::{
    Connection, EventQueue, QueueHandle,
    backend::{WaylandError, protocol::ProtocolError},
    delegate_dispatch, delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_output::WlOutput,
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_subcompositor::WlSubcompositor,
        wl_subsurface::WlSubsurface,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::{
    ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::ExtSessionLockManagerV1,
        ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
        ext_session_lock_v1::{self, ExtSessionLockV1},
    },
    wp::{
        commit_timing::v1::client::{
            wp_commit_timer_v1::WpCommitTimerV1,
            wp_commit_timing_manager_v1::WpCommitTimingManagerV1,
        },
        fifo::v1::client::{wp_fifo_manager_v1::WpFifoManagerV1, wp_fifo_v1::WpFifoV1},
        presentation_time::client::{
            wp_presentation::WpPresentation, wp_presentation_feedback::WpPresentationFeedback,
        },
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    },
};

use crate::wayland_output_color::wire::{
    HandleEvent as HandlePacingEvent, TestDispatch as PacingDispatch,
};

use super::{FramePacingAction, FramePacingSnap};

const BUF_W: i32 = 32;
const BUF_H: i32 = 32;
const MAX_STALE_SNAPSHOTS: usize = 8;

#[derive(Default)]
pub(super) struct PacingClientData {
    pub(super) compositor: Option<WlCompositor>,
    pub(super) shm: Option<WlShm>,
    pub(super) wm_base: Option<XdgWmBase>,
    pub(super) subcompositor: Option<WlSubcompositor>,
    pub(super) output: Option<WlOutput>,
    pub(super) fifo_mgr: Option<WpFifoManagerV1>,
    pub(super) commit_timing_mgr: Option<WpCommitTimingManagerV1>,
    pub(super) presentation: Option<WpPresentation>,
    pub(super) lock_mgr: Option<ExtSessionLockManagerV1>,
    pub(super) lock_confirmed: bool,
    pub(super) lock_finished: bool,
    pub(super) fifo_version: Option<u32>,
    pub(super) commit_timing_version: Option<u32>,
}

delegate_dispatch!(PacingClientData: [WlRegistry: ()] => PacingDispatch);
delegate_dispatch!(PacingClientData: [XdgWmBase: ()] => PacingDispatch);
delegate_dispatch!(PacingClientData: [XdgSurface: ()] => PacingDispatch);
delegate_dispatch!(PacingClientData: [ExtSessionLockV1: ()] => PacingDispatch);
delegate_dispatch!(PacingClientData: [ExtSessionLockSurfaceV1: ()] => PacingDispatch);
delegate_noop!(PacingClientData: ignore WlCompositor);
delegate_noop!(PacingClientData: ignore WlSubcompositor);
delegate_noop!(PacingClientData: ignore WlSubsurface);
delegate_noop!(PacingClientData: ignore WlShm);
delegate_noop!(PacingClientData: ignore WlShmPool);
delegate_noop!(PacingClientData: ignore WlBuffer);
delegate_noop!(PacingClientData: ignore WlSurface);
delegate_noop!(PacingClientData: ignore WlOutput);
delegate_noop!(PacingClientData: ignore XdgToplevel);
delegate_noop!(PacingClientData: ignore WpFifoManagerV1);
delegate_noop!(PacingClientData: ignore WpFifoV1);
delegate_noop!(PacingClientData: ignore WpCommitTimingManagerV1);
delegate_noop!(PacingClientData: ignore WpCommitTimerV1);
delegate_noop!(PacingClientData: ignore WpPresentation);
delegate_noop!(PacingClientData: ignore WpPresentationFeedback);
delegate_noop!(PacingClientData: ignore ExtSessionLockManagerV1);

impl HandlePacingEvent<WlRegistry> for PacingClientData {
    fn handle(
        &mut self,
        ev: wl_registry::Event,
        (): &(),
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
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
            "xdg_wm_base" => self.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
            "wl_subcompositor" => self.subcompositor = Some(reg.bind(name, version.min(1), qh, ())),
            "wl_output" => self.output = Some(reg.bind(name, version.min(4), qh, ())),
            "wp_fifo_manager_v1" => {
                self.fifo_version = Some(version);
                self.fifo_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wp_commit_timing_manager_v1" => {
                self.commit_timing_version = Some(version);
                self.commit_timing_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "wp_presentation" => self.presentation = Some(reg.bind(name, version.min(2), qh, ())),
            "ext_session_lock_manager_v1" => {
                self.lock_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            _ => {}
        }
    }
}

impl HandlePacingEvent<XdgWmBase> for PacingClientData {
    fn handle(
        &mut self,
        ev: xdg_wm_base::Event,
        (): &(),
        (wm, _): (&XdgWmBase, &QueueHandle<Self>),
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl HandlePacingEvent<XdgSurface> for PacingClientData {
    fn handle(
        &mut self,
        ev: xdg_surface::Event,
        (): &(),
        (xdg, _): (&XdgSurface, &QueueHandle<Self>),
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            xdg.ack_configure(serial);
        }
    }
}

impl HandlePacingEvent<ExtSessionLockV1> for PacingClientData {
    fn handle(
        &mut self,
        ev: ext_session_lock_v1::Event,
        (): &(),
        (_lock, _): (&ExtSessionLockV1, &QueueHandle<Self>),
    ) {
        match ev {
            ext_session_lock_v1::Event::Locked => self.lock_confirmed = true,
            ext_session_lock_v1::Event::Finished => self.lock_finished = true,
            _ => {}
        }
    }
}

impl HandlePacingEvent<ExtSessionLockSurfaceV1> for PacingClientData {
    fn handle(
        &mut self,
        ev: ext_session_lock_surface_v1::Event,
        (): &(),
        (ls, _): (&ExtSessionLockSurfaceV1, &QueueHandle<Self>),
    ) {
        if let ext_session_lock_surface_v1::Event::Configure { serial, .. } = ev {
            ls.ack_configure(serial);
        }
    }
}

pub(super) struct ClientConn {
    pub(super) _server_client: ServerClient,
    pub(super) conn: Connection,
    pub(super) queue: EventQueue<PacingClientData>,
    pub(super) data: PacingClientData,
}

impl ClientConn {
    pub(super) fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        client_state: ClientState,
    ) -> Result<Self, String> {
        let (server_sock, client_sock) =
            UnixStream::pair().map_err(|e| format!("UnixStream::pair: {e}"))?;
        client_sock
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking: {e}"))?;
        let server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(client_state))
            .map_err(|e| format!("insert_client: {e}"))?;
        let conn = Connection::from_socket(client_sock).map_err(|e| format!("from_socket: {e}"))?;
        let mut queue = conn.new_event_queue::<PacingClientData>();
        let qh = queue.handle();
        let mut data = PacingClientData::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_client(display, state, &conn, &mut queue, &mut data);
        Ok(Self {
            _server_client: server_client,
            conn,
            queue,
            data,
        })
    }

    pub(super) fn qh(&self) -> QueueHandle<PacingClientData> {
        self.queue.handle()
    }

    pub(super) fn pump(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Option<ProtocolError> {
        pump_client(display, state, &self.conn, &mut self.queue, &mut self.data)
    }

    pub(super) fn make_buffer(&self) -> Result<(WlShmPool, WlBuffer, File), String> {
        let shm = self
            .data
            .shm
            .as_ref()
            .ok_or_else(|| "missing wl_shm".to_owned())?;
        create_shm_buffer(shm, &self.qh(), BUF_W, BUF_H)
    }
}

pub(super) fn new_compositor(name: &str) -> Result<(Display<KylverState>, KylverState), String> {
    let display: Display<KylverState> =
        Display::new().map_err(|e| format!("Display::new failed: {e}"))?;
    let mut state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .map_err(|e| format!("KylverState::new failed: {e}"))?;
    state.monitor_store = MonitorConfigStore::in_memory();
    state.night_light = NightLightManager::in_memory();
    Ok((display, state))
}

fn allow_would_block<T>(res: Result<T, WaylandError>) -> Result<(), WaylandError> {
    match res {
        Ok(_) => Ok(()),
        Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(e),
    }
}

pub(super) fn pump_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<PacingClientData>,
    data: &mut PacingClientData,
) -> Option<ProtocolError> {
    for _ in 0..5 {
        let _ = allow_would_block(conn.flush());
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        if let Some(guard) = queue.prepare_read() {
            let _ = allow_would_block(guard.read());
        }
        let _ = queue.dispatch_pending(data);
        if let Some(err) = conn.protocol_error() {
            return Some(err);
        }
    }
    conn.protocol_error()
}

pub(super) fn create_shm_buffer(
    shm: &WlShm,
    qh: &QueueHandle<PacingClientData>,
    w: i32,
    h: i32,
) -> Result<(WlShmPool, WlBuffer, File), String> {
    let byte_len = (w * h * 4) as usize;
    let fd = memfd_create("kylver-tear-fp-shm", MemfdFlags::CLOEXEC)
        .map_err(|e| format!("memfd_create: {e}"))?;
    let mut file = File::from(fd);
    file.write_all(&vec![0x80u8; byte_len])
        .map_err(|e| format!("write shm: {e}"))?;
    let pool = shm.create_pool(file.as_fd(), byte_len as i32, qh, ());
    let buf = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
    Ok((pool, buf, file))
}

pub(super) fn split_clock_wire(dur: Duration) -> (u32, u32, u32) {
    let sec = dur.as_secs();
    ((sec >> 32) as u32, sec as u32, dur.subsec_nanos())
}

pub(super) fn commit_buffer(surface: &WlSurface, buf: &WlBuffer) {
    surface.attach(Some(buf), 0, 0);
    surface.damage_buffer(0, 0, BUF_W, BUF_H);
    surface.commit();
}

pub(super) fn map_window(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client: &mut ClientConn,
) -> Result<(WlSurface, XdgSurface, XdgToplevel, ServerSurface, WindowId), String> {
    let comp = client
        .data
        .compositor
        .clone()
        .ok_or_else(|| "missing wl_compositor".to_owned())?;
    let wm = client
        .data
        .wm_base
        .clone()
        .ok_or_else(|| "missing xdg_wm_base".to_owned())?;
    let known: HashSet<WindowId> = state.windows.keys().copied().collect();
    let qh = client.qh();
    let surface = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    surface.commit();
    if let Some(err) = client.pump(display, state) {
        return Err(format!("initial commit protocol error: {err:?}"));
    }

    let (pool, buf, _file) = client.make_buffer()?;
    commit_buffer(&surface, &buf);
    if let Some(err) = client.pump(display, state) {
        buf.destroy();
        pool.destroy();
        return Err(format!("map commit protocol error: {err:?}"));
    }
    buf.destroy();
    pool.destroy();
    let _ = client.pump(display, state);

    let win_id = state
        .windows
        .keys()
        .copied()
        .find(|id| !known.contains(id))
        .ok_or_else(|| "mapped window not registered in KylverState".to_owned())?;
    let server_surface = state
        .windows
        .get(&win_id)
        .and_then(|w| w.wl_surface())
        .ok_or_else(|| "missing server WlSurface for mapped window".to_owned())?;
    Ok((surface, xdg, toplevel, server_surface, win_id))
}

struct QueuedCommit {
    wait_fifo: Option<u64>,
    set_fifo: Option<u64>,
    timer_target: Option<Duration>,
    timer_released: bool,
    acquire: Option<Barrier>,
    acquire_signaled: bool,
    unmap: bool,
    has_new_buffer: bool,
}

struct SurfaceSlot {
    surface: WlSurface,
    xdg: XdgSurface,
    toplevel: XdgToplevel,
    _pool: WlShmPool,
    buffer: WlBuffer,
    _backing: File,
    fifo: Option<WpFifoV1>,
    timer: Option<WpCommitTimerV1>,
    server_surface: ServerSurface,
    win_id: WindowId,
    base_commit_seq: u64,
    applied_buffer_delta: u64,
    mapped: bool,
    pending_fifo_set: bool,
    pending_fifo_wait: bool,
    pending_timer_ts: Option<Duration>,
    pending_acquire: Option<Barrier>,
    active_fifo: Option<u64>,
    active_fifo_id_seen: Option<u64>,
    active_fifo_tearing_deadline: Option<Instant>,
    last_fifo_token: Option<u64>,
    pending_queue: VecDeque<QueuedCommit>,
}

impl SurfaceSlot {
    fn destroy_proxies(self) {
        if let Some(f) = self.fifo {
            f.destroy();
        }
        if let Some(t) = self.timer {
            t.destroy();
        }
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
        self.buffer.destroy();
        self._pool.destroy();
    }
}

pub(super) struct FramePacingEngine {
    display: Display<KylverState>,
    state: KylverState,
    primary: ClientConn,
    secondary: Option<ClientConn>,
    slots: [Option<SurfaceSlot>; 3],
    workspace_hidden: bool,
    next_token: u64,
    signaled_tokens: HashSet<u64>,
    stale_snapshots: VecDeque<Vec<(ObjectId, u64)>>,
    sim_clock: Duration,
    applied_buffer_commits: u64,
}

impl FramePacingEngine {
    pub(super) fn new() -> Result<Self, String> {
        let (mut display, mut state) = new_compositor("kylver-tear-frame-pacing")?;
        let primary = ClientConn::connect(&mut display, &mut state, ClientState::default())?;
        let secondary = ClientConn::connect(&mut display, &mut state, ClientState::default())?;
        if primary.data.fifo_mgr.is_none() || primary.data.commit_timing_mgr.is_none() {
            return Err("frame pacing globals missing from registry".to_owned());
        }
        let sim_clock = current_clock_duration(state.presentation_clock_id());
        let mut engine = Self {
            display,
            state,
            primary,
            secondary: Some(secondary),
            slots: [None, None, None],
            workspace_hidden: false,
            next_token: 1,
            signaled_tokens: HashSet::new(),
            stale_snapshots: VecDeque::new(),
            sim_clock,
            applied_buffer_commits: 0,
        };
        engine.create_slot(0)?;
        engine.create_slot(1)?;
        engine.create_slot(2)?;
        Ok(engine)
    }

    fn alloc_token(&mut self) -> u64 {
        let t = self.next_token;
        self.next_token += 1;
        t
    }

    fn client_for_slot_mut(&mut self, slot: usize) -> Option<&mut ClientConn> {
        if slot == 2 {
            self.secondary.as_mut()
        } else {
            Some(&mut self.primary)
        }
    }

    fn pump_all(&mut self) -> Result<(), (String, String)> {
        if let Some(err) = self.primary.pump(&mut self.display, &mut self.state) {
            return Err((
                "primary-protocol-error".to_owned(),
                format!("unexpected primary error: {err:?}"),
            ));
        }
        if let Some(sec) = self.secondary.as_mut()
            && let Some(err) = sec.pump(&mut self.display, &mut self.state)
        {
            return Err((
                "secondary-protocol-error".to_owned(),
                format!("unexpected secondary error: {err:?}"),
            ));
        }
        Ok(())
    }

    fn create_slot(&mut self, idx: usize) -> Result<(), String> {
        let (surface, xdg, toplevel, server_surface, win_id, pool, buffer, backing) = {
            let client = if idx == 2 {
                self.secondary
                    .as_mut()
                    .ok_or_else(|| "secondary client disconnected".to_owned())?
            } else {
                &mut self.primary
            };
            let (surface, xdg, toplevel, server_surface, win_id) =
                map_window(&mut self.display, &mut self.state, client)?;
            let (pool, buffer, backing) = client.make_buffer()?;
            (
                surface,
                xdg,
                toplevel,
                server_surface,
                win_id,
                pool,
                buffer,
                backing,
            )
        };
        let base_commit_seq = self.state.window_surface_commit_seq(win_id).unwrap_or(0);
        self.slots[idx] = Some(SurfaceSlot {
            surface,
            xdg,
            toplevel,
            _pool: pool,
            buffer,
            _backing: backing,
            fifo: None,
            timer: None,
            server_surface,
            win_id,
            base_commit_seq,
            applied_buffer_delta: 0,
            mapped: true,
            pending_fifo_set: false,
            pending_fifo_wait: false,
            pending_timer_ts: None,
            pending_acquire: None,
            active_fifo: None,
            active_fifo_id_seen: None,
            active_fifo_tearing_deadline: None,
            last_fifo_token: None,
            pending_queue: VecDeque::new(),
        });
        Ok(())
    }

    pub(super) fn snap(&self) -> FramePacingSnap {
        FramePacingSnap {
            active_fifo_count: self.state.frame_pacing.active_fifo_count(),
            pending_timer_count: self.state.frame_pacing.pending_timer_count(),
            applied_buffer_commits: self.applied_buffer_commits,
            stale_snapshots: self.stale_snapshots.len(),
            secondary_connected: self.secondary.is_some(),
        }
    }

    pub(super) fn step(&mut self, action: FramePacingAction) -> Result<(), (String, String)> {
        match action {
            FramePacingAction::FifoSetBarrier { slot } => self.fifo_set(usize::from(slot))?,
            FramePacingAction::FifoWaitBarrier { slot } => self.fifo_wait(usize::from(slot))?,
            FramePacingAction::FifoDestroyReattach { slot } => {
                self.fifo_reattach(usize::from(slot))?;
            }
            FramePacingAction::TimerSetTimestamp { slot, offset_ms } => {
                self.timer_set(usize::from(slot), offset_ms)?;
            }
            FramePacingAction::TimerDestroyReattach { slot } => {
                self.timer_reattach(usize::from(slot))?;
            }
            FramePacingAction::AttachAcquireBlocker { slot } => {
                self.attach_acquire(usize::from(slot));
            }
            FramePacingAction::SignalAcquireBlocker { slot } => {
                self.signal_acquire(usize::from(slot))?;
            }
            FramePacingAction::Commit {
                slot,
                new_buffer,
                unmap,
            } => self.commit(usize::from(slot), new_buffer, unmap)?,
            FramePacingAction::CaptureSnapshot => self.capture_snapshot(),
            FramePacingAction::PresentSnapshot {
                stale_index,
                async_flip,
                interval_ms,
            } => self.present_snapshot(stale_index, async_flip, interval_ms)?,
            FramePacingAction::HeadlessVblankTick => self.headless_vblank_tick()?,
            FramePacingAction::AdvanceFallbackPast1s => self.advance_fallback_past_1s()?,
            FramePacingAction::PollTimers {
                advance_ms,
                fixed_vblank_extra_ms,
            } => self.poll_timers(advance_ms, fixed_vblank_extra_ms)?,
            FramePacingAction::ToggleWorkspaceHidden(hidden) => self.toggle_hidden(hidden),
            FramePacingAction::PollOutputUnavailable => self.poll_output_unavailable()?,
            FramePacingAction::ClearAllDpmsOff => self.clear_all_dpms_off()?,
            FramePacingAction::FlushPendingCleared => self.flush_pending_cleared()?,
            FramePacingAction::RecreateOrDestroySlot { slot } => {
                self.recreate_or_destroy_slot(usize::from(slot))?;
            }
            FramePacingAction::ToggleSecondaryClient => self.toggle_secondary_client()?,
            FramePacingAction::RunProbe(_) => {}
        }
        self.verify_invariants()
    }

    fn ensure_fifo(&mut self, idx: usize) -> Result<(), (String, String)> {
        if self.slots[idx].as_ref().is_none_or(|s| s.fifo.is_some()) {
            return Ok(());
        }
        let surface = self.slots[idx].as_ref().expect("checked").surface.clone();
        let client = self
            .client_for_slot_mut(idx)
            .ok_or_else(|| ("slot-client".to_owned(), "client disconnected".to_owned()))?;
        let mgr = client.data.fifo_mgr.clone().expect("fifo_mgr");
        let fifo = mgr.get_fifo(&surface, &client.qh(), ());
        if let Some(s) = self.slots[idx].as_mut() {
            s.fifo = Some(fifo);
        }
        self.pump_all()
    }

    fn ensure_timer(&mut self, idx: usize) -> Result<(), (String, String)> {
        if self.slots[idx].as_ref().is_none_or(|s| s.timer.is_some()) {
            return Ok(());
        }
        let surface = self.slots[idx].as_ref().expect("checked").surface.clone();
        let client = self
            .client_for_slot_mut(idx)
            .ok_or_else(|| ("slot-client".to_owned(), "client disconnected".to_owned()))?;
        let mgr = client.data.commit_timing_mgr.clone().expect("ct_mgr");
        let timer = mgr.get_timer(&surface, &client.qh(), ());
        if let Some(s) = self.slots[idx].as_mut() {
            s.timer = Some(timer);
        }
        self.pump_all()
    }

    fn fifo_set(&mut self, idx: usize) -> Result<(), (String, String)> {
        if self.slots[idx].is_none() {
            return Ok(());
        }
        self.ensure_fifo(idx)?;
        if let Some(s) = self.slots[idx].as_mut() {
            s.fifo.as_ref().expect("fifo").set_barrier();
            s.pending_fifo_set = true;
        }
        self.pump_all()
    }

    fn fifo_wait(&mut self, idx: usize) -> Result<(), (String, String)> {
        if self.slots[idx].is_none() {
            return Ok(());
        }
        self.ensure_fifo(idx)?;
        if let Some(s) = self.slots[idx].as_mut() {
            s.fifo.as_ref().expect("fifo").wait_barrier();
            s.pending_fifo_wait = true;
        }
        self.pump_all()
    }

    fn fifo_reattach(&mut self, idx: usize) -> Result<(), (String, String)> {
        if self.slots[idx].is_none() {
            return Ok(());
        }
        if let Some(f) = self.slots[idx].as_mut().and_then(|s| s.fifo.take()) {
            f.destroy();
            self.pump_all()?;
        }
        self.ensure_fifo(idx)
    }

    fn timer_set(&mut self, idx: usize, offset_ms: i64) -> Result<(), (String, String)> {
        let Some(s) = self.slots[idx].as_ref() else {
            return Ok(());
        };
        if s.pending_timer_ts.is_some() {
            return Ok(());
        }
        self.ensure_timer(idx)?;
        let real_now = current_clock_duration(self.state.presentation_clock_id());
        let target = if offset_ms < 0 {
            real_now.saturating_sub(Duration::from_millis((-offset_ms) as u64))
        } else {
            self.sim_clock = self.sim_clock.max(real_now);
            self.sim_clock + Duration::from_millis(offset_ms as u64)
        };
        let (hi, lo, ns) = split_clock_wire(target);
        if let Some(s) = self.slots[idx].as_mut() {
            s.timer.as_ref().expect("timer").set_timestamp(hi, lo, ns);
            s.pending_timer_ts = Some(target);
        }
        self.pump_all()
    }

    fn timer_reattach(&mut self, idx: usize) -> Result<(), (String, String)> {
        if self.slots[idx].is_none() {
            return Ok(());
        }
        if let Some(t) = self.slots[idx].as_mut().and_then(|s| s.timer.take()) {
            t.destroy();
            self.pump_all()?;
        }
        self.ensure_timer(idx)
    }

    fn attach_acquire(&mut self, idx: usize) {
        if let Some(s) = self.slots[idx].as_mut()
            && s.pending_acquire.is_none()
        {
            s.pending_acquire = Some(Barrier::new(false));
        }
    }

    fn signal_acquire(&mut self, idx: usize) -> Result<(), (String, String)> {
        let Some(s) = self.slots[idx].as_mut() else {
            return Ok(());
        };
        let target = s
            .pending_queue
            .iter_mut()
            .find(|c| c.acquire.is_some() && !c.acquire_signaled);
        let Some(commit) = target else {
            return Ok(());
        };
        let barrier = commit.acquire.clone().expect("acquire");
        commit.acquire_signaled = true;
        barrier.signal();
        let dh = self.display.handle();
        if let Some(cli) = s.server_surface.client()
            && let Some(cs) = cli.get_data::<ClientState>()
        {
            cs.compositor_state.blocker_cleared(&mut self.state, &dh);
        }
        self.pump_all()?;
        self.settle_queues();
        Ok(())
    }

    fn commit(
        &mut self,
        idx: usize,
        new_buffer: bool,
        unmap: bool,
    ) -> Result<(), (String, String)> {
        if self.slots[idx].is_none() {
            return Ok(());
        }
        let real_now = current_clock_duration(self.state.presentation_clock_id());
        let set_tok = if self.slots[idx].as_ref().expect("slot").pending_fifo_set {
            Some(self.alloc_token())
        } else {
            None
        };
        let s = self.slots[idx].as_mut().expect("slot");
        let acquire = s.pending_acquire.take();
        if let Some(ref barrier) = acquire {
            add_blocker(&s.server_surface, barrier.clone());
        }
        let wait_tok = if s.pending_fifo_wait {
            s.last_fifo_token.take()
        } else {
            None
        };
        if let Some(tok) = set_tok {
            s.last_fifo_token = Some(tok);
        }
        let raw_timer = s.pending_timer_ts.take();
        let timer_target = raw_timer.filter(|&t| t > real_now);
        s.pending_fifo_set = false;
        s.pending_fifo_wait = false;

        let effective_new_buf = new_buffer && !unmap;
        if unmap {
            s.surface.attach(None, 0, 0);
            s.surface.commit();
        } else if effective_new_buf {
            commit_buffer(&s.surface, &s.buffer);
        } else {
            s.surface.commit();
        }
        s.pending_queue.push_back(QueuedCommit {
            wait_fifo: wait_tok,
            set_fifo: set_tok,
            timer_target,
            timer_released: timer_target.is_none(),
            acquire,
            acquire_signaled: false,
            unmap,
            has_new_buffer: effective_new_buf,
        });
        self.pump_all()?;
        self.settle_queues();
        Ok(())
    }

    fn capture_snapshot(&mut self) {
        let mut batch = PendingPresentationFeedbacks::collect_visible(&self.state, false, false);
        let barriers = batch.take_fifo_barriers();
        if self.stale_snapshots.len() >= MAX_STALE_SNAPSHOTS {
            self.stale_snapshots.pop_front();
        }
        self.stale_snapshots.push_back(barriers);
    }

    fn present_snapshot(
        &mut self,
        stale_index: Option<u8>,
        async_flip: bool,
        interval_ms: u32,
    ) -> Result<(), (String, String)> {
        let barriers = match stale_index {
            Some(idx) if !self.stale_snapshots.is_empty() => {
                let i = usize::from(idx) % self.stale_snapshots.len();
                self.stale_snapshots.remove(i).unwrap_or_default()
            }
            _ => {
                let mut batch = PendingPresentationFeedbacks::collect_visible(
                    &self.state,
                    async_flip,
                    async_flip,
                );
                batch.take_fifo_barriers()
            }
        };
        let effective_interval = if async_flip && interval_ms > 0 {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(u64::from(interval_ms))
        };
        let call_now = Instant::now();
        let dh = self.display.handle();
        self.state
            .on_frame_presented_fifo(async_flip, effective_interval, barriers.clone(), &dh);
        for (oid, bid) in barriers {
            self.apply_shadow_present(&oid, bid, async_flip, effective_interval, call_now);
        }
        self.pump_all()?;
        self.settle_queues();
        Ok(())
    }

    fn apply_shadow_present(
        &mut self,
        oid: &ObjectId,
        bid: u64,
        async_flip: bool,
        interval: Duration,
        call_now: Instant,
    ) {
        for s in self.slots.iter_mut().flatten() {
            if s.server_surface.id() != *oid || s.active_fifo_id_seen != Some(bid) {
                continue;
            }
            if async_flip {
                s.active_fifo_tearing_deadline
                    .get_or_insert(call_now + interval);
            } else if let Some(tok) = s.active_fifo.take() {
                self.signaled_tokens.insert(tok);
                s.active_fifo_id_seen = None;
                s.active_fifo_tearing_deadline = None;
            }
        }
    }

    fn headless_vblank_tick(&mut self) -> Result<(), (String, String)> {
        let now = Instant::now();
        let dh = self.display.handle();
        self.state.on_headless_vblank_tick(now, &dh);
        for s in self.slots.iter_mut().flatten() {
            let live_wid = self.state.windows.iter().find_map(|(&id, w)| {
                w.wl_surface()
                    .is_some_and(|ws| ws.id() == s.server_surface.id())
                    .then_some(id)
            });
            let visible = live_wid.map_or(!self.state.core.is_locked(), |id| {
                self.state.is_window_visible(id)
            });
            if visible && let Some(tok) = s.active_fifo.take() {
                self.signaled_tokens.insert(tok);
                s.active_fifo_id_seen = None;
                s.active_fifo_tearing_deadline = None;
            }
        }
        self.release_expired_tearing_and_timers(
            now,
            current_clock_duration(self.state.presentation_clock_id()),
        );
        self.pump_all()?;
        self.settle_queues();
        Ok(())
    }

    fn advance_fallback_past_1s(&mut self) -> Result<(), (String, String)> {
        let future_now = Instant::now() + Duration::from_millis(1_100);
        let clock_now = current_clock_duration(self.state.presentation_clock_id());
        let dh = self.display.handle();
        self.state
            .poll_frame_pacing_with_cutoff(future_now, clock_now, true, |_| clock_now, &dh);
        self.clear_all_shadow_fifo();
        self.release_expired_tearing_and_timers(future_now, clock_now);
        self.pump_all()?;
        self.settle_queues();
        Ok(())
    }

    fn poll_timers(
        &mut self,
        advance_ms: u32,
        fixed_vblank_extra_ms: u32,
    ) -> Result<(), (String, String)> {
        let real_now = current_clock_duration(self.state.presentation_clock_id());
        self.sim_clock =
            self.sim_clock.max(real_now) + Duration::from_millis(u64::from(advance_ms));
        let next_vblank = (fixed_vblank_extra_ms > 0)
            .then(|| self.sim_clock + Duration::from_millis(u64::from(fixed_vblank_extra_ms)));
        let cutoff = commit_timing_latch_cutoff(self.sim_clock, next_vblank, false);
        let now = Instant::now();
        let dh = self.display.handle();
        self.state
            .poll_frame_pacing_with_cutoff(now, cutoff, true, |_| cutoff, &dh);
        self.release_expired_tearing_and_timers(now, cutoff);
        self.pump_all()?;
        self.settle_queues();
        Ok(())
    }

    fn release_expired_tearing_and_timers(&mut self, now: Instant, cutoff: Duration) {
        for s in self.slots.iter_mut().flatten() {
            if let Some(deadline) = s.active_fifo_tearing_deadline
                && now >= deadline
                && let Some(tok) = s.active_fifo.take()
            {
                self.signaled_tokens.insert(tok);
                s.active_fifo_id_seen = None;
                s.active_fifo_tearing_deadline = None;
            }
            for c in &mut s.pending_queue {
                if let Some(target) = c.timer_target
                    && target <= cutoff
                {
                    c.timer_released = true;
                }
            }
        }
    }

    fn toggle_hidden(&mut self, hidden: bool) {
        if self.workspace_hidden == hidden {
            return;
        }
        self.workspace_hidden = hidden;
        self.state
            .dispatch(Action::SwitchWorkspace(if hidden { 2 } else { 1 }));
        self.state
            .reconciler
            .reconcile_with_animations(&self.state.core, 1.0, false);
    }

    fn poll_output_unavailable(&mut self) -> Result<(), (String, String)> {
        let now = Instant::now();
        let clock_now = current_clock_duration(self.state.presentation_clock_id());
        let dh = self.display.handle();
        self.state
            .poll_frame_pacing_with_cutoff(now, clock_now, false, |_| clock_now, &dh);
        self.clear_all_shadow_fifo();
        self.release_expired_tearing_and_timers(now, clock_now);
        self.pump_all()?;
        self.settle_queues();
        Ok(())
    }

    fn clear_all_dpms_off(&mut self) -> Result<(), (String, String)> {
        let dh = self.display.handle();
        self.state.clear_all_fifo_barriers(&dh);
        self.clear_all_shadow_fifo();
        self.pump_all()?;
        self.settle_queues();
        Ok(())
    }

    fn flush_pending_cleared(&mut self) -> Result<(), (String, String)> {
        let dh = self.display.handle();
        self.state.flush_pending_frame_pacing_blocker_cleared(&dh);
        if self.state.frame_pacing.has_pending_cleared_clients() {
            return Err((
                "pending-cleared-not-drained".to_owned(),
                "has_pending_cleared_clients remained true after flush".to_owned(),
            ));
        }
        self.pump_all()?;
        self.settle_queues();
        Ok(())
    }

    fn clear_all_shadow_fifo(&mut self) {
        for s in self.slots.iter_mut().flatten() {
            if let Some(tok) = s.active_fifo.take() {
                self.signaled_tokens.insert(tok);
                s.active_fifo_id_seen = None;
                s.active_fifo_tearing_deadline = None;
            }
        }
    }

    fn destroy_slot(&mut self, idx: usize) -> Result<(), (String, String)> {
        let Some(slot) = self.slots[idx].take() else {
            return Ok(());
        };
        if let Some(tok) = slot.active_fifo {
            self.signaled_tokens.insert(tok);
        }
        for c in &slot.pending_queue {
            if let Some(tok) = c.set_fifo {
                self.signaled_tokens.insert(tok);
            }
        }
        slot.destroy_proxies();
        self.pump_all()
    }

    fn recreate_or_destroy_slot(&mut self, idx: usize) -> Result<(), (String, String)> {
        if self.slots[idx].is_some() {
            self.destroy_slot(idx)
        } else if idx != 2 || self.secondary.is_some() {
            self.create_slot(idx)
                .map_err(|e| ("recreate-slot".to_owned(), e))
        } else {
            Ok(())
        }
    }

    fn toggle_secondary_client(&mut self) -> Result<(), (String, String)> {
        if self.secondary.is_some() {
            if let Some(slot) = self.slots[2].take() {
                if let Some(tok) = slot.active_fifo {
                    self.signaled_tokens.insert(tok);
                }
                for c in &slot.pending_queue {
                    if let Some(tok) = c.set_fifo {
                        self.signaled_tokens.insert(tok);
                    }
                }
                drop(slot);
            }
            self.secondary = None;
            self.pump_all()?;
            self.settle_queues();
            Ok(())
        } else {
            let sec =
                ClientConn::connect(&mut self.display, &mut self.state, ClientState::default())
                    .map_err(|e| ("reconnect-secondary".to_owned(), e))?;
            self.secondary = Some(sec);
            self.create_slot(2)
                .map_err(|e| ("map-secondary".to_owned(), e))
        }
    }

    fn settle_queues(&mut self) {
        loop {
            let mut progressed = false;
            for idx in 0..3 {
                let Some(s) = self.slots[idx].as_mut() else {
                    continue;
                };
                let ready = s.pending_queue.front().is_some_and(|c| {
                    c.wait_fifo
                        .is_none_or(|tok| self.signaled_tokens.contains(&tok))
                        && (c.timer_target.is_none() || c.timer_released)
                        && (c.acquire.is_none() || c.acquire_signaled)
                });
                if !ready {
                    continue;
                }
                progressed = true;
                let c = s.pending_queue.pop_front().expect("checked front");
                if c.unmap {
                    if let Some(tok) = c.set_fifo {
                        self.signaled_tokens.insert(tok);
                    }
                    if let Some(prev) = s.active_fifo.take() {
                        self.signaled_tokens.insert(prev);
                    }
                    s.active_fifo_id_seen = None;
                    s.active_fifo_tearing_deadline = None;
                    s.applied_buffer_delta += 1;
                    s.mapped = false;
                    continue;
                }
                if let Some(new_tok) = c.set_fifo {
                    if let Some(prev) = s.active_fifo.replace(new_tok) {
                        self.signaled_tokens.insert(prev);
                    }
                    s.active_fifo_id_seen =
                        with_states(&s.server_surface, active_fifo_barrier_id_from_states);
                    s.active_fifo_tearing_deadline = None;
                }
                if c.has_new_buffer || c.set_fifo.is_some() {
                    s.applied_buffer_delta += 1;
                    self.applied_buffer_commits += 1;
                }
                if c.has_new_buffer {
                    if let Some(live_wid) = self.state.windows.iter().find_map(|(&id, w)| {
                        w.wl_surface()
                            .is_some_and(|ws| ws.id() == s.server_surface.id())
                            .then_some(id)
                    }) {
                        s.win_id = live_wid;
                    }
                    s.mapped = true;
                }
            }
            if !progressed {
                break;
            }
        }
    }

    fn verify_invariants(&self) -> Result<(), (String, String)> {
        let mut expected_fifo = 0usize;
        let mut expected_timers = 0usize;
        for (idx, maybe_slot) in self.slots.iter().enumerate() {
            let Some(s) = maybe_slot else {
                continue;
            };
            let actual_marker = with_states(&s.server_surface, active_fifo_barrier_id_from_states);
            if s.active_fifo.is_some() {
                expected_fifo += 1;
                if actual_marker.is_none() || actual_marker != s.active_fifo_id_seen {
                    return Err((
                        "fifo-active-marker-mismatch".to_owned(),
                        format!(
                            "slot {idx} has active shadow barrier {:?} (expected marker {:?}) but surface ActiveFifoBarrierId is {actual_marker:?}",
                            s.active_fifo, s.active_fifo_id_seen
                        ),
                    ));
                }
            } else if actual_marker.is_some() {
                return Err((
                    "fifo-stale-marker".to_owned(),
                    format!(
                        "slot {idx} has no active shadow barrier but ActiveFifoBarrierId is {actual_marker:?}"
                    ),
                ));
            }
            expected_timers += s
                .pending_queue
                .iter()
                .filter(|c| c.timer_target.is_some() && !c.timer_released)
                .count();
            if s.mapped
                && s.applied_buffer_delta > 0
                && self.state.windows.contains_key(&s.win_id)
                && let Some(actual_seq) = self.state.window_surface_commit_seq(s.win_id)
            {
                let expected_seq = s.base_commit_seq + s.applied_buffer_delta;
                if actual_seq != expected_seq {
                    return Err((
                        "commit-order-seq-mismatch".to_owned(),
                        format!(
                            "slot {idx} expected commit_seq={expected_seq} (base={} + delta={}), got {actual_seq}",
                            s.base_commit_seq, s.applied_buffer_delta
                        ),
                    ));
                }
            }
        }
        let actual_fifo = self.state.frame_pacing.active_fifo_count();
        if actual_fifo != expected_fifo {
            return Err((
                "active-fifo-count-mismatch".to_owned(),
                format!("active_fifo_count={actual_fifo} != expected={expected_fifo}"),
            ));
        }
        let actual_timers = self.state.frame_pacing.pending_timer_count();
        if actual_timers != expected_timers {
            return Err((
                "pending-timer-count-mismatch".to_owned(),
                format!("pending_timer_count={actual_timers} != expected={expected_timers}"),
            ));
        }
        if actual_timers == 0 {
            let heap_len = self.state.frame_pacing.timer_heap_len();
            if heap_len != 0 {
                return Err((
                    "timer-heap-not-cleared".to_owned(),
                    format!("timer_heap_len={heap_len} while pending_timer_count=0"),
                ));
            }
            let tracked = self.state.frame_pacing.tracked_timer_surface_count();
            if tracked != 0 {
                return Err((
                    "timer-surfaces-not-pruned".to_owned(),
                    format!("tracked_timer_surface_count={tracked} while pending_timer_count=0"),
                ));
            }
        }
        let clock_now = current_clock_duration(self.state.presentation_clock_id());
        let deadline = self
            .state
            .next_frame_pacing_deadline(Instant::now(), clock_now);
        if self.state.frame_pacing.has_pending_cleared_clients() {
            if deadline != Some(Duration::ZERO) {
                return Err((
                    "pending-cleared-deadline-mismatch".to_owned(),
                    format!(
                        "next_frame_pacing_deadline={deadline:?} while has_pending_cleared_clients=true"
                    ),
                ));
            }
        } else {
            let should_have_deadline = actual_fifo > 0 || actual_timers > 0;
            if deadline.is_some() != should_have_deadline {
                return Err((
                    "next-deadline-presence-mismatch".to_owned(),
                    format!(
                        "next_frame_pacing_deadline={deadline:?} while active_fifo={actual_fifo}, pending_timers={actual_timers}"
                    ),
                ));
            }
        }
        Ok(())
    }
}
