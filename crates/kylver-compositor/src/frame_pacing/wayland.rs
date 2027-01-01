// SPDX-License-Identifier: MIT

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use kylver_core::OutputId;
use smithay::{
    reexports::{
        wayland_protocols::wp::{
            commit_timing::v1::server::{
                wp_commit_timer_v1::{self, WpCommitTimerV1},
                wp_commit_timing_manager_v1::{self, WpCommitTimingManagerV1},
            },
            fifo::v1::server::{
                wp_fifo_manager_v1::{self, WpFifoManagerV1},
                wp_fifo_v1::{self, WpFifoV1},
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::{ClientId, GlobalId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::{
        Barrier, Cacheable, SurfaceData, add_blocker, is_sync_subsurface, with_states,
    },
    xwayland::XWaylandClientData,
};

use super::model::{FramePacingModel, TargetTimestamp};
use crate::{
    presentation::current_clock_duration,
    state::{ClientState, KylverState},
};

#[derive(Debug, Default)]
struct AttachedObjectSlot {
    object: Mutex<Option<ObjectId>>,
}

impl AttachedObjectSlot {
    fn is_attached(&self) -> bool {
        self.object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    fn set(&self, id: ObjectId) {
        *self
            .object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
    }

    fn clear_if_matching(&self, id: &ObjectId) {
        let mut guard = self
            .object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref() == Some(id) {
            *guard = None;
        }
    }
}

#[derive(Debug, Default)]
struct FifoObjectMarker(AttachedObjectSlot);

#[derive(Debug, Default)]
struct CommitTimerObjectMarker(AttachedObjectSlot);

#[derive(Debug, Clone)]
struct PendingBarrierEntry {
    barrier_id: u64,
    barrier: Barrier,
    created_while_sync: bool,
}

#[derive(Debug, Default)]
struct FifoPendingBarrier(Mutex<Option<PendingBarrierEntry>>);

#[derive(Debug, Default)]
struct ActiveFifoBarrierId(AtomicU64);

#[derive(Debug, Default)]
struct CommitTimerPendingTimestamp(Mutex<Option<TargetTimestamp>>);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FifoCachedState {
    pub set_barrier: bool,
    pub wait_barrier: bool,
}

impl Cacheable for FifoCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        into.set_barrier |= self.set_barrier;
        into.wait_barrier |= self.wait_barrier;
    }
}

#[derive(Debug, Default)]
pub struct FifoAppliedBarrierCachedState {
    barrier: Option<(u64, Barrier)>,
}

impl Cacheable for FifoAppliedBarrierCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        std::mem::take(self)
    }

    fn merge_into(mut self, into: &mut Self, _dh: &DisplayHandle) {
        if let Some(new_barrier) = self.barrier.take()
            && let Some(prev) = into.barrier.replace(new_barrier)
        {
            prev.1.signal();
        }
    }
}

#[derive(Debug)]
pub struct FramePacingState {
    fifo_global: GlobalId,
    commit_timing_global: GlobalId,
    model: FramePacingModel<ObjectId, Client, Barrier>,
    fifo_surfaces: HashMap<ObjectId, Weak<WlSurface>>,
    timer_surfaces: HashMap<ObjectId, Weak<WlSurface>>,
    pending_cleared_clients: Vec<Client>,
}

impl FramePacingState {
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        // Standard Wayland frame-pacing protocols: exposed to all clients including sandboxes.
        let fifo_global = display.create_global::<KylverState, WpFifoManagerV1, ()>(1, ());
        let commit_timing_global =
            display.create_global::<KylverState, WpCommitTimingManagerV1, ()>(1, ());
        Self {
            fifo_global,
            commit_timing_global,
            model: FramePacingModel::new(),
            fifo_surfaces: HashMap::new(),
            timer_surfaces: HashMap::new(),
            pending_cleared_clients: Vec::new(),
        }
    }

    #[must_use]
    pub fn fifo_global(&self) -> GlobalId {
        self.fifo_global.clone()
    }

    #[must_use]
    pub fn commit_timing_global(&self) -> GlobalId {
        self.commit_timing_global.clone()
    }

    #[must_use]
    pub fn active_fifo_count(&self) -> usize {
        self.model.active_fifo_count()
    }

    #[must_use]
    pub fn pending_timer_count(&self) -> usize {
        self.model.pending_timer_count()
    }

    #[must_use]
    pub fn has_pending_cleared_clients(&self) -> bool {
        !self.pending_cleared_clients.is_empty()
    }

    #[must_use]
    pub fn tracked_timer_surface_count(&self) -> usize {
        self.timer_surfaces.len()
    }

    #[must_use]
    pub fn timer_heap_len(&self) -> usize {
        self.model.timer_heap_len()
    }

    fn queue_cleared_client(&mut self, client: Client) {
        let client_id = client.id();
        if self
            .pending_cleared_clients
            .iter()
            .all(|existing| existing.id() != client_id)
        {
            self.pending_cleared_clients.push(client);
        }
    }

    fn take_pending_cleared_clients(&mut self) -> Vec<Client> {
        std::mem::take(&mut self.pending_cleared_clients)
    }

    fn track_fifo_surface(&mut self, surface: &WlSurface) {
        self.fifo_surfaces.insert(surface.id(), surface.downgrade());
    }

    fn track_timer_surface(&mut self, surface: &WlSurface) {
        self.timer_surfaces
            .insert(surface.id(), surface.downgrade());
    }

    fn clear_active_surface_marker(&mut self, surface_id: &ObjectId) {
        if let Some(weak) = self.fifo_surfaces.remove(surface_id)
            && let Ok(surface) = weak.upgrade()
        {
            set_active_fifo_barrier_id(&surface, 0);
        }
    }

    fn prune_timer_surfaces(&mut self) {
        if self.model.pending_timer_count() == 0 {
            self.timer_surfaces.clear();
            return;
        }
        let active_keys = self.model.active_timer_keys();
        self.timer_surfaces.retain(|id, _| active_keys.contains(id));
    }

    fn resolve_surface(&self, surface_id: &ObjectId) -> Option<WlSurface> {
        self.fifo_surfaces
            .get(surface_id)
            .or_else(|| self.timer_surfaces.get(surface_id))
            .and_then(|weak| weak.upgrade().ok())
    }
}

fn set_active_fifo_barrier_id(surface: &WlSurface, barrier_id: u64) {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(ActiveFifoBarrierId::default);
        if let Some(slot) = states.data_map.get::<ActiveFifoBarrierId>() {
            slot.0.store(barrier_id, Ordering::Release);
        }
    });
}

#[must_use]
pub fn active_fifo_barrier_id_from_states(states: &SurfaceData) -> Option<u64> {
    let id = states
        .data_map
        .get::<ActiveFifoBarrierId>()?
        .0
        .load(Ordering::Acquire);
    (id != 0).then_some(id)
}

#[must_use]
pub fn has_pending_fifo_set_barrier(states: &SurfaceData) -> bool {
    states
        .cached_state
        .get::<FifoCachedState>()
        .pending()
        .set_barrier
}

fn signal_and_collect_clients(entries: Vec<(Client, Barrier)>, extra: Vec<Client>) -> Vec<Client> {
    let mut seen = HashSet::new();
    let mut clients = Vec::new();
    for (client, barrier) in entries {
        barrier.signal();
        if seen.insert(client.id()) {
            clients.push(client);
        }
    }
    for client in extra {
        if seen.insert(client.id()) {
            clients.push(client);
        }
    }
    clients
}

fn notify_clients_blocker_cleared(
    state: &mut KylverState,
    dh: &DisplayHandle,
    clients: Vec<Client>,
) {
    for client in clients {
        if let Some(client_state) = client.get_data::<ClientState>() {
            client_state.compositor_state.blocker_cleared(state, dh);
        } else if let Some(xw_state) = client.get_data::<XWaylandClientData>() {
            xw_state.compositor_state.blocker_cleared(state, dh);
        }
    }
}

fn detach_fifo_marker(resource: &WpFifoV1, data: &Weak<WlSurface>) {
    let Ok(surface) = data.upgrade() else {
        return;
    };
    let obj_id = resource.id();
    with_states(&surface, |states| {
        if let Some(marker) = states.data_map.get::<FifoObjectMarker>() {
            marker.0.clear_if_matching(&obj_id);
        }
    });
}

fn detach_commit_timer_marker(resource: &WpCommitTimerV1, data: &Weak<WlSurface>) {
    let Ok(surface) = data.upgrade() else {
        return;
    };
    let obj_id = resource.id();
    with_states(&surface, |states| {
        if let Some(marker) = states.data_map.get::<CommitTimerObjectMarker>() {
            marker.0.clear_if_matching(&obj_id);
        }
    });
}

fn prepare_fifo_pre_commit(state: &mut KylverState, surface: &WlSurface) {
    let (set_barrier, wait_barrier) = with_states(surface, |states| {
        let pending = *states.cached_state.get::<FifoCachedState>().pending();
        (pending.set_barrier, pending.wait_barrier)
    });
    if !set_barrier && !wait_barrier {
        return;
    }

    let sync_subsurface = is_sync_subsurface(surface);
    // Consume wait_barrier before creating any new barrier on this commit so a commit that
    // requests both waits on the previous barrier rather than deadlocking on itself.
    let wait_target = if wait_barrier && !sync_subsurface {
        with_states(surface, |states| {
            states
                .data_map
                .get::<FifoPendingBarrier>()
                .and_then(|slot| {
                    let mut guard = slot
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    // Ignore a barrier created while synchronized until its commit applies.
                    if guard
                        .as_ref()
                        .is_some_and(|entry| !entry.created_while_sync)
                    {
                        guard.take()
                    } else {
                        None
                    }
                })
        })
    } else {
        None
    };

    if let Some(entry) = wait_target
        && !entry.barrier.is_signaled()
    {
        add_blocker(surface, entry.barrier);
    }

    if set_barrier {
        let barrier_id = state.frame_pacing.model.allocate_barrier_id();
        let barrier = Barrier::new(false);
        let for_wait = barrier.clone();
        with_states(surface, |states| {
            states
                .data_map
                .insert_if_missing_threadsafe(FifoPendingBarrier::default);
            if let Some(slot) = states.data_map.get::<FifoPendingBarrier>() {
                *slot
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(PendingBarrierEntry {
                        barrier_id,
                        barrier: for_wait,
                        created_while_sync: sync_subsurface,
                    });
            }
            if let Some(prev) = states
                .cached_state
                .get::<FifoAppliedBarrierCachedState>()
                .pending()
                .barrier
                .replace((barrier_id, barrier))
            {
                prev.1.signal();
            }
        });
    }
}

fn prepare_commit_timer_pre_commit(state: &mut KylverState, surface: &WlSurface) {
    let timestamp = with_states(surface, |states| {
        states
            .data_map
            .get::<CommitTimerPendingTimestamp>()
            .and_then(|slot| {
                slot.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
            })
    });
    let Some(target) = timestamp else {
        return;
    };
    let Some(client) = surface.client() else {
        return;
    };
    let now_clock = current_clock_duration(state.presentation_clock_id());
    let barrier = Barrier::new(false);
    if state
        .frame_pacing
        .model
        .register_commit_timer(surface.id(), client, target, barrier.clone(), now_clock)
        .is_none()
    {
        state.frame_pacing.track_timer_surface(surface);
        add_blocker(surface, barrier);
    }
}

pub(crate) fn pre_commit_frame_pacing(state: &mut KylverState, surface: &WlSurface) {
    prepare_fifo_pre_commit(state, surface);
    prepare_commit_timer_pre_commit(state, surface);
}

impl KylverState {
    pub(crate) fn on_commit_applied_frame_pacing(
        &mut self,
        surface: &WlSurface,
        is_unmap: bool,
        surface_visible: bool,
    ) {
        let surface_id = surface.id();
        let applied_barrier = with_states(surface, |states| {
            states
                .cached_state
                .get::<FifoAppliedBarrierCachedState>()
                .current()
                .barrier
                .take()
        });

        if is_unmap {
            if let Some((_, b)) = applied_barrier {
                b.signal();
                if let Some(client) = surface.client() {
                    self.frame_pacing.queue_cleared_client(client);
                }
            }
            if let Some((client, prev)) =
                self.frame_pacing.model.clear_fifo_for_surface(&surface_id)
            {
                prev.signal();
                self.frame_pacing.queue_cleared_client(client);
            }
            set_active_fifo_barrier_id(surface, 0);
            self.frame_pacing.fifo_surfaces.remove(&surface_id);
            return;
        }

        let Some((barrier_id, barrier)) = applied_barrier else {
            return;
        };
        with_states(surface, |states| {
            if let Some(slot) = states.data_map.get::<FifoPendingBarrier>() {
                let mut guard = slot
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = guard.as_mut()
                    && entry.barrier_id == barrier_id
                {
                    entry.created_while_sync = false;
                }
            }
        });
        let Some(client) = surface.client() else {
            barrier.signal();
            return;
        };

        self.frame_pacing.track_fifo_surface(surface);
        set_active_fifo_barrier_id(surface, barrier_id);
        let superseded = self.frame_pacing.model.activate_fifo_barrier(
            surface_id,
            client,
            barrier_id,
            barrier,
            Instant::now(),
        );
        if let Some((prev_client, prev)) = superseded {
            prev.signal();
            self.frame_pacing.queue_cleared_client(prev_client);
        }
        if surface_visible {
            self.needs_redraw = true;
        }
    }

    pub(crate) fn on_surface_destroyed_frame_pacing(&mut self, surface_id: &ObjectId) {
        let cleared = self.frame_pacing.model.remove_surface(surface_id);
        self.frame_pacing.fifo_surfaces.remove(surface_id);
        self.frame_pacing.timer_surfaces.remove(surface_id);
        for (client, barrier) in cleared {
            barrier.signal();
            self.frame_pacing.queue_cleared_client(client);
        }
    }

    pub fn flush_pending_frame_pacing_blocker_cleared(&mut self, dh: &DisplayHandle) {
        let clients = self.frame_pacing.take_pending_cleared_clients();
        if !clients.is_empty() {
            notify_clients_blocker_cleared(self, dh, clients);
        }
    }

    fn surface_visibility_map(&self) -> HashMap<ObjectId, bool> {
        let mut map = HashMap::with_capacity(self.frame_pacing.fifo_surfaces.len());
        for (id, weak) in &self.frame_pacing.fifo_surfaces {
            let visible = weak
                .upgrade()
                .is_ok_and(|surface| self.is_surface_visible_for_frame_pacing(&surface));
            map.insert(id.clone(), visible);
        }
        map
    }

    fn is_output_powered_for_frame_pacing(&self, output_id: OutputId) -> bool {
        if self.session_lock.is_output_powered_off(output_id) {
            return false;
        }
        self.core
            .desired_output_power(output_id)
            .is_none_or(kylver_core::DesiredOutputPower::is_on)
    }

    pub(crate) fn is_surface_visible_for_frame_pacing(&self, surface: &WlSurface) -> bool {
        let root = self.resolve_surface_root(surface);
        let root_id = root.as_ref().map_or_else(|| surface.id(), Resource::id);
        if self.session_lock.contains_surface(&root_id) {
            if !self.core.is_locked() {
                return false;
            }
            return self
                .session_lock
                .live_surfaces()
                .find(|entry| entry.lock_surface.wl_surface().id() == root_id)
                .is_none_or(|entry| self.is_output_powered_for_frame_pacing(entry.output_id));
        }
        if let Some(win_id) = self.window_id_for_surface(surface) {
            let on_powered_output = self
                .core
                .output_for_window(win_id)
                .is_none_or(|oid| self.is_output_powered_for_frame_pacing(oid));
            return !self.core.is_locked() && self.is_window_visible(win_id) && on_powered_output;
        }
        if let Some(ref root) = root
            && let Some(record) = self.layer_shell.record_for_surface(&root.id())
        {
            return !self.core.is_locked()
                && self.is_output_powered_for_frame_pacing(record.output_id)
                && record.is_visible(self.core.has_fullscreen_on_output(record.output_id));
        }
        !self.core.is_locked() && self.core.is_dpms_on()
    }

    pub(crate) fn output_for_pacing_surface(&self, surface_id: &ObjectId) -> Option<OutputId> {
        let surface = self.frame_pacing.resolve_surface(surface_id)?;
        if let Some(win_id) = self.window_id_for_surface(&surface) {
            return self.core.output_for_window(win_id);
        }
        if let Some(root) = self.resolve_surface_root(&surface)
            && let Some(record) = self.layer_shell.record_for_surface(&root.id())
        {
            return Some(record.output_id);
        }
        self.focused_output().map(|out| out.id)
    }

    pub fn on_frame_presented_fifo(
        &mut self,
        was_async_flip: bool,
        frame_interval: Duration,
        barriers: Vec<(ObjectId, u64)>,
        dh: &DisplayHandle,
    ) {
        if barriers.is_empty() {
            return;
        }
        let cleared = self.frame_pacing.model.clear_fifo_presented(
            &barriers,
            was_async_flip,
            frame_interval,
            Instant::now(),
        );
        if !was_async_flip {
            for (surface_id, _barrier_id) in &barriers {
                if self
                    .frame_pacing
                    .model
                    .active_fifo_barrier_id(surface_id)
                    .is_none()
                {
                    self.frame_pacing.clear_active_surface_marker(surface_id);
                }
            }
        }
        if !cleared.is_empty() || self.frame_pacing.has_pending_cleared_clients() {
            let extra = self.frame_pacing.take_pending_cleared_clients();
            let clients = signal_and_collect_clients(cleared, extra);
            notify_clients_blocker_cleared(self, dh, clients);
        }
    }

    pub fn on_headless_vblank_tick(&mut self, now: Instant, dh: &DisplayHandle) {
        let has_outputs = !self.outputs.is_empty();
        let vis = self.surface_visibility_map();
        let mut cleared = if has_outputs {
            self.frame_pacing
                .model
                .clear_visible_fifo_on_vblank(|id| vis.get(id).copied().unwrap_or(false))
        } else {
            self.frame_pacing.model.clear_all_fifo()
        };
        for id in vis.keys() {
            if self.frame_pacing.model.active_fifo_barrier_id(id).is_none() {
                self.frame_pacing.clear_active_surface_marker(id);
            }
        }
        let fallbacks = self
            .frame_pacing
            .model
            .poll_fifo_fallbacks(now, has_outputs, |id| vis.get(id).copied().unwrap_or(false));
        for (surface_id, _, client, barrier) in fallbacks {
            self.frame_pacing.clear_active_surface_marker(&surface_id);
            cleared.push((client, barrier));
        }
        let clock_now = current_clock_duration(self.presentation_clock_id());
        let released_timers = self
            .frame_pacing
            .model
            .poll_commit_timers(clock_now, |_| clock_now);
        let timers_released = !released_timers.is_empty();
        cleared.extend(released_timers);
        if timers_released {
            self.frame_pacing.prune_timer_surfaces();
        }
        if !cleared.is_empty() || self.frame_pacing.has_pending_cleared_clients() {
            let extra = self.frame_pacing.take_pending_cleared_clients();
            let clients = signal_and_collect_clients(cleared, extra);
            notify_clients_blocker_cleared(self, dh, clients);
        }
    }

    pub fn poll_frame_pacing_with_cutoff(
        &mut self,
        now: Instant,
        max_cutoff: Duration,
        has_any_output: bool,
        cutoff_for_output: impl Fn(Option<OutputId>) -> Duration,
        dh: &DisplayHandle,
    ) {
        let vis = self.surface_visibility_map();
        let fallbacks = self
            .frame_pacing
            .model
            .poll_fifo_fallbacks(now, has_any_output, |id| {
                vis.get(id).copied().unwrap_or(false)
            });
        let mut cleared = Vec::with_capacity(fallbacks.len());
        for (surface_id, _, client, barrier) in fallbacks {
            self.frame_pacing.clear_active_surface_marker(&surface_id);
            cleared.push((client, barrier));
        }

        let released_timers = if self.frame_pacing.pending_timer_count() > 0 {
            let surface_outputs: HashMap<ObjectId, Option<OutputId>> = self
                .frame_pacing
                .timer_surfaces
                .keys()
                .map(|id| (id.clone(), self.output_for_pacing_surface(id)))
                .collect();
            self.frame_pacing
                .model
                .poll_commit_timers(max_cutoff, |id| {
                    cutoff_for_output(surface_outputs.get(id).copied().flatten())
                })
        } else {
            Vec::new()
        };
        let timers_released = !released_timers.is_empty();
        cleared.extend(released_timers);
        if timers_released {
            self.frame_pacing.prune_timer_surfaces();
        }

        if !cleared.is_empty() || self.frame_pacing.has_pending_cleared_clients() {
            let extra = self.frame_pacing.take_pending_cleared_clients();
            let clients = signal_and_collect_clients(cleared, extra);
            notify_clients_blocker_cleared(self, dh, clients);
        }
    }

    pub fn poll_frame_pacing_immediate(&mut self, now: Instant, dh: &DisplayHandle) {
        let clock_now = current_clock_duration(self.presentation_clock_id());
        let has_outputs = !self.outputs.is_empty();
        self.poll_frame_pacing_with_cutoff(now, clock_now, has_outputs, |_| clock_now, dh);
    }

    pub fn clear_all_fifo_barriers(&mut self, dh: &DisplayHandle) {
        let ids: Vec<ObjectId> = self.frame_pacing.fifo_surfaces.keys().cloned().collect();
        let cleared = self.frame_pacing.model.clear_all_fifo();
        for id in &ids {
            self.frame_pacing.clear_active_surface_marker(id);
        }
        if !cleared.is_empty() || self.frame_pacing.has_pending_cleared_clients() {
            let extra = self.frame_pacing.take_pending_cleared_clients();
            let clients = signal_and_collect_clients(cleared, extra);
            notify_clients_blocker_cleared(self, dh, clients);
        }
    }

    #[must_use]
    pub fn next_frame_pacing_deadline(
        &self,
        now: Instant,
        clock_now: Duration,
    ) -> Option<Duration> {
        if self.frame_pacing.has_pending_cleared_clients() {
            return Some(Duration::ZERO);
        }
        if self.frame_pacing.model.is_idle() {
            return None;
        }
        let vis = self.surface_visibility_map();
        self.frame_pacing
            .model
            .next_deadline(now, clock_now, |id| vis.get(id).copied().unwrap_or(false))
    }
}

impl GlobalDispatch<WpFifoManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpFifoManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpFifoManagerV1, ()> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        manager: &WpFifoManagerV1,
        request: wp_fifo_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_fifo_manager_v1::Request::GetFifo { id, surface } => {
                let already_exists = with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(FifoObjectMarker::default);
                    states
                        .data_map
                        .get::<FifoObjectMarker>()
                        .is_some_and(|marker| marker.0.is_attached())
                });
                if already_exists {
                    manager.post_error(
                        wp_fifo_manager_v1::Error::AlreadyExists,
                        "wl_surface already has a wp_fifo_v1 object associated",
                    );
                    return;
                }
                let fifo = data_init.init(id, surface.downgrade());
                let fifo_id = fifo.id();
                with_states(&surface, |states| {
                    if let Some(marker) = states.data_map.get::<FifoObjectMarker>() {
                        marker.0.set(fifo_id);
                    }
                });
            }
            wp_fifo_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpFifoV1, Weak<WlSurface>> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpFifoV1,
        request: wp_fifo_v1::Request,
        data: &Weak<WlSurface>,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_fifo_v1::Request::SetBarrier => {
                let Ok(surface) = data.upgrade() else {
                    resource.post_error(
                        wp_fifo_v1::Error::SurfaceDestroyed,
                        "the surface associated with this wp_fifo_v1 object has been destroyed",
                    );
                    return;
                };
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<FifoCachedState>()
                        .pending()
                        .set_barrier = true;
                });
            }
            wp_fifo_v1::Request::WaitBarrier => {
                let Ok(surface) = data.upgrade() else {
                    resource.post_error(
                        wp_fifo_v1::Error::SurfaceDestroyed,
                        "the surface associated with this wp_fifo_v1 object has been destroyed",
                    );
                    return;
                };
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<FifoCachedState>()
                        .pending()
                        .wait_barrier = true;
                });
            }
            wp_fifo_v1::Request::Destroy => {
                detach_fifo_marker(resource, data);
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        resource: &WpFifoV1,
        data: &Weak<WlSurface>,
    ) {
        detach_fifo_marker(resource, data);
    }
}

impl GlobalDispatch<WpCommitTimingManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpCommitTimingManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpCommitTimingManagerV1, ()> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        manager: &WpCommitTimingManagerV1,
        request: wp_commit_timing_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_commit_timing_manager_v1::Request::GetTimer { id, surface } => {
                let already_exists = with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(CommitTimerObjectMarker::default);
                    states
                        .data_map
                        .get::<CommitTimerObjectMarker>()
                        .is_some_and(|marker| marker.0.is_attached())
                });
                if already_exists {
                    manager.post_error(
                        wp_commit_timing_manager_v1::Error::CommitTimerExists,
                        "wl_surface already has a wp_commit_timer_v1 object associated",
                    );
                    return;
                }
                let timer = data_init.init(id, surface.downgrade());
                let timer_id = timer.id();
                with_states(&surface, |states| {
                    if let Some(marker) = states.data_map.get::<CommitTimerObjectMarker>() {
                        marker.0.set(timer_id);
                    }
                });
            }
            wp_commit_timing_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpCommitTimerV1, Weak<WlSurface>> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpCommitTimerV1,
        request: wp_commit_timer_v1::Request,
        data: &Weak<WlSurface>,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_commit_timer_v1::Request::SetTimestamp {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                let Ok(surface) = data.upgrade() else {
                    resource.post_error(
                        wp_commit_timer_v1::Error::SurfaceDestroyed,
                        "the surface associated with this wp_commit_timer_v1 object has been destroyed",
                    );
                    return;
                };
                let Ok(target) = TargetTimestamp::from_wire(tv_sec_hi, tv_sec_lo, tv_nsec) else {
                    resource.post_error(
                        wp_commit_timer_v1::Error::InvalidTimestamp,
                        "tv_nsec must be less than 1_000_000_000",
                    );
                    return;
                };
                let already_set = with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(CommitTimerPendingTimestamp::default);
                    let Some(slot) = states.data_map.get::<CommitTimerPendingTimestamp>() else {
                        return false;
                    };
                    let mut guard = slot
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if guard.is_some() {
                        true
                    } else {
                        *guard = Some(target);
                        false
                    }
                });
                if already_set {
                    resource.post_error(
                        wp_commit_timer_v1::Error::TimestampExists,
                        "wl_surface already has a target timestamp for the pending commit",
                    );
                }
            }
            wp_commit_timer_v1::Request::Destroy => {
                detach_commit_timer_marker(resource, data);
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        resource: &WpCommitTimerV1,
        data: &Weak<WlSurface>,
    ) {
        detach_commit_timer_marker(resource, data);
    }
}
