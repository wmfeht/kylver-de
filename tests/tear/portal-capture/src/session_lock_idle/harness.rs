// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use kylver_compositor::{
    LockerDecision, LockerSupervisorPolicy, LockerSupervisorTracker,
    dpms::{DpmsController, OutputPowerState},
    logind::{
        LidClosedPropertyChange, LogindBridge, LogindConfig, LogindEvent, SleepInhibitAction,
        SleepInhibitCoordinator, SleepInhibitState, parse_logind_lid_closed_properties_changed,
    },
    state::KylverState,
};
use kylver_core::{Action, DpmsMode, OutputId, SessionLockPhase, Size};
use serde::Serialize;
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    reexports::wayland_server::Display,
    utils::{Logical, Point},
};
use tear_host::Failure;
use tempfile::TempDir;
use wayland_client::protocol::wl_surface;
use wayland_protocols::{
    ext::{
        idle_notify::v1::client::ext_idle_notification_v1::ExtIdleNotificationV1,
        session_lock::v1::client::{
            ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
            ext_session_lock_v1::ExtSessionLockV1,
        },
    },
    wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    xdg::shell::client::{xdg_surface, xdg_toplevel},
};

use super::{
    actions::SessionLockIdleAction,
    clients::{AppClientState, IdleClientState, IdleKind, LockerClientState, Peer},
};
use kylver_tear_support::wayland::{
    OwnedShmBuffer, ShmSpec, create_owned_shm_buffer, init_headless_compositor,
    secondary_output_summary,
};

const IDLE_TIMEOUT_MS: u32 = 10_000;

struct AppWindow {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    buf: Option<OwnedShmBuffer>,
}

impl Drop for AppWindow {
    fn drop(&mut self) {
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

struct CommittedLockSurface {
    _role: ExtSessionLockSurfaceV1,
    _surface: wl_surface::WlSurface,
    _buf: OwnedShmBuffer,
}

struct LockerSlot {
    peer: Peer<LockerClientState>,
    held_lock: Option<(ExtSessionLockV1, usize)>,
    rejected_locks: Vec<(ExtSessionLockV1, usize)>,
    surfaces: HashMap<u32, CommittedLockSurface>,
    next_surface_slot: usize,
}

impl LockerSlot {
    fn new(
        display: &mut Display<KylverState>,
        comp_state: &mut KylverState,
    ) -> Result<Self, String> {
        let peer = Peer::connect(display, comp_state)?;
        Ok(Self {
            peer,
            held_lock: None,
            rejected_locks: Vec::new(),
            surfaces: HashMap::new(),
            next_surface_slot: 1,
        })
    }

    fn is_confirmed(&self) -> bool {
        self.held_lock
            .as_ref()
            .is_some_and(|(_, idx)| self.peer.state.attempts[*idx].locked)
    }

    fn first_duplicate_attempt(&self) -> Option<usize> {
        self.peer
            .state
            .attempts
            .iter()
            .position(|rec| rec.duplicate_event)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionLockIdleSnap {
    pub lock_phase: String,
    pub lock_secure: bool,
    pub dpms_on: bool,
    pub idle_inhibited: bool,
    pub standard_is_idle: bool,
    pub input_is_idle: bool,
    pub output_count: usize,
    pub sleep_state: String,
}

pub struct SessionLockIdleApp {
    _tmp: TempDir,
    display: Display<KylverState>,
    state: KylverState,
    app: Peer<AppClientState>,
    app_win: Option<AppWindow>,
    inhibitors: Vec<ZwpIdleInhibitorV1>,
    idle: Peer<IdleClientState>,
    _std_notif: ExtIdleNotificationV1,
    _inp_notif: ExtIdleNotificationV1,
    lockers: [LockerSlot; 2],
    secondary_output_id: Option<OutputId>,
    dpms: DpmsController,
    sleep_coord: SleepInhibitCoordinator,
    offline_logind: LogindBridge,
    supervisor: LockerSupervisorTracker,
    sim_child_pid: Option<u32>,
    sim_now: Instant,
    next_input_time_ms: u32,
    pub err: Option<(String, String)>,
}

impl SessionLockIdleApp {
    pub fn open() -> Result<Self, Failure> {
        let (mut display, mut state, tmp) =
            init_headless_compositor("kylver-tear-lock-idle", Size::new(640, 480))?;
        let mut app: Peer<AppClientState> = Peer::connect(&mut display, &mut state)
            .map_err(|e| Failure::assert("connect-app", e))?;
        let app_win = Self::create_app_window(&mut app, &mut display, &mut state)
            .map_err(|e| Failure::assert("open-app-win", e))?;
        let mut idle: Peer<IdleClientState> = Peer::connect(&mut display, &mut state)
            .map_err(|e| Failure::assert("connect-idle", e))?;
        let (std_notif, inp_notif) =
            Self::register_idle_notifs(&mut idle, &mut display, &mut state)
                .map_err(|e| Failure::assert("register-idle", e))?;
        let locker0 = LockerSlot::new(&mut display, &mut state)
            .map_err(|e| Failure::assert("connect-locker0", e))?;
        let locker1 = LockerSlot::new(&mut display, &mut state)
            .map_err(|e| Failure::assert("connect-locker1", e))?;
        let mut dpms = DpmsController::new();
        dpms.register_output("kylver-0", OutputPowerState::On);

        Ok(Self {
            _tmp: tmp,
            display,
            state,
            app,
            app_win: Some(app_win),
            inhibitors: Vec::new(),
            idle,
            _std_notif: std_notif,
            _inp_notif: inp_notif,
            lockers: [locker0, locker1],
            secondary_output_id: None,
            dpms,
            sleep_coord: SleepInhibitCoordinator::new(),
            offline_logind: LogindBridge::offline(LogindConfig::default()),
            supervisor: LockerSupervisorTracker::new(LockerSupervisorPolicy::default()),
            sim_child_pid: None,
            sim_now: Instant::now(),
            next_input_time_ms: 100,
            err: None,
        })
    }

    fn create_app_window(
        app: &mut Peer<AppClientState>,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Result<AppWindow, String> {
        let qh = app.queue.handle();
        let comp = app
            .state
            .compositor
            .clone()
            .ok_or_else(|| "wl_compositor missing".to_owned())?;
        let wm = app
            .state
            .wm_base
            .clone()
            .ok_or_else(|| "xdg_wm_base missing".to_owned())?;
        let shm = app
            .state
            .shm
            .clone()
            .ok_or_else(|| "wl_shm missing".to_owned())?;
        let surface = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title("tear-app".to_owned());
        surface.commit();
        app.pump(display, state)?;
        let buf = create_owned_shm_buffer(&shm, &qh, ShmSpec::argb(320, 240, [30, 80, 220, 255]))?;
        surface.attach(Some(&buf.buffer), 0, 0);
        surface.damage_buffer(0, 0, 320, 240);
        surface.commit();
        app.pump(display, state)?;
        Ok(AppWindow {
            surface,
            xdg,
            toplevel,
            buf: Some(buf),
        })
    }

    fn register_idle_notifs(
        idle: &mut Peer<IdleClientState>,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Result<(ExtIdleNotificationV1, ExtIdleNotificationV1), String> {
        let qh = idle.queue.handle();
        let notifier = idle
            .state
            .notifier
            .clone()
            .ok_or_else(|| "ext_idle_notifier_v1 missing".to_owned())?;
        let seat = idle
            .state
            .seat
            .clone()
            .ok_or_else(|| "wl_seat missing".to_owned())?;
        let std_notif =
            notifier.get_idle_notification(IDLE_TIMEOUT_MS, &seat, &qh, IdleKind::Standard);
        let inp_notif =
            notifier.get_input_idle_notification(IDLE_TIMEOUT_MS, &seat, &qh, IdleKind::InputOnly);
        idle.pump(display, state)?;
        Ok((std_notif, inp_notif))
    }

    pub fn snapshot(&self) -> SessionLockIdleSnap {
        SessionLockIdleSnap {
            lock_phase: self.state.core.session_lock_phase().as_str().to_owned(),
            lock_secure: self.state.is_session_lock_secure(),
            dpms_on: self.state.core.is_dpms_on(),
            idle_inhibited: self.state.idle_tracker.is_inhibited(),
            standard_is_idle: self.idle.state.standard_is_idle,
            input_is_idle: self.idle.state.input_is_idle,
            output_count: self.state.outputs.iter().count(),
            sleep_state: format!("{:?}", self.sleep_coord.state()),
        }
    }

    fn pump_all(&mut self) -> Result<(), (String, String)> {
        let map = |e| ("pump".to_owned(), e);
        self.app
            .pump(&mut self.display, &mut self.state)
            .map_err(map)?;
        self.idle
            .pump(&mut self.display, &mut self.state)
            .map_err(map)?;
        for slot in &mut self.lockers {
            slot.peer
                .pump(&mut self.display, &mut self.state)
                .map_err(map)?;
        }
        let _ = self.state.poll_session_lock();
        self.app
            .pump(&mut self.display, &mut self.state)
            .map_err(map)?;
        self.idle
            .pump(&mut self.display, &mut self.state)
            .map_err(map)?;
        for slot in &mut self.lockers {
            slot.peer
                .pump(&mut self.display, &mut self.state)
                .map_err(map)?;
        }
        Ok(())
    }

    pub fn step(&mut self, action: SessionLockIdleAction) {
        self.err = None;
        if let Err(err) = self.run_action(action) {
            self.err = Some(err);
            return;
        }
        if let Err(err) = self.verify_invariants() {
            self.err = Some(err);
        }
    }

    fn run_action(&mut self, action: SessionLockIdleAction) -> Result<(), (String, String)> {
        match action {
            SessionLockIdleAction::LockerRequestLock(which) => self.request_lock(which),
            SessionLockIdleAction::PresentLockedFrames => self.present_locked_frames(),
            SessionLockIdleAction::CommitLockSurface { locker, output_idx } => {
                self.commit_lock_surface(locker, output_idx)
            }
            SessionLockIdleAction::DestroyPendingLock(which) => self.destroy_pending_lock(which),
            SessionLockIdleAction::UnlockAndDestroy(which) => self.unlock_and_destroy(which),
            SessionLockIdleAction::CrashDisconnectLocker(which) => self.crash_locker(which),
            SessionLockIdleAction::AddSecondaryOutput => self.add_secondary_output(),
            SessionLockIdleAction::RemoveSecondaryOutput => self.remove_secondary_output(),
            SessionLockIdleAction::InjectInput => self.inject_input(),
            SessionLockIdleAction::TriggerIdleTimeout => self.trigger_idle_timeout(),
            SessionLockIdleAction::PollIdleNoTimeout => self.poll_idle_no_timeout(),
            SessionLockIdleAction::UserActivity => self.user_activity(),
            SessionLockIdleAction::CreateInhibitor => self.create_inhibitor(),
            SessionLockIdleAction::DestroyInhibitor => self.destroy_inhibitor(),
            SessionLockIdleAction::UnmapAppSurface => self.unmap_app_surface(),
            SessionLockIdleAction::RemapAppSurface => self.remap_app_surface(),
            SessionLockIdleAction::SwitchWorkspace(ws) => self.switch_workspace(ws),
            SessionLockIdleAction::SetDpmsOff => self.set_dpms(DpmsMode::Off),
            SessionLockIdleAction::SetDpmsOn => self.set_dpms(DpmsMode::On),
            SessionLockIdleAction::LogindPrepareForSleep(before) => {
                self.logind_prepare_for_sleep(before)
            }
            SessionLockIdleAction::LogindDeadlineTick { advance_ms } => {
                self.logind_deadline_tick(advance_ms)
            }
            SessionLockIdleAction::LogindAdminUnlock => self.logind_admin_unlock(),
            SessionLockIdleAction::SupervisorTick {
                advance_ms,
                child_exited_ok,
            } => self.supervisor_tick(advance_ms, child_exited_ok),
        }
    }

    fn request_lock(&mut self, which: u8) -> Result<(), (String, String)> {
        let idx = usize::from(which % 2);
        let already_occupied = self.state.session_lock.has_live_lock();
        let other_was_confirmed = self.lockers[1 - idx].is_confirmed();

        let slot = &mut self.lockers[idx];
        let qh = slot.peer.queue.handle();
        let mgr = slot
            .peer
            .state
            .lock_mgr
            .clone()
            .ok_or_else(|| ("missing-lock-mgr".to_owned(), "lock_mgr missing".to_owned()))?;
        let attempt_idx = slot.peer.state.alloc_attempt();
        let lock = mgr.lock(&qh, attempt_idx);
        if already_occupied {
            slot.rejected_locks.push((lock, attempt_idx));
        } else {
            slot.held_lock = Some((lock, attempt_idx));
        }
        self.pump_all()?;
        self.verify_lock_request_outcome(
            (idx, attempt_idx),
            (already_occupied, other_was_confirmed),
        )
    }

    fn verify_lock_request_outcome(
        &mut self,
        (idx, attempt_idx): (usize, usize),
        (already_occupied, other_was_confirmed): (bool, bool),
    ) -> Result<(), (String, String)> {
        let rec = &self.lockers[idx].peer.state.attempts[attempt_idx];
        if !already_occupied {
            if rec.finished {
                return Err((
                    "fresh-lock-rejected".to_owned(),
                    format!("fresh lock request from locker {idx} received finished unexpectedly"),
                ));
            }
            return Ok(());
        }
        if !rec.finished || rec.locked {
            return Err((
                "duplicate-lock-must-finish".to_owned(),
                format!(
                    "competing lock {idx} got locked={} finished={}",
                    rec.locked, rec.finished
                ),
            ));
        }
        if other_was_confirmed && !self.lockers[1 - idx].is_confirmed() {
            return Err((
                "duplicate-lock-disrupted-holder".to_owned(),
                "competing lock disrupted active lock holder".to_owned(),
            ));
        }
        if let Some((rej, _)) = self.lockers[idx].rejected_locks.pop() {
            rej.destroy();
            self.pump_all()?;
        }
        Ok(())
    }

    fn present_locked_frames(&mut self) -> Result<(), (String, String)> {
        let had_pending = self.state.session_lock.has_pending_locked_outputs();
        let confirmed = self.state.mark_all_outputs_locked_frame_presented();
        self.pump_all()?;
        if had_pending && !confirmed {
            return Err((
                "present-locked-must-confirm".to_owned(),
                "mark_all_outputs_locked_frame_presented returned false despite pending outputs"
                    .to_owned(),
            ));
        }
        if confirmed && self.state.core.session_lock_phase() != SessionLockPhase::Locked {
            return Err((
                "confirmed-phase-not-locked".to_owned(),
                format!(
                    "expected Locked phase after confirmation, got {:?}",
                    self.state.core.session_lock_phase()
                ),
            ));
        }
        Ok(())
    }

    fn commit_lock_surface(&mut self, which: u8, output_idx: u8) -> Result<(), (String, String)> {
        let idx = usize::from(which % 2);
        let slot = &mut self.lockers[idx];
        let Some((ref lock, _)) = slot.held_lock else {
            return Ok(());
        };
        let Some((global_name, wl_out)) = slot
            .peer
            .state
            .outputs
            .get(usize::from(output_idx))
            .cloned()
        else {
            return Ok(());
        };
        if slot.surfaces.contains_key(&global_name) {
            return Ok(());
        }
        let qh = slot.peer.queue.handle();
        let comp = slot.peer.state.compositor.clone().ok_or_else(|| {
            (
                "missing-comp".to_owned(),
                "wl_compositor missing".to_owned(),
            )
        })?;
        let shm = slot
            .peer
            .state
            .shm
            .clone()
            .ok_or_else(|| ("missing-shm".to_owned(), "wl_shm missing".to_owned()))?;
        let surface_slot = slot.next_surface_slot;
        slot.next_surface_slot += 1;
        let surface = comp.create_surface(&qh, ());
        let role = lock.get_lock_surface(&surface, &wl_out, &qh, surface_slot);
        self.pump_all()?;

        let (w, h) = self.lockers[idx]
            .peer
            .state
            .surface_configures
            .get(&surface_slot)
            .copied()
            .unwrap_or((640, 480));
        if w == 0 || h == 0 {
            return Err((
                "lock-surface-zero-configure".to_owned(),
                format!("lock surface received invalid configure {w}x{h}"),
            ));
        }
        let qh = self.lockers[idx].peer.queue.handle();
        let buf = create_owned_shm_buffer(&shm, &qh, ShmSpec::argb(w, h, [16, 40, 60, 255]))
            .map_err(|e| ("shm".to_owned(), e))?;
        surface.attach(Some(&buf.buffer), 0, 0);
        surface.damage_buffer(0, 0, w as i32, h as i32);
        surface.commit();
        self.lockers[idx].surfaces.insert(
            global_name,
            CommittedLockSurface {
                _role: role,
                _surface: surface,
                _buf: buf,
            },
        );
        self.pump_all()
    }

    fn destroy_pending_lock(&mut self, which: u8) -> Result<(), (String, String)> {
        let idx = usize::from(which % 2);
        if self.lockers[idx].is_confirmed() {
            return Ok(());
        }
        let Some((lock, attempt_idx)) = self.lockers[idx].held_lock.take() else {
            return Ok(());
        };
        self.lockers[idx].surfaces.clear();
        lock.destroy();
        self.pump_all()?;
        if self.lockers[idx].peer.state.attempts[attempt_idx].locked {
            return Err((
                "destroyed-pending-lock-got-locked".to_owned(),
                "destroyed pending ext_session_lock_v1 still received locked()".to_owned(),
            ));
        }
        if self.state.core.session_lock_phase() != SessionLockPhase::LockedCrashed {
            return Err((
                "destroyed-pending-lock-unlocked".to_owned(),
                format!(
                    "destroying pending lock transitioned to {:?}",
                    self.state.core.session_lock_phase()
                ),
            ));
        }
        Ok(())
    }

    fn unlock_and_destroy(&mut self, which: u8) -> Result<(), (String, String)> {
        let idx = usize::from(which % 2);
        if !self.lockers[idx].is_confirmed() {
            return Ok(());
        }
        let Some((lock, _)) = self.lockers[idx].held_lock.take() else {
            return Ok(());
        };
        self.lockers[idx].surfaces.clear();
        lock.unlock_and_destroy();
        self.pump_all()?;
        if self.state.core.session_lock_phase() != SessionLockPhase::Unlocked {
            return Err((
                "unlock-must-restore-unlocked".to_owned(),
                format!(
                    "after unlock_and_destroy, phase is {:?}",
                    self.state.core.session_lock_phase()
                ),
            ));
        }
        if self.state.is_session_lock_secure() {
            return Err((
                "unlocked-still-secure".to_owned(),
                "is_session_lock_secure() remained true after unlock".to_owned(),
            ));
        }
        Ok(())
    }

    fn crash_locker(&mut self, which: u8) -> Result<(), (String, String)> {
        let idx = usize::from(which % 2);
        let was_holding_lock = self.lockers[idx].held_lock.is_some();
        let replacement = LockerSlot::new(&mut self.display, &mut self.state)
            .map_err(|e| ("reconnect-locker".to_owned(), e))?;
        let old = std::mem::replace(&mut self.lockers[idx], replacement);
        drop(old);
        self.pump_all()?;
        if !was_holding_lock {
            return Ok(());
        }
        let phase = self.state.core.session_lock_phase();
        if phase != SessionLockPhase::LockedCrashed || !self.state.core.is_locked() {
            return Err((
                "locker-crash-must-stay-locked".to_owned(),
                format!("crashing active locker transitioned to {phase:?}"),
            ));
        }
        if self.state.is_session_lock_secure() {
            return Err((
                "crashed-locker-still-secure".to_owned(),
                "is_session_lock_secure() remained true after locker crash".to_owned(),
            ));
        }
        Ok(())
    }

    fn add_secondary_output(&mut self) -> Result<(), (String, String)> {
        if self.secondary_output_id.is_some() {
            return Ok(());
        }
        let id = self
            .state
            .add_output(secondary_output_summary("DP-2", (640, 480), 640));
        self.dpms.register_output("DP-2", OutputPowerState::On);
        self.secondary_output_id = Some(id);
        self.pump_all()
    }

    fn remove_secondary_output(&mut self) -> Result<(), (String, String)> {
        let Some(id) = self.secondary_output_id.take() else {
            return Ok(());
        };
        let _ = self.state.remove_output(id);
        self.pump_all()?;
        for slot in &mut self.lockers {
            let live_globals: Vec<u32> = slot.peer.state.outputs.iter().map(|(n, _)| *n).collect();
            slot.surfaces.retain(|g, _| live_globals.contains(g));
        }
        Ok(())
    }

    fn inject_input(&mut self) -> Result<(), (String, String)> {
        self.pump_all()?;
        let locked = self.state.core.is_locked();
        let before = (self.app.state.input().keys, self.app.state.input().pointer);

        let t = self.next_input_time_ms;
        self.next_input_time_ms = self.next_input_time_ms.wrapping_add(30);
        self.state
            .handle_key_event(Keycode::new(38), KeyState::Pressed, t);
        self.state
            .handle_key_event(Keycode::new(38), KeyState::Released, t + 5);
        self.state
            .apply_pointer_motion(Point::<f64, Logical>::from((120.0, 120.0)), t + 10);
        self.state
            .apply_pointer_button(0x110, ButtonState::Pressed, t + 15);
        self.state
            .apply_pointer_button(0x110, ButtonState::Released, t + 20);
        self.pump_all()?;

        let after = (self.app.state.input().keys, self.app.state.input().pointer);
        if locked && after != before {
            return Err((
                "locked-input-leaked-to-app".to_owned(),
                format!("app received input while locked: {before:?} -> {after:?}"),
            ));
        }
        Ok(())
    }

    fn trigger_idle_timeout(&mut self) -> Result<(), (String, String)> {
        let now = Instant::now() + Duration::from_secs(60);
        self.state.poll_idle_notifications(now);
        self.pump_all()?;
        if !self.idle.state.input_is_idle {
            return Err((
                "input-idle-did-not-fire".to_owned(),
                "input-only ext_idle_notification_v1 did not fire idled".to_owned(),
            ));
        }
        let inhibited = self.state.idle_tracker.is_inhibited();
        if inhibited && self.idle.state.standard_is_idle {
            return Err((
                "inhibited-standard-idle-fired".to_owned(),
                "standard idle fired despite active inhibitor".to_owned(),
            ));
        }
        if !inhibited && !self.idle.state.standard_is_idle {
            return Err((
                "uninhibited-standard-idle-missed".to_owned(),
                "standard idle did not fire when uninhibited".to_owned(),
            ));
        }
        Ok(())
    }

    fn poll_idle_no_timeout(&mut self) -> Result<(), (String, String)> {
        let was_std = self.idle.state.standard_is_idle;
        let was_inp = self.idle.state.input_is_idle;
        self.state.poll_idle_notifications(Instant::now());
        self.pump_all()?;
        if !was_std && self.idle.state.standard_is_idle {
            return Err((
                "spurious-standard-idle".to_owned(),
                "standard idle fired without timeout elapsing".to_owned(),
            ));
        }
        if !was_inp && self.idle.state.input_is_idle {
            return Err((
                "spurious-input-idle".to_owned(),
                "input-only idle fired without timeout elapsing".to_owned(),
            ));
        }
        Ok(())
    }

    fn user_activity(&mut self) -> Result<(), (String, String)> {
        self.state.notify_user_activity(Instant::now());
        self.pump_all()?;
        if self.idle.state.standard_is_idle || self.idle.state.input_is_idle {
            return Err((
                "activity-must-resume-idle".to_owned(),
                format!(
                    "notify_user_activity did not resume idle (std={}, inp={})",
                    self.idle.state.standard_is_idle, self.idle.state.input_is_idle
                ),
            ));
        }
        Ok(())
    }

    fn create_inhibitor(&mut self) -> Result<(), (String, String)> {
        if self.inhibitors.len() >= 2 {
            return Ok(());
        }
        let Some(ref win) = self.app_win else {
            return Ok(());
        };
        let qh = self.app.queue.handle();
        let mgr = self
            .app
            .state
            .inhibit_mgr
            .clone()
            .ok_or_else(|| ("missing-inhibit-mgr".to_owned(), "missing".to_owned()))?;
        self.inhibitors
            .push(mgr.create_inhibitor(&win.surface, &qh, ()));
        self.pump_all()?;
        self.state.recompute_idle_inhibition(Instant::now());
        self.pump_all()
    }

    fn destroy_inhibitor(&mut self) -> Result<(), (String, String)> {
        if let Some(inh) = self.inhibitors.pop() {
            inh.destroy();
            self.pump_all()?;
            self.state.recompute_idle_inhibition(Instant::now());
            self.pump_all()?;
        }
        Ok(())
    }

    fn unmap_app_surface(&mut self) -> Result<(), (String, String)> {
        let Some(ref mut win) = self.app_win else {
            return Ok(());
        };
        if win.buf.is_none() {
            return Ok(());
        }
        win.surface.attach(None, 0, 0);
        win.surface.commit();
        win.buf = None;
        self.pump_all()?;
        self.state.recompute_idle_inhibition(Instant::now());
        self.pump_all()
    }

    fn remap_app_surface(&mut self) -> Result<(), (String, String)> {
        let Some(ref mut win) = self.app_win else {
            return Ok(());
        };
        if win.buf.is_some() {
            return Ok(());
        }
        let qh = self.app.queue.handle();
        let shm = self
            .app
            .state
            .shm
            .clone()
            .ok_or_else(|| ("missing-shm".to_owned(), "wl_shm missing".to_owned()))?;
        let buf = create_owned_shm_buffer(&shm, &qh, ShmSpec::argb(320, 240, [30, 80, 220, 255]))
            .map_err(|e| ("shm".to_owned(), e))?;
        win.surface.attach(Some(&buf.buffer), 0, 0);
        win.surface.damage_buffer(0, 0, 320, 240);
        win.surface.commit();
        win.buf = Some(buf);
        self.pump_all()?;
        self.state.recompute_idle_inhibition(Instant::now());
        self.pump_all()
    }

    fn switch_workspace(&mut self, ws: u32) -> Result<(), (String, String)> {
        self.state.dispatch(Action::SwitchWorkspace(ws));
        self.state.recompute_idle_inhibition(Instant::now());
        self.pump_all()
    }

    fn set_dpms(&mut self, mode: DpmsMode) -> Result<(), (String, String)> {
        self.state.request_dpms(mode, None);
        let _ = self.dpms.apply_mode(mode, self.sim_now);
        let expected_on = matches!(mode, DpmsMode::On);
        if self.state.core.is_dpms_on() != expected_on {
            return Err((
                "dpms-mode-mismatch".to_owned(),
                format!(
                    "after request_dpms({mode:?}), is_dpms_on()={}",
                    self.state.core.is_dpms_on()
                ),
            ));
        }
        Ok(())
    }

    fn logind_prepare_for_sleep(&mut self, before_sleep: bool) -> Result<(), (String, String)> {
        let secure_now = self.state.is_session_lock_secure();
        let offline_outcome = self
            .offline_logind
            .poll(&mut self.state, secure_now, self.sim_now);
        if offline_outcome.handled_any
            || self.offline_logind.sleep_state() != SleepInhibitState::Offline
        {
            return Err((
                "offline-logind-unexpected".to_owned(),
                "offline LogindBridge reported unexpected activity".to_owned(),
            ));
        }
        verify_logind_event_parsing(before_sleep)?;
        let action =
            self.sleep_coord
                .on_prepare_for_sleep(before_sleep, secure_now, true, self.sim_now);
        match (before_sleep, secure_now, action) {
            (true, false, SleepInhibitAction::TriggerLockAndWait) => {
                if !self.state.core.is_locked() {
                    self.state.dispatch(Action::LockSession);
                }
            }
            (false, _, SleepInhibitAction::ReacquireInhibitorAndWake) => {
                self.state.dispatch(Action::PowerSleepResume);
            }
            _ => {}
        }
        self.pump_all()
    }

    fn logind_deadline_tick(&mut self, advance_ms: u64) -> Result<(), (String, String)> {
        self.sim_now += Duration::from_millis(advance_ms);
        let secure = self.state.is_session_lock_secure();
        let _ = self.sleep_coord.on_lock_secure_changed(secure);
        let _ = self.sleep_coord.on_deadline_tick(self.sim_now);
        Ok(())
    }

    fn logind_admin_unlock(&mut self) -> Result<(), (String, String)> {
        let was_locked = self.state.core.is_locked() || self.state.session_lock.has_live_lock();
        let unlocked = self.state.admin_unlock_from_logind();
        if unlocked {
            for slot in &mut self.lockers {
                slot.held_lock = None;
                slot.surfaces.clear();
            }
        }
        self.pump_all()?;
        if was_locked && !unlocked {
            return Err((
                "logind-admin-unlock-failed".to_owned(),
                "admin_unlock_from_logind returned false while locked".to_owned(),
            ));
        }
        if self.state.core.is_locked() {
            return Err((
                "logind-admin-unlock-still-locked".to_owned(),
                "session remained locked after admin_unlock_from_logind".to_owned(),
            ));
        }
        Ok(())
    }

    fn supervisor_tick(
        &mut self,
        advance_ms: u64,
        child_exited_ok: Option<bool>,
    ) -> Result<(), (String, String)> {
        self.sim_now += Duration::from_millis(advance_ms);
        let phase = self.state.core.session_lock_phase();
        let live_client = self.state.session_lock.has_live_lock();
        let secure = self.state.is_session_lock_secure();

        if let (Some(pid), Some(ok)) = (self.sim_child_pid, child_exited_ok) {
            self.sim_child_pid = None;
            let fail = LockerSupervisorTracker::should_treat_child_exit_as_failure(
                phase,
                live_client,
                pid,
                ok,
                live_client.then_some(pid),
            );
            if fail {
                let _ = self.supervisor.record_failure(self.sim_now);
            } else {
                let _ = self.supervisor.note_clean_exit();
            }
        }

        let running = self.sim_child_pid.is_some();
        self.supervisor.sync_healthy_lock_state(
            phase,
            live_client,
            secure,
            running,
            true,
            self.sim_now,
        );
        if self
            .supervisor
            .is_running_child_unhealthy(running, secure, self.sim_now)
        {
            self.sim_child_pid = None;
            let _ = self.supervisor.record_failure(self.sim_now);
        }

        let decision = self.supervisor.evaluate(
            phase,
            live_client,
            self.sim_child_pid.is_some(),
            self.sim_now,
        );
        if decision == LockerDecision::SpawnNow {
            let next_pid = 10_000 + self.supervisor.spawn_count();
            let _ = self.supervisor.note_spawned(next_pid);
            self.sim_child_pid = Some(next_pid);
        }
        if phase == SessionLockPhase::Unlocked && decision != LockerDecision::Idle {
            return Err((
                "supervisor-spawn-while-unlocked".to_owned(),
                format!("LockerSupervisorTracker decided {decision:?} while Unlocked"),
            ));
        }
        Ok(())
    }

    fn verify_invariants(&self) -> Result<(), (String, String)> {
        self.verify_protocol_errors()?;
        self.verify_locker_exclusivity()?;
        self.verify_lock_security_and_idle()
    }

    fn verify_protocol_errors(&self) -> Result<(), (String, String)> {
        if let Some(err) = self.app.conn.protocol_error() {
            return Err(("app-protocol-error".to_owned(), format!("{err:?}")));
        }
        if let Some(err) = self.idle.conn.protocol_error() {
            return Err(("idle-protocol-error".to_owned(), format!("{err:?}")));
        }
        for (idx, slot) in self.lockers.iter().enumerate() {
            if let Some(err) = slot.peer.conn.protocol_error() {
                return Err((
                    "locker-protocol-error".to_owned(),
                    format!("locker {idx}: {err:?}"),
                ));
            }
        }
        Ok(())
    }

    fn verify_locker_exclusivity(&self) -> Result<(), (String, String)> {
        let confirmed_holders = self.lockers.iter().filter(|s| s.is_confirmed()).count();
        if confirmed_holders > 1 {
            return Err((
                "multiple-confirmed-lockers".to_owned(),
                format!("{confirmed_holders} lockers simultaneously confirmed"),
            ));
        }
        for (idx, slot) in self.lockers.iter().enumerate() {
            if let Some(att_idx) = slot.first_duplicate_attempt() {
                return Err((
                    "lock-duplicate-event".to_owned(),
                    format!("locker {idx} attempt {att_idx} got duplicate locked/finished event"),
                ));
            }
        }
        if self.state.core.session_lock_phase() == SessionLockPhase::Unlocked
            && self.state.session_lock.has_live_lock()
        {
            return Err((
                "unlocked-with-live-lock".to_owned(),
                "Unlocked phase while session_lock still has a live lock".to_owned(),
            ));
        }
        Ok(())
    }

    fn verify_lock_security_and_idle(&self) -> Result<(), (String, String)> {
        if self.state.core.is_locked() && self.state.idle_tracker.is_inhibited() {
            return Err((
                "app-inhibitor-active-while-locked".to_owned(),
                "background app idle inhibitor remained active while locked".to_owned(),
            ));
        }
        if self.state.is_session_lock_secure() {
            let output_count = self
                .state
                .outputs
                .iter()
                .filter(|o| o.is_independent())
                .count();
            let holder_surfaces = self
                .lockers
                .iter()
                .find(|s| s.held_lock.is_some())
                .map_or(0, |s| s.surfaces.len());
            if holder_surfaces < output_count {
                return Err((
                    "lock-secure-missing-output-surface".to_owned(),
                    format!("secure with only {holder_surfaces}/{output_count} outputs covered"),
                ));
            }
        }
        if let Some(ref violation) = self.idle.state.protocol_violation {
            return Err(("idle-protocol-violation".to_owned(), violation.clone()));
        }
        if self.state.idle_tracker.is_inhibited() && self.idle.state.standard_is_idle {
            return Err((
                "inhibited-while-idle".to_owned(),
                "standard idle is idled while idle_tracker.is_inhibited() is true".to_owned(),
            ));
        }
        Ok(())
    }
}

fn verify_logind_event_parsing(before_sleep: bool) -> Result<(), (String, String)> {
    let mut changed = HashMap::new();
    changed.insert("LidClosed", zbus::zvariant::Value::Bool(before_sleep));
    let parsed =
        parse_logind_lid_closed_properties_changed("org.freedesktop.login1.Manager", &changed, &[]);
    if parsed != LidClosedPropertyChange::Value(before_sleep) {
        return Err(("logind-lid-parse".to_owned(), format!("got {parsed:?}")));
    }
    if LogindEvent::PrepareForSleep(before_sleep)
        .to_dbus_command()
        .is_none()
    {
        return Err((
            "logind-event-dbus-cmd".to_owned(),
            "PrepareForSleep mapped to None".to_owned(),
        ));
    }
    Ok(())
}
