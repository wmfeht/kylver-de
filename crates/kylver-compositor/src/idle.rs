//! Compositor `ext-idle-notify-v1` (v2) server runtime and `zwp_idle_inhibit_manager_v1`
//! inhibition tracking.
//!
//! Provides a pure virtual-clock core ([`IdleClockCore`]) for deterministic unit testing alongside
//! [`IdleTracker`], which manages live `ext_idle_notification_v1` Wayland resources and
//! reference-counted `zwp_idle_inhibitor_v1` surfaces on [`KylverState`].

use std::{
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};

use smithay::{
    input::Seat,
    reexports::{
        wayland_protocols::ext::idle_notify::v1::server::{
            ext_idle_notification_v1::{self, ExtIdleNotificationV1},
            ext_idle_notifier_v1::{self, ExtIdleNotifierV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::{ClientId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::IsAlive,
    wayland::idle_inhibit::IdleInhibitHandler,
};
use tracing::{debug, warn};

use crate::state::KylverState;

/// Protocol version advertised for `ext_idle_notifier_v1` (v2 adds
/// `get_input_idle_notification`).
pub const EXT_IDLE_NOTIFIER_VERSION: u32 = 2;

/// Registers the `ext_idle_notifier_v1` (v2) Wayland global on `display_handle`.
pub fn register_idle_notify_global(display_handle: &DisplayHandle) {
    display_handle
        .create_global::<KylverState, ExtIdleNotifierV1, ()>(EXT_IDLE_NOTIFIER_VERSION, ());
}

/// Stable compositor-internal identifier for a tracked `ext_idle_notification_v1` timer.
///
/// `IdleNotificationId(0)` is reserved for inert notification resources (for example when a client
/// supplies an unknown `wl_seat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IdleNotificationId(pub u64);

/// Pure timer state tracked for a single `ext_idle_notification_v1` object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleTimerEntry {
    /// Minimum inactivity duration before transitioning to idle.
    pub timeout: Duration,
    /// When `true` (`get_idle_notification`), active idle inhibitors prevent entering idle and
    /// wake already-idled timers; when `false` (`get_input_idle_notification`), inhibitors are
    /// ignored.
    pub respect_inhibitors: bool,
    /// Timestamp of the most recent user activity, notification creation, or end of inhibition.
    pub last_activity: Instant,
    /// Whether this notification has emitted `idled` and has not yet emitted `resumed`.
    pub is_idle: bool,
}

/// State transition produced by [`IdleClockCore`] for a tracked notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleTransition {
    /// Notification transitioned from active to idle (`ext_idle_notification_v1.idled`).
    Idled(IdleNotificationId),
    /// Notification transitioned from idle back to active (`ext_idle_notification_v1.resumed`).
    Resumed(IdleNotificationId),
}

/// Pure virtual-clock state machine implementing `ext-idle-notify-v1` (v2) timing semantics.
///
/// Guarantees strict protocol event alternation (`idled` followed by `resumed`, never duplicate
/// `idled` or spurious `resumed` prior to `idled`), zero-timeout support without underflow, and
/// full timeout reset after idle inhibition ends.
#[derive(Debug, Clone)]
pub struct IdleClockCore {
    next_id: u64,
    inhibited: bool,
    entries: BTreeMap<IdleNotificationId, IdleTimerEntry>,
}

impl Default for IdleClockCore {
    fn default() -> Self {
        Self::new()
    }
}

impl IdleClockCore {
    /// Creates an empty [`IdleClockCore`] with idle inhibition inactive.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            inhibited: false,
            entries: BTreeMap::new(),
        }
    }

    /// Returns `true` when at least one visible surface currently inhibits idle.
    #[must_use]
    pub const fn is_inhibited(&self) -> bool {
        self.inhibited
    }

    /// Returns the number of tracked idle notifications.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no idle notifications are tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Looks up the timer entry for `id`, if present.
    #[must_use]
    pub fn entry(&self, id: IdleNotificationId) -> Option<&IdleTimerEntry> {
        self.entries.get(&id)
    }

    /// Allocates the next non-zero monotonic [`IdleNotificationId`].
    pub fn allocate_id(&mut self) -> IdleNotificationId {
        let id = IdleNotificationId(self.next_id);
        self.next_id = self.next_id.saturating_add(1).max(1);
        id
    }

    /// Inserts a new notification timer with a caller-allocated [`IdleNotificationId`].
    pub fn insert_with_id(
        &mut self,
        id: IdleNotificationId,
        timeout: Duration,
        respect_inhibitors: bool,
        now: Instant,
    ) {
        self.entries.insert(
            id,
            IdleTimerEntry {
                timeout,
                respect_inhibitors,
                last_activity: now,
                is_idle: false,
            },
        );
    }

    /// Registers a new notification timer starting in the active (non-idle) state at `now`.
    pub fn add(
        &mut self,
        timeout: Duration,
        respect_inhibitors: bool,
        now: Instant,
    ) -> IdleNotificationId {
        let id = self.allocate_id();
        self.insert_with_id(id, timeout, respect_inhibitors, now);
        id
    }

    /// Removes the notification timer for `id`, returning `true` if it existed.
    pub fn remove(&mut self, id: IdleNotificationId) -> bool {
        self.entries.remove(&id).is_some()
    }

    /// Records user input activity at `now`: resets `last_activity` on every notification and
    /// transitions any currently idled notification back to active (`IdleTransition::Resumed`).
    #[must_use]
    pub fn notify_activity(&mut self, now: Instant) -> Vec<IdleTransition> {
        let mut transitions = Vec::new();
        for (&id, entry) in &mut self.entries {
            entry.last_activity = now;
            if entry.is_idle {
                entry.is_idle = false;
                transitions.push(IdleTransition::Resumed(id));
            }
        }
        transitions
    }

    /// Updates effective idle inhibition state at `now`.
    ///
    /// - Transition `false -> true`: wakes any idled notification with `respect_inhibitors == true`
    ///   (`IdleTransition::Resumed`).
    /// - Transition `true -> false`: resets `last_activity = now` on all notifications with
    ///   `respect_inhibitors == true` so they measure a full idle timeout after inhibition ends
    ///   instead of firing immediately.
    /// - Unchanged state: no-op.
    #[must_use]
    pub fn set_inhibited(&mut self, inhibited: bool, now: Instant) -> Vec<IdleTransition> {
        if self.inhibited == inhibited {
            return Vec::new();
        }
        self.inhibited = inhibited;
        let mut transitions = Vec::new();
        if inhibited {
            for (&id, entry) in &mut self.entries {
                if entry.respect_inhibitors && entry.is_idle {
                    entry.is_idle = false;
                    transitions.push(IdleTransition::Resumed(id));
                }
            }
        } else {
            for entry in self.entries.values_mut() {
                if entry.respect_inhibitors {
                    entry.last_activity = now;
                }
            }
        }
        transitions
    }

    /// Advances idle timers to `now`, returning all [`IdleTransition::Idled`] events that fired
    /// along with the shortest remaining [`Duration`] until the next pending deadline (or `None`
    /// if no non-idled, uninhibited timers remain).
    #[must_use]
    pub fn poll(&mut self, now: Instant) -> (Vec<IdleTransition>, Option<Duration>) {
        let mut transitions = Vec::new();
        let mut shortest: Option<Duration> = None;

        for (&id, entry) in &mut self.entries {
            if entry.is_idle || (self.inhibited && entry.respect_inhibitors) {
                continue;
            }
            let Some(deadline) = entry.last_activity.checked_add(entry.timeout) else {
                continue;
            };
            if now >= deadline {
                entry.is_idle = true;
                transitions.push(IdleTransition::Idled(id));
            } else {
                let remaining = deadline.saturating_duration_since(now);
                shortest = Some(match shortest {
                    Some(current) => current.min(remaining),
                    None => remaining,
                });
            }
        }

        (transitions, shortest)
    }

    /// Computes the shortest remaining [`Duration`] until the next active deadline at `now`
    /// across all tracked timers, without mutating state.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        self.next_deadline_filtered(now, |_| true)
    }

    /// Computes the shortest remaining [`Duration`] until the next active deadline at `now`,
    /// considering only timers for which `is_live(id)` returns `true`.
    #[must_use]
    pub fn next_deadline_filtered(
        &self,
        now: Instant,
        mut is_live: impl FnMut(IdleNotificationId) -> bool,
    ) -> Option<Duration> {
        let mut shortest: Option<Duration> = None;
        for (&id, entry) in &self.entries {
            if entry.is_idle || (self.inhibited && entry.respect_inhibitors) || !is_live(id) {
                continue;
            }
            let Some(deadline) = entry.last_activity.checked_add(entry.timeout) else {
                continue;
            };
            let remaining = deadline.saturating_duration_since(now);
            shortest = Some(match shortest {
                Some(current) => current.min(remaining),
                None => remaining,
            });
        }
        shortest
    }
}

/// Compositor runtime coordinating `ext-idle-notify-v1` (v2) Wayland resources and
/// reference-counted `zwp_idle_inhibit_manager_v1` inhibiting surfaces.
#[derive(Debug, Default)]
pub struct IdleTracker {
    clock: IdleClockCore,
    notifications: HashMap<IdleNotificationId, ExtIdleNotificationV1>,
    inhibiting_surfaces: HashMap<ObjectId, (WlSurface, usize)>,
}

impl IdleTracker {
    /// Creates an empty [`IdleTracker`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Borrows the underlying pure [`IdleClockCore`].
    #[must_use]
    pub const fn clock(&self) -> &IdleClockCore {
        &self.clock
    }

    /// Returns `true` when idle is currently inhibited by at least one visible surface.
    #[must_use]
    pub const fn is_inhibited(&self) -> bool {
        self.clock.is_inhibited()
    }

    /// Returns the number of tracked `ext_idle_notification_v1` resources.
    #[must_use]
    pub fn notification_count(&self) -> usize {
        self.notifications.len()
    }

    /// Returns the number of distinct surfaces currently holding at least one
    /// `zwp_idle_inhibitor_v1`.
    #[must_use]
    pub fn inhibitor_surface_count(&self) -> usize {
        self.inhibiting_surfaces.len()
    }

    /// Returns the total reference-counted number of active `zwp_idle_inhibitor_v1` locks across
    /// all surfaces.
    #[must_use]
    pub fn total_inhibitor_count(&self) -> usize {
        self.inhibiting_surfaces
            .values()
            .map(|(_, count)| *count)
            .sum()
    }

    /// Iterates over all tracked `WlSurface`s currently holding an idle inhibitor.
    pub fn inhibiting_surfaces(&self) -> impl Iterator<Item = &WlSurface> {
        self.inhibiting_surfaces
            .values()
            .map(|(surface, _)| surface)
    }

    /// Returns `true` when `surface` itself holds at least one active `zwp_idle_inhibitor_v1`.
    #[must_use]
    pub fn surface_has_inhibitor(&self, surface: &WlSurface) -> bool {
        self.inhibiting_surfaces
            .get(&surface.id())
            .is_some_and(|(surf, count)| *count > 0 && surf.is_alive() && surf.alive())
    }

    /// Returns `true` when any live surface owned by `client_id` holds an active
    /// `zwp_idle_inhibitor_v1`.
    #[must_use]
    pub fn client_has_inhibitor(&self, display: &DisplayHandle, client_id: &ClientId) -> bool {
        self.inhibiting_surfaces.values().any(|(surf, count)| {
            *count > 0
                && surf.is_alive()
                && surf.alive()
                && display
                    .get_client(surf.id())
                    .is_ok_and(|client| &client.id() == client_id)
        })
    }

    /// Allocates a new non-zero [`IdleNotificationId`] for Wayland resource initialization.
    pub fn allocate_notification_id(&mut self) -> IdleNotificationId {
        self.clock.allocate_id()
    }

    /// Registers an initialized `ext_idle_notification_v1` resource with its timeout and
    /// inhibitor policy.
    pub fn insert_notification(
        &mut self,
        id: IdleNotificationId,
        resource: ExtIdleNotificationV1,
        timeout: Duration,
        respect_inhibitors: bool,
        now: Instant,
    ) {
        self.clock
            .insert_with_id(id, timeout, respect_inhibitors, now);
        self.notifications.insert(id, resource);
    }

    /// Removes a destroyed or disconnected `ext_idle_notification_v1` by [`IdleNotificationId`].
    pub fn remove_notification(&mut self, id: IdleNotificationId) -> bool {
        let removed_res = self.notifications.remove(&id).is_some();
        let removed_clock = self.clock.remove(id);
        removed_res || removed_clock
    }

    /// Prunes any `ext_idle_notification_v1` resources whose client has disconnected.
    pub fn prune_dead_notifications(&mut self) -> usize {
        let dead: Vec<IdleNotificationId> = self
            .notifications
            .iter()
            .filter_map(|(&id, res)| (!res.is_alive()).then_some(id))
            .collect();
        for &id in &dead {
            self.notifications.remove(&id);
            self.clock.remove(id);
        }
        dead.len()
    }

    /// Increments the reference-counted idle inhibitor lock on `surface`.
    pub fn add_inhibitor(&mut self, surface: WlSurface) {
        let id = surface.id();
        self.inhibiting_surfaces
            .entry(id)
            .and_modify(|(_, count)| *count = count.saturating_add(1))
            .or_insert((surface, 1));
    }

    /// Decrements the reference-counted idle inhibitor lock on `surface`, removing the entry when
    /// the count reaches zero.
    pub fn remove_inhibitor(&mut self, surface: &WlSurface) {
        let id = surface.id();
        if let Some((_, count)) = self.inhibiting_surfaces.get_mut(&id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.inhibiting_surfaces.remove(&id);
            }
        }
    }

    /// Removes all inhibitor entries associated with a destroyed `wl_surface`, returning `true`
    /// if the surface had any active inhibitors.
    pub fn remove_surface(&mut self, surface: &WlSurface) -> bool {
        self.inhibiting_surfaces.remove(&surface.id()).is_some()
    }

    /// Prunes any inhibiting surfaces whose underlying `wl_surface` is no longer alive.
    pub fn prune_dead_inhibitors(&mut self) -> usize {
        let before = self.inhibiting_surfaces.len();
        self.inhibiting_surfaces
            .retain(|_, (surface, count)| *count > 0 && surface.is_alive() && surface.alive());
        before.saturating_sub(self.inhibiting_surfaces.len())
    }

    /// Records user input activity at `now`, emitting `ext_idle_notification_v1.resumed` to every
    /// live notification that was previously idled.
    pub fn notify_activity(&mut self, now: Instant) {
        let _ = self.prune_dead_notifications();
        let transitions = self.clock.notify_activity(now);
        self.emit_transitions(&transitions);
    }

    /// Updates effective idle inhibition state at `now`, emitting `resumed` to any live
    /// inhibitor-respecting notifications that were idled when inhibition activates.
    pub fn set_inhibited(&mut self, inhibited: bool, now: Instant) {
        let _ = self.prune_dead_notifications();
        let transitions = self.clock.set_inhibited(inhibited, now);
        self.emit_transitions(&transitions);
    }

    /// Prunes dead notifications, emits `ext_idle_notification_v1.idled` for any live
    /// notifications whose timeout has elapsed at `now`, and returns the shortest remaining
    /// [`Duration`] until the next pending deadline.
    pub fn poll(&mut self, now: Instant) -> Option<Duration> {
        let _ = self.prune_dead_notifications();
        let (transitions, next_deadline) = self.clock.poll(now);
        self.emit_transitions(&transitions);
        next_deadline
    }

    /// Returns the shortest remaining [`Duration`] until the next live notification deadline at
    /// `now` without mutating state.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        self.clock.next_deadline_filtered(now, |id| {
            self.notifications.get(&id).is_some_and(Resource::is_alive)
        })
    }

    fn emit_transitions(&self, transitions: &[IdleTransition]) {
        for &transition in transitions {
            match transition {
                IdleTransition::Idled(id) => {
                    if let Some(res) = self.notifications.get(&id)
                        && res.is_alive()
                    {
                        res.idled();
                    }
                }
                IdleTransition::Resumed(id) => {
                    if let Some(res) = self.notifications.get(&id)
                        && res.is_alive()
                    {
                        res.resumed();
                    }
                }
            }
        }
    }
}

impl GlobalDispatch<ExtIdleNotifierV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<ExtIdleNotifierV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        _notifier: &ExtIdleNotifierV1,
        request: ext_idle_notifier_v1::Request,
        _data: &(),
        _display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (id, timeout_ms, seat_res, respect_inhibitors) = match request {
            ext_idle_notifier_v1::Request::GetIdleNotification { id, timeout, seat } => {
                (id, timeout, seat, true)
            }
            ext_idle_notifier_v1::Request::GetInputIdleNotification { id, timeout, seat } => {
                (id, timeout, seat, false)
            }
            ext_idle_notifier_v1::Request::Destroy => return,
            _ => return,
        };

        let seat_valid = Seat::<Self>::from_resource(&seat_res).is_some_and(|s| s == state.seat);
        if !seat_valid {
            let _ = data_init.init(id, IdleNotificationId(0));
            warn!(
                client_id = ?client.id(),
                timeout_ms,
                respect_inhibitors,
                "ignoring ext_idle_notifier_v1 notification request for unknown wl_seat"
            );
            return;
        }

        let notif_id = state.idle_tracker.allocate_notification_id();
        let resource = data_init.init(id, notif_id);
        let timeout = Duration::from_millis(u64::from(timeout_ms));
        state.idle_tracker.insert_notification(
            notif_id,
            resource,
            timeout,
            respect_inhibitors,
            Instant::now(),
        );
        debug!(
            client_id = ?client.id(),
            notification_id = notif_id.0,
            timeout_ms,
            respect_inhibitors,
            "registered ext_idle_notification_v1"
        );
    }
}

impl Dispatch<ExtIdleNotificationV1, IdleNotificationId> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtIdleNotificationV1,
        request: ext_idle_notification_v1::Request,
        data: &IdleNotificationId,
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, ext_idle_notification_v1::Request::Destroy) {
            state.idle_tracker.remove_notification(*data);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ExtIdleNotificationV1,
        data: &IdleNotificationId,
    ) {
        state.idle_tracker.remove_notification(*data);
    }
}

impl IdleInhibitHandler for KylverState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_tracker.add_inhibitor(surface);
        self.recompute_idle_inhibition(Instant::now());
        self.reevaluate_stashed_windows();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_tracker.remove_inhibitor(&surface);
        self.recompute_idle_inhibition(Instant::now());
        self.reevaluate_stashed_windows();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::net::UnixStream,
        sync::Arc,
        time::{Duration, Instant},
    };

    use kylver_core::{Action, Size};
    use smithay::reexports::wayland_server::Display;
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_output, wl_registry, wl_seat, wl_subcompositor, wl_surface},
    };
    use wayland_protocols::{
        ext::{
            idle_notify::v1::client::{
                ext_idle_notification_v1::{self, ExtIdleNotificationV1},
                ext_idle_notifier_v1::{self, ExtIdleNotifierV1},
            },
            session_lock::v1::client::{
                ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
                ext_session_lock_v1::{self, ExtSessionLockV1},
            },
        },
        wp::idle_inhibit::zv1::client::{
            zwp_idle_inhibit_manager_v1::{self, ZwpIdleInhibitManagerV1},
            zwp_idle_inhibitor_v1::{self, ZwpIdleInhibitorV1},
        },
        xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    };

    use super::*;
    use crate::state::{ClientState, KylverState};

    #[test]
    fn clock_core_timeout_firing_and_activity_reset() {
        let t0 = Instant::now();
        let mut core = IdleClockCore::new();
        let n1 = core.add(Duration::from_secs(5), true, t0);
        let n2 = core.add(Duration::from_secs(10), true, t0);

        // Before first deadline: nothing fires, shortest remaining is 5s.
        let (tx, wait) = core.poll(t0 + Duration::from_secs(2));
        assert!(tx.is_empty());
        assert_eq!(wait, Some(Duration::from_secs(3)));

        // At 5s: n1 fires, next deadline is 5s away (for n2 at t0+10s).
        let (tx, wait) = core.poll(t0 + Duration::from_secs(5));
        assert_eq!(tx, vec![IdleTransition::Idled(n1)]);
        assert_eq!(wait, Some(Duration::from_secs(5)));

        // Polling again at 6s must NEVER emit duplicate Idled for n1.
        let (tx, wait) = core.poll(t0 + Duration::from_secs(6));
        assert!(tx.is_empty());
        assert_eq!(wait, Some(Duration::from_secs(4)));

        // Activity at 7s wakes n1 only (n2 was not idle) and resets both timers to t0+7s.
        let resumed = core.notify_activity(t0 + Duration::from_secs(7));
        assert_eq!(resumed, vec![IdleTransition::Resumed(n1)]);
        assert_eq!(
            core.next_deadline(t0 + Duration::from_secs(7)),
            Some(Duration::from_secs(5))
        );

        // Activity again while active must NOT emit spurious Resumed.
        assert!(core.notify_activity(t0 + Duration::from_secs(8)).is_empty());

        // At t0+13s (5s after t0+8s): n1 idles again; n2 still has 5s remaining.
        let (tx, wait) = core.poll(t0 + Duration::from_secs(13));
        assert_eq!(tx, vec![IdleTransition::Idled(n1)]);
        assert_eq!(wait, Some(Duration::from_secs(5)));

        // At t0+18s: n2 idles; no more pending deadlines.
        let (tx, wait) = core.poll(t0 + Duration::from_secs(18));
        assert_eq!(tx, vec![IdleTransition::Idled(n2)]);
        assert_eq!(wait, None);
    }

    #[test]
    fn clock_core_inhibitor_pause_and_full_resume_reset_never_instant_locks() {
        let t0 = Instant::now();
        let mut core = IdleClockCore::new();
        let regular = core.add(Duration::from_secs(30), true, t0);
        let input_only = core.add(Duration::from_secs(30), false, t0);

        // Let both timers idle at t0+30s.
        let (tx, wait) = core.poll(t0 + Duration::from_secs(30));
        assert_eq!(
            tx,
            vec![
                IdleTransition::Idled(regular),
                IdleTransition::Idled(input_only)
            ]
        );
        assert_eq!(wait, None);

        // Enabling inhibition wakes `regular` (`resumed`), while `input_only` stays idled.
        let woke = core.set_inhibited(true, t0 + Duration::from_secs(35));
        assert_eq!(woke, vec![IdleTransition::Resumed(regular)]);
        assert!(!core.entry(regular).expect("regular entry").is_idle);
        assert!(core.entry(input_only).expect("input_only entry").is_idle);

        // Redundant `set_inhibited(true)` is a no-op.
        assert!(
            core.set_inhibited(true, t0 + Duration::from_secs(40))
                .is_empty()
        );

        // While inhibited for 2 minutes, `regular` must NEVER idle and next_deadline is None.
        let (tx, wait) = core.poll(t0 + Duration::from_secs(155));
        assert!(tx.is_empty());
        assert_eq!(wait, None);
        assert_eq!(core.next_deadline(t0 + Duration::from_secs(155)), None);

        // Ending inhibition at t0+160s resets `regular.last_activity = t0+160s` so it measures a
        // full 30s idle period rather than instant-locking!
        assert!(
            core.set_inhibited(false, t0 + Duration::from_secs(160))
                .is_empty()
        );
        assert_eq!(
            core.next_deadline(t0 + Duration::from_secs(160)),
            Some(Duration::from_secs(30))
        );

        let (tx, wait) = core.poll(t0 + Duration::from_secs(189));
        assert!(tx.is_empty());
        assert_eq!(wait, Some(Duration::from_secs(1)));

        let (tx, wait) = core.poll(t0 + Duration::from_secs(190));
        assert_eq!(tx, vec![IdleTransition::Idled(regular)]);
        assert_eq!(wait, None);
    }

    #[test]
    fn clock_core_input_idle_notification_ignores_inhibitors() {
        let t0 = Instant::now();
        let mut core = IdleClockCore::new();
        assert!(core.set_inhibited(true, t0).is_empty());

        let regular = core.add(Duration::from_secs(10), true, t0);
        let input_only = core.add(Duration::from_secs(10), false, t0);

        // Next deadline reflects only `input_only`.
        assert_eq!(core.next_deadline(t0), Some(Duration::from_secs(10)));

        // At t0+10s: `input_only` idles even though inhibited; `regular` stays active.
        let (tx, wait) = core.poll(t0 + Duration::from_secs(10));
        assert_eq!(tx, vec![IdleTransition::Idled(input_only)]);
        assert_eq!(wait, None);
        assert!(!core.entry(regular).expect("regular").is_idle);
        assert!(core.entry(input_only).expect("input_only").is_idle);

        // User activity wakes `input_only`.
        let woke = core.notify_activity(t0 + Duration::from_secs(12));
        assert_eq!(woke, vec![IdleTransition::Resumed(input_only)]);
    }

    #[test]
    fn clock_core_zero_timeout_fires_immediately_without_panic() {
        let t0 = Instant::now();
        let mut core = IdleClockCore::new();
        let zero = core.add(Duration::ZERO, true, t0);

        assert_eq!(core.next_deadline(t0), Some(Duration::ZERO));
        let (tx, wait) = core.poll(t0);
        assert_eq!(tx, vec![IdleTransition::Idled(zero)]);
        assert_eq!(wait, None);
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum NotifEvent {
        Idled,
        Resumed,
    }

    #[derive(Default)]
    struct IdleTestClient {
        compositor: Option<wl_compositor::WlCompositor>,
        subcompositor: Option<wl_subcompositor::WlSubcompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        output: Option<wl_output::WlOutput>,
        idle_notifier_version: Option<u32>,
        idle_notifier: Option<ExtIdleNotifierV1>,
        inhibit_manager: Option<ZwpIdleInhibitManagerV1>,
        lock_manager: Option<ExtSessionLockManagerV1>,
        regular_events: Vec<NotifEvent>,
        input_events: Vec<NotifEvent>,
        lock_confirmed: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for IdleTestClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "wl_subcompositor" => {
                        state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                    }
                    "wl_output" => {
                        state.output = Some(registry.bind(name, version.min(4), qh, ()));
                    }
                    "ext_idle_notifier_v1" => {
                        state.idle_notifier_version = Some(version);
                        state.idle_notifier = Some(registry.bind(name, version.min(2), qh, ()));
                    }
                    "zwp_idle_inhibit_manager_v1" => {
                        state.inhibit_manager = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "ext_session_lock_manager_v1" => {
                        state.lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_compositor::WlCompositor, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &wl_compositor::WlCompositor,
            _: wl_compositor::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_subcompositor::WlSubcompositor, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &wl_subcompositor::WlSubcompositor,
            _: wl_subcompositor::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_surface::WlSurface, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &wl_surface::WlSurface,
            _: wl_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wayland_client::protocol::wl_subsurface::WlSubsurface, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_subsurface::WlSubsurface,
            _: wayland_client::protocol::wl_subsurface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_seat::WlSeat, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &wl_seat::WlSeat,
            _: wl_seat::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_output::WlOutput, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &wl_output::WlOutput,
            _: wl_output::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            wm: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            surf: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                surf.ack_configure(serial);
            }
        }
    }
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            _: xdg_toplevel::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ExtIdleNotifierV1, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &ExtIdleNotifierV1,
            _: ext_idle_notifier_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ExtIdleNotificationV1, bool> for IdleTestClient {
        fn event(
            state: &mut Self,
            _: &ExtIdleNotificationV1,
            event: ext_idle_notification_v1::Event,
            respect_inhibitors: &bool,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let ev = match event {
                ext_idle_notification_v1::Event::Idled => NotifEvent::Idled,
                ext_idle_notification_v1::Event::Resumed => NotifEvent::Resumed,
                _ => return,
            };
            if *respect_inhibitors {
                state.regular_events.push(ev);
            } else {
                state.input_events.push(ev);
            }
        }
    }
    impl Dispatch<ZwpIdleInhibitManagerV1, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &ZwpIdleInhibitManagerV1,
            _: zwp_idle_inhibit_manager_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpIdleInhibitorV1, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &ZwpIdleInhibitorV1,
            _: zwp_idle_inhibitor_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ExtSessionLockManagerV1, ()> for IdleTestClient {
        fn event(
            _: &mut Self,
            _: &ExtSessionLockManagerV1,
            _: ext_session_lock_manager_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ExtSessionLockV1, ()> for IdleTestClient {
        fn event(
            state: &mut Self,
            _: &ExtSessionLockV1,
            event: ext_session_lock_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(event, ext_session_lock_v1::Event::Locked) {
                state.lock_confirmed = true;
            }
        }
    }

    fn pump(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &Connection,
        queue: &mut wayland_client::EventQueue<IdleTestClient>,
        client: &mut IdleTestClient,
    ) {
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
        }
    }

    #[test]
    fn wayland_idle_notify_v2_and_inhibit_visibility_across_workspaces_and_lock() {
        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-idle-wayland-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<IdleTestClient>();
        let qh = queue.handle();
        let mut client = IdleTestClient::default();
        let _registry = conn.display().get_registry(&qh, ());

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert_eq!(
            client.idle_notifier_version,
            Some(2),
            "ext_idle_notifier_v1 must be advertised at version 2"
        );
        let compositor = client.compositor.clone().expect("wl_compositor");
        let subcompositor = client.subcompositor.clone().expect("wl_subcompositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let seat = client.seat.clone().expect("wl_seat");
        let notifier = client.idle_notifier.clone().expect("ext_idle_notifier_v1");
        let inhibit_mgr = client
            .inhibit_manager
            .clone()
            .expect("zwp_idle_inhibit_manager_v1");

        // Create a mapped toplevel window on workspace 1 with a child subsurface.
        let surface = compositor.create_surface(&qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surf.get_toplevel(&qh, ());
        let child_surface = compositor.create_surface(&qh, ());
        let _subsurface = subcompositor.get_subsurface(&child_surface, &surface, &qh, ());
        child_surface.commit();
        surface.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.windows.len(), 1);

        // Register both a regular inhibitor-respecting notification and a v2 input-only
        // notification with a 5-second timeout.
        let reg_notif = notifier.get_idle_notification(5_000, &seat, &qh, true);
        let input_notif = notifier.get_input_idle_notification(5_000, &seat, &qh, false);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.idle_tracker.notification_count(), 2);

        // Attach TWO reference-counted inhibitors on the child subsurface (testing subsurface
        // root resolution AND ref-counting).
        let inh1 = inhibit_mgr.create_inhibitor(&child_surface, &qh, ());
        let inh2 = inhibit_mgr.create_inhibitor(&child_surface, &qh, ());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            state.idle_tracker.is_inhibited(),
            "inhibitor on subsurface of visible workspace-1 window must inhibit idle"
        );
        assert_eq!(state.idle_tracker.total_inhibitor_count(), 2);

        // Destroying only one inhibitor must keep inhibition active (refcount 2 -> 1).
        inh1.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.idle_tracker.is_inhibited());
        assert_eq!(state.idle_tracker.total_inhibitor_count(), 1);

        // Polling +10s while inhibited: ONLY input_notif fires Idled; reg_notif stays active.
        let t_future = Instant::now() + Duration::from_secs(10);
        state.poll_idle_notifications(t_future);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(client.regular_events.is_empty());
        assert_eq!(client.input_events, vec![NotifEvent::Idled]);

        // Pointer motion counts as user activity and wakes input_notif.
        state.apply_pointer_motion((42.0, 42.0).into(), 100);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.input_events,
            vec![NotifEvent::Idled, NotifEvent::Resumed]
        );

        // Switching to workspace 2 hides the workspace-1 window -> MUST un-inhibit idle.
        state.dispatch(Action::SwitchWorkspace(2));
        assert!(
            !state.idle_tracker.is_inhibited(),
            "moving away from inhibiting window's workspace must un-inhibit idle"
        );

        // Now polling +10s fires Idled for BOTH regular and input notifications.
        let t_ws2 = Instant::now() + Duration::from_secs(10);
        state.poll_idle_notifications(t_ws2);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.regular_events, vec![NotifEvent::Idled]);
        assert_eq!(
            client.input_events,
            vec![NotifEvent::Idled, NotifEvent::Resumed, NotifEvent::Idled]
        );

        // Switching back to workspace 1 re-inhibits idle and emits Resumed for reg_notif!
        state.dispatch(Action::SwitchWorkspace(1));
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            state.idle_tracker.is_inhibited(),
            "switching back to workspace 1 must re-inhibit idle"
        );
        assert_eq!(
            client.regular_events,
            vec![NotifEvent::Idled, NotifEvent::Resumed]
        );

        // Locking the session hides background app windows -> MUST clear inhibition so DPMS off
        // can still trigger on the lock screen!
        let lock_mgr = client
            .lock_manager
            .clone()
            .expect("ext_session_lock_manager_v1");
        let lock = lock_mgr.lock(&qh, ());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!client.lock_confirmed);
        assert!(state.mark_all_outputs_locked_frame_presented());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(client.lock_confirmed);
        assert!(state.core.is_locked());
        assert!(
            !state.idle_tracker.is_inhibited(),
            "background window inhibitor must be inactive while session is locked"
        );

        // Unlocking restores workspace-1 visibility and re-activates the window's inhibitor.
        lock.unlock_and_destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.core.is_locked());
        assert!(
            state.idle_tracker.is_inhibited(),
            "unlocking must re-evaluate visible window inhibitors"
        );

        // Destroying the remaining inhibitor clears inhibition cleanly.
        inh2.destroy();
        reg_notif.destroy();
        input_notif.destroy();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.idle_tracker.is_inhibited());
        assert_eq!(state.idle_tracker.inhibitor_surface_count(), 0);
        assert_eq!(state.idle_tracker.notification_count(), 0);
    }

    #[test]
    fn input_activity_wakes_on_lid_open_and_presses_but_ignores_lid_close_and_releases() {
        use smithay::backend::input::{
            ButtonState, Device, DeviceCapability, Event as InputEventTrait, InputBackend,
            InputEvent, KeyState, Keycode, Switch, SwitchState, SwitchToggleEvent, UnusedEvent,
        };

        #[derive(Debug, Clone, PartialEq, Eq, Hash)]
        struct DummyDevice;
        impl Device for DummyDevice {
            fn id(&self) -> String {
                "dummy".to_owned()
            }
            fn name(&self) -> String {
                "dummy".to_owned()
            }
            fn has_capability(&self, _: DeviceCapability) -> bool {
                false
            }
            fn usb_id(&self) -> Option<(u32, u32)> {
                None
            }
            fn syspath(&self) -> Option<std::path::PathBuf> {
                None
            }
        }

        struct DummySwitchEvent {
            switch: Option<Switch>,
            state: SwitchState,
            time: u64,
        }
        impl InputEventTrait<SwitchTestBackend> for DummySwitchEvent {
            fn time(&self) -> u64 {
                self.time
            }
            fn device(&self) -> DummyDevice {
                DummyDevice
            }
        }
        impl SwitchToggleEvent<SwitchTestBackend> for DummySwitchEvent {
            fn switch(&self) -> Option<Switch> {
                self.switch
            }
            fn state(&self) -> SwitchState {
                self.state
            }
        }

        struct SwitchTestBackend;
        impl InputBackend for SwitchTestBackend {
            type Device = DummyDevice;
            type KeyboardKeyEvent = UnusedEvent;
            type PointerAxisEvent = UnusedEvent;
            type PointerButtonEvent = UnusedEvent;
            type PointerMotionEvent = UnusedEvent;
            type PointerMotionAbsoluteEvent = UnusedEvent;
            type GestureSwipeBeginEvent = UnusedEvent;
            type GestureSwipeUpdateEvent = UnusedEvent;
            type GestureSwipeEndEvent = UnusedEvent;
            type GesturePinchBeginEvent = UnusedEvent;
            type GesturePinchUpdateEvent = UnusedEvent;
            type GesturePinchEndEvent = UnusedEvent;
            type GestureHoldBeginEvent = UnusedEvent;
            type GestureHoldEndEvent = UnusedEvent;
            type TouchDownEvent = UnusedEvent;
            type TouchUpEvent = UnusedEvent;
            type TouchMotionEvent = UnusedEvent;
            type TouchCancelEvent = UnusedEvent;
            type TouchFrameEvent = UnusedEvent;
            type TabletToolAxisEvent = UnusedEvent;
            type TabletToolProximityEvent = UnusedEvent;
            type TabletToolTipEvent = UnusedEvent;
            type TabletToolButtonEvent = UnusedEvent;
            type SwitchToggleEvent = DummySwitchEvent;
            type SpecialEvent = UnusedEvent;
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-idle-input-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect client");
        let mut queue = conn.new_event_queue::<IdleTestClient>();
        let qh = queue.handle();
        let mut client = IdleTestClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let seat = client.seat.clone().expect("wl_seat");
        let notifier = client.idle_notifier.clone().expect("ext_idle_notifier_v1");
        let _notif = notifier.get_idle_notification(1_000, &seat, &qh, true);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        // Fire Idled.
        state.poll_idle_notifications(Instant::now() + Duration::from_secs(5));
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.regular_events, vec![NotifEvent::Idled]);

        // Lid CLOSED (`SwitchState::On`) MUST NOT wake idle.
        state.handle_input_event::<SwitchTestBackend>(InputEvent::SwitchToggle {
            event: DummySwitchEvent {
                switch: Some(Switch::Lid),
                state: SwitchState::On,
                time: 10,
            },
        });
        // Key RELEASED MUST NOT wake idle.
        state.handle_key_event(Keycode::new(38), KeyState::Released, 11);
        // Pointer button RELEASED MUST NOT wake idle.
        state.apply_pointer_button(0x110, ButtonState::Released, 12);
        // Hardware power/sleep/suspend keys (evdev 116/142/205 + XKB 8) MUST NOT wake idle.
        state.handle_key_event(Keycode::new(124), KeyState::Pressed, 13);
        state.handle_key_event(Keycode::new(124), KeyState::Released, 14);
        state.handle_key_event(Keycode::new(150), KeyState::Pressed, 15);
        state.handle_key_event(Keycode::new(150), KeyState::Released, 16);
        state.handle_key_event(Keycode::new(213), KeyState::Pressed, 17);
        state.handle_key_event(Keycode::new(213), KeyState::Released, 18);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.regular_events,
            vec![NotifEvent::Idled],
            "lid close, key/button releases, and power/sleep/suspend keys must NOT emit resumed"
        );

        // Lid OPENED (`SwitchState::Off`) MUST wake idle.
        state.handle_input_event::<SwitchTestBackend>(InputEvent::SwitchToggle {
            event: DummySwitchEvent {
                switch: Some(Switch::Lid),
                state: SwitchState::Off,
                time: 20,
            },
        });
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            client.regular_events,
            vec![NotifEvent::Idled, NotifEvent::Resumed]
        );

        // Idle again, then wake via KeyState::Pressed.
        state.poll_idle_notifications(Instant::now() + Duration::from_secs(5));
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.regular_events.len(), 3);
        state.handle_key_event(Keycode::new(38), KeyState::Pressed, 30);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.regular_events.last(), Some(&NotifEvent::Resumed));

        // Idle again, then wake via ButtonState::Pressed.
        state.poll_idle_notifications(Instant::now() + Duration::from_secs(5));
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.regular_events.len(), 5);
        state.apply_pointer_button(0x110, ButtonState::Pressed, 40);
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.regular_events.last(), Some(&NotifEvent::Resumed));
    }

    #[test]
    fn uncommitted_lock_surface_cannot_inhibit_idle_until_frame_committed() {
        use std::os::fd::AsFd;

        use rustix::fs::{MemfdFlags, memfd_create};
        use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool};
        use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
            self, ExtSessionLockSurfaceV1,
        };

        #[derive(Default)]
        struct LockInhibitClient {
            compositor: Option<wl_compositor::WlCompositor>,
            shm: Option<wl_shm::WlShm>,
            output: Option<wl_output::WlOutput>,
            inhibit_mgr: Option<ZwpIdleInhibitManagerV1>,
            lock_mgr: Option<ExtSessionLockManagerV1>,
            configured: Option<(u32, u32)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for LockInhibitClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        "wl_output" => {
                            state.output = Some(registry.bind(name, version.min(4), qh, ()));
                        }
                        "zwp_idle_inhibit_manager_v1" => {
                            state.inhibit_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        "ext_session_lock_manager_v1" => {
                            state.lock_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm::WlShm, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_shm::WlShm,
                _: wl_shm::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm_pool::WlShmPool, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_shm_pool::WlShmPool,
                _: wl_shm_pool::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_buffer::WlBuffer, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_buffer::WlBuffer,
                _: wl_buffer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_output::WlOutput, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_output::WlOutput,
                _: wl_output::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpIdleInhibitManagerV1, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &ZwpIdleInhibitManagerV1,
                _: zwp_idle_inhibit_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpIdleInhibitorV1, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &ZwpIdleInhibitorV1,
                _: zwp_idle_inhibitor_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtSessionLockManagerV1, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &ExtSessionLockManagerV1,
                _: ext_session_lock_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtSessionLockV1, ()> for LockInhibitClient {
            fn event(
                _: &mut Self,
                _: &ExtSessionLockV1,
                _: ext_session_lock_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtSessionLockSurfaceV1, ()> for LockInhibitClient {
            fn event(
                state: &mut Self,
                surf: &ExtSessionLockSurfaceV1,
                event: ext_session_lock_surface_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_session_lock_surface_v1::Event::Configure {
                    serial,
                    width,
                    height,
                } = event
                {
                    surf.ack_configure(serial);
                    state.configured = Some((width, height));
                }
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-idle-lock-commit-test".to_owned(),
            Size::new(320, 240),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (srv, cli) = UnixStream::pair().expect("socket pair");
        let _srv_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<LockInhibitClient>();
        let qh = queue.handle();
        let mut client = LockInhibitClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump_cli = |display: &mut Display<KylverState>,
                        state: &mut KylverState,
                        conn: &Connection,
                        queue: &mut wayland_client::EventQueue<LockInhibitClient>,
                        client: &mut LockInhibitClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("compositor");
        let shm = client.shm.clone().expect("shm");
        let output = client.output.clone().expect("output");
        let inhibit_mgr = client.inhibit_mgr.clone().expect("inhibit_mgr");
        let lock_mgr = client.lock_mgr.clone().expect("lock_mgr");

        let lock = lock_mgr.lock(&qh, ());
        let lock_wl = compositor.create_surface(&qh, ());
        let _lock_surf = lock.get_lock_surface(&lock_wl, &output, &qh, ());
        let _inhibitor = inhibit_mgr.create_inhibitor(&lock_wl, &qh, ());
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.mark_all_outputs_locked_frame_presented());
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(state.core.is_locked());
        assert!(
            !state.idle_tracker.is_inhibited(),
            "uncommitted black-censored lock surface must NOT inhibit idle"
        );

        let (w, h) = client.configured.expect("lock surface configure");
        let stride = (w * 4) as i32;
        let byte_len = (w * h * 4) as usize;
        let fd = memfd_create(c"kylver-lock-inhibit-test", MemfdFlags::CLOEXEC).expect("memfd");
        let file = std::fs::File::from(fd);
        file.set_len(byte_len as u64).expect("set_len");
        let pool = shm.create_pool(file.as_fd(), byte_len as i32, &qh, ());
        let buf = pool.create_buffer(
            0,
            w as i32,
            h as i32,
            stride,
            wl_shm::Format::Argb8888,
            &qh,
            (),
        );
        lock_wl.attach(Some(&buf), 0, 0);
        lock_wl.commit();
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(
            state.idle_tracker.is_inhibited(),
            "committed lock surface with explicit inhibitor must inhibit idle"
        );
    }

    #[test]
    fn headless_wayland_e2e_idle_notify_inhibit_workspace_switch_and_v4_shell_control() {
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
            DpmsMode as ClientDpmsMode, Event as ShellMgrEvent, KylverShellManagerV1,
        };

        use crate::{BackendKind, CompositorConfig, spawn_headless};

        #[derive(Default)]
        struct HeadlessShellClient {
            version: Option<u32>,
            manager: Option<KylverShellManagerV1>,
            dpms_events: Vec<(String, bool)>,
            lock_events: Vec<(bool, bool)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for HeadlessShellClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.version = Some(version);
                    state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                        name,
                        version.min(4),
                        qh,
                        (),
                    ));
                }
            }
        }

        impl Dispatch<KylverShellManagerV1, ()> for HeadlessShellClient {
            fn event(
                state: &mut Self,
                _: &KylverShellManagerV1,
                event: ShellMgrEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    ShellMgrEvent::DpmsChanged {
                        output_name,
                        powered,
                    } => state.dpms_events.push((output_name, powered != 0)),
                    ShellMgrEvent::LockStateChanged { locked, secure } => {
                        state.lock_events.push((locked != 0, secure != 0));
                    }
                    _ => {}
                }
            }
        }

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let wayland_sock = tmp.path().join("kylver-idle-e2e.sock");
        let handle = spawn_headless(CompositorConfig {
            backend: BackendKind::Headless,
            socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
            initial_size: Size::new(1280, 720),
            user_theme_path: Some(tmp.path().join("theme.toml")),
            ..CompositorConfig::default()
        })
        .expect("spawn headless compositor");

        // Connect an unprivileged app client binding ext_idle_notifier_v1 + zwp_idle_inhibit_manager_v1.
        let app_stream = UnixStream::connect(handle.socket_path()).expect("connect app socket");
        let app_conn = Connection::from_socket(app_stream).expect("app wayland connection");
        let mut app_queue = app_conn.new_event_queue::<IdleTestClient>();
        let app_qh = app_queue.handle();
        let mut app = IdleTestClient::default();
        let _app_reg = app_conn.display().get_registry(&app_qh, ());
        app_queue.roundtrip(&mut app).expect("app roundtrip");

        assert_eq!(app.idle_notifier_version, Some(2));
        let compositor = app.compositor.clone().expect("wl_compositor");
        let wm_base = app.wm_base.clone().expect("xdg_wm_base");
        let seat = app.seat.clone().expect("wl_seat");
        let notifier = app.idle_notifier.clone().expect("ext_idle_notifier_v1");
        let inhibit_mgr = app
            .inhibit_manager
            .clone()
            .expect("zwp_idle_inhibit_manager_v1");

        // Connect a trusted v4 shell client over the headless control channel.
        let shell_cli = handle
            .connect_trusted_shell()
            .expect("connect trusted shell");
        let shell_conn = Connection::from_socket(shell_cli).expect("shell connection");
        let mut shell_queue = shell_conn.new_event_queue::<HeadlessShellClient>();
        let shell_qh = shell_queue.handle();
        let mut shell = HeadlessShellClient::default();
        let _shell_reg = shell_conn.display().get_registry(&shell_qh, ());
        shell_queue.roundtrip(&mut shell).expect("shell roundtrip");
        assert_eq!(shell.version, Some(6));
        let shell_mgr = shell.manager.clone().expect("v4 shell manager");

        // Map a toplevel window on workspace 1 and inhibit idle on its surface.
        let surface = compositor.create_surface(&app_qh, ());
        let xdg_surf = wm_base.get_xdg_surface(&surface, &app_qh, ());
        let _toplevel = xdg_surf.get_toplevel(&app_qh, ());
        surface.commit();
        app_queue.roundtrip(&mut app).expect("map toplevel");

        let _inhibitor = inhibit_mgr.create_inhibitor(&surface, &app_qh, ());
        let _reg_notif = notifier.get_idle_notification(60, &seat, &app_qh, true);
        let _input_notif = notifier.get_input_idle_notification(60, &seat, &app_qh, false);
        app_queue.roundtrip(&mut app).expect("register timers");

        // Wait up to 1s for `input_notif` to fire Idled while `reg_notif` remains inhibited.
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && app.input_events.is_empty() {
            std::thread::sleep(Duration::from_millis(15));
            app_queue.roundtrip(&mut app).expect("poll input idle");
        }
        assert_eq!(
            app.input_events,
            vec![NotifEvent::Idled],
            "get_input_idle_notification must idle even while surface inhibits idle"
        );
        assert!(
            app.regular_events.is_empty(),
            "get_idle_notification must stay active while inhibiting window is on workspace 1"
        );

        // Switch to workspace 2 via v4 shell manager -> un-inhibits idle; `reg_notif` fires Idled.
        shell_mgr.switch_workspace(2);
        shell_queue
            .roundtrip(&mut shell)
            .expect("switch to workspace 2");
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && app.regular_events.is_empty() {
            std::thread::sleep(Duration::from_millis(15));
            app_queue.roundtrip(&mut app).expect("poll ws2 idle");
        }
        assert_eq!(
            app.regular_events,
            vec![NotifEvent::Idled],
            "moving away from inhibiting window's workspace must un-inhibit idle"
        );

        // Switch back to workspace 1 -> re-inhibits idle and delivers Resumed.
        shell_mgr.switch_workspace(1);
        shell_queue
            .roundtrip(&mut shell)
            .expect("switch back to workspace 1");
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && app.regular_events.len() < 2 {
            std::thread::sleep(Duration::from_millis(15));
            app_queue.roundtrip(&mut app).expect("poll ws1 resume");
        }
        assert_eq!(
            app.regular_events,
            vec![NotifEvent::Idled, NotifEvent::Resumed]
        );

        // Exercise v4 set_dpms + request_lock end-to-end and verify dpms_changed + lock_state_changed.
        shell_mgr.set_dpms(ClientDpmsMode::Off, String::new());
        shell_mgr.set_dpms(ClientDpmsMode::On, String::new());
        shell_mgr.request_lock();
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline
            && (shell.dpms_events.len() < 2 || shell.lock_events.is_empty())
        {
            std::thread::sleep(Duration::from_millis(10));
            shell_queue
                .roundtrip(&mut shell)
                .expect("poll shell v4 events");
        }
        assert_eq!(
            shell.dpms_events,
            vec![
                ("kylver-0".to_owned(), false),
                ("kylver-0".to_owned(), true)
            ]
        );
        assert_eq!(shell.lock_events, vec![(true, false)]);

        handle.stop().expect("stop headless compositor");
    }

    #[test]
    fn roleless_surface_inhibits_idle_when_unlocked_and_respects_lock_and_unmapped_toplevels() {
        use std::os::fd::AsFd;

        use rustix::fs::{MemfdFlags, memfd_create};
        use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool};
        use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
            self, ExtSessionLockSurfaceV1,
        };

        #[derive(Default)]
        struct RolelessInhibitClient {
            compositor: Option<wl_compositor::WlCompositor>,
            shm: Option<wl_shm::WlShm>,
            output: Option<wl_output::WlOutput>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            inhibit_mgr: Option<ZwpIdleInhibitManagerV1>,
            lock_mgr: Option<ExtSessionLockManagerV1>,
            lock_configured: Option<(u32, u32)>,
            xdg_configure_count: usize,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for RolelessInhibitClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        "wl_output" => {
                            state.output = Some(registry.bind(name, version.min(4), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
                        }
                        "zwp_idle_inhibit_manager_v1" => {
                            state.inhibit_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        "ext_session_lock_manager_v1" => {
                            state.lock_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm::WlShm, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_shm::WlShm,
                _: wl_shm::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm_pool::WlShmPool, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_shm_pool::WlShmPool,
                _: wl_shm_pool::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_buffer::WlBuffer, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_buffer::WlBuffer,
                _: wl_buffer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_output::WlOutput, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &wl_output::WlOutput,
                _: wl_output::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for RolelessInhibitClient {
            fn event(
                state: &mut Self,
                surf: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    state.xdg_configure_count += 1;
                    surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &xdg_toplevel::XdgToplevel,
                _: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpIdleInhibitManagerV1, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &ZwpIdleInhibitManagerV1,
                _: zwp_idle_inhibit_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ZwpIdleInhibitorV1, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &ZwpIdleInhibitorV1,
                _: zwp_idle_inhibitor_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtSessionLockManagerV1, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &ExtSessionLockManagerV1,
                _: ext_session_lock_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtSessionLockV1, ()> for RolelessInhibitClient {
            fn event(
                _: &mut Self,
                _: &ExtSessionLockV1,
                _: ext_session_lock_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtSessionLockSurfaceV1, ()> for RolelessInhibitClient {
            fn event(
                state: &mut Self,
                surf: &ExtSessionLockSurfaceV1,
                event: ext_session_lock_surface_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_session_lock_surface_v1::Event::Configure {
                    serial,
                    width,
                    height,
                } = event
                {
                    surf.ack_configure(serial);
                    state.lock_configured = Some((width, height));
                }
            }
        }

        let attach_shm = |shm: &wl_shm::WlShm,
                          qh: &QueueHandle<RolelessInhibitClient>,
                          surf: &wl_surface::WlSurface,
                          w: u32,
                          h: u32| {
            let stride = (w * 4) as i32;
            let byte_len = (w * h * 4) as usize;
            let fd =
                memfd_create(c"kylver-roleless-inhibit-test", MemfdFlags::CLOEXEC).expect("memfd");
            let file = std::fs::File::from(fd);
            file.set_len(byte_len as u64).expect("set_len");
            let pool = shm.create_pool(file.as_fd(), byte_len as i32, qh, ());
            let buf = pool.create_buffer(
                0,
                w as i32,
                h as i32,
                stride,
                wl_shm::Format::Argb8888,
                qh,
                (),
            );
            surf.attach(Some(&buf), 0, 0);
            surf.commit();
            (file, pool, buf)
        };

        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-idle-roleless-test".to_owned(),
            Size::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let (srv, cli) = UnixStream::pair().expect("socket pair");
        let _srv_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli).expect("connect");
        let mut queue = conn.new_event_queue::<RolelessInhibitClient>();
        let qh = queue.handle();
        let mut client = RolelessInhibitClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump_cli = |display: &mut Display<KylverState>,
                        state: &mut KylverState,
                        conn: &Connection,
                        queue: &mut wayland_client::EventQueue<RolelessInhibitClient>,
                        client: &mut RolelessInhibitClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);

        let compositor = client.compositor.clone().expect("compositor");
        let shm = client.shm.clone().expect("shm");
        let output = client.output.clone().expect("output");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let inhibit_mgr = client.inhibit_mgr.clone().expect("inhibit_mgr");
        let lock_mgr = client.lock_mgr.clone().expect("lock_mgr");

        // 1. Plain role-less wl_surface with inhibitor (never committed): MUST inhibit idle.
        let roleless_surf = compositor.create_surface(&qh, ());
        let roleless_inh = inhibit_mgr.create_inhibitor(&roleless_surf, &qh, ());
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.idle_tracker.total_inhibitor_count(), 1);
        assert!(
            state.idle_tracker.is_inhibited(),
            "role-less wl_surface inhibitor (never committed) must inhibit idle while unlocked"
        );

        // 2. Empty commit on role-less wl_surface: MUST remain inhibited.
        roleless_surf.commit();
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.idle_tracker.total_inhibitor_count(), 1);
        assert!(
            state.idle_tracker.is_inhibited(),
            "role-less wl_surface inhibitor must remain active after empty commit"
        );

        // 3. Locking session MUST suppress role-less inhibitor; only committed lock-surface
        //    inhibitors remain active while locked.
        let lock = lock_mgr.lock(&qh, ());
        let lock_wl = compositor.create_surface(&qh, ());
        let _lock_surf = lock.get_lock_surface(&lock_wl, &output, &qh, ());
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.mark_all_outputs_locked_frame_presented());
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.core.is_locked());
        assert!(
            !state.idle_tracker.is_inhibited(),
            "role-less wl_surface inhibitor must NOT inhibit idle while session is locked"
        );

        // Committing a lock surface with its own inhibitor still inhibits while locked.
        let lock_inh = inhibit_mgr.create_inhibitor(&lock_wl, &qh, ());
        let (lw, lh) = client.lock_configured.expect("lock surface configure");
        let _lock_buf = attach_shm(&shm, &qh, &lock_wl, lw, lh);
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.idle_tracker.is_inhibited());

        // Destroying lock-surface inhibitor drops inhibition again while locked.
        lock_inh.destroy();
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.idle_tracker.is_inhibited());

        // 4. Unlocking restores role-less inhibition automatically while still alive.
        lock.unlock_and_destroy();
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.core.is_locked());
        assert!(
            state.idle_tracker.is_inhibited(),
            "unlocking session must restore active role-less inhibitor"
        );

        // 5. Destroying the inhibitor clears inhibition cleanly.
        roleless_inh.destroy();
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!state.idle_tracker.is_inhibited());
        assert_eq!(state.idle_tracker.total_inhibitor_count(), 0);

        // 6. Destroying the role-less wl_surface directly (without destroying the inhibitor first)
        //    must also immediately clear inhibition.
        let roleless_surf2 = compositor.create_surface(&qh, ());
        let _roleless_inh2 = inhibit_mgr.create_inhibitor(&roleless_surf2, &qh, ());
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.idle_tracker.is_inhibited());
        roleless_surf2.destroy();
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            !state.idle_tracker.is_inhibited(),
            "destroying a role-less wl_surface must immediately clear idle inhibition"
        );

        // 7. Hidden-workspace and null-buffer-unmapped xdg_toplevels retain the `xdg_toplevel`
        //    role and MUST NOT be treated as role-less inhibitors (#147 + #152 interaction).
        let tl_surf = compositor.create_surface(&qh, ());
        let tl_xdg = wm_base.get_xdg_surface(&tl_surf, &qh, ());
        let _tl = tl_xdg.get_toplevel(&qh, ());
        tl_surf.commit();
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        let _tl_buf1 = attach_shm(&shm, &qh, &tl_surf, 320, 240);
        let _tl_inh = inhibit_mgr.create_inhibitor(&tl_surf, &qh, ());
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.windows.len(), 1);
        assert!(state.idle_tracker.is_inhibited());

        // Hidden workspace -> NOT inhibited.
        state.dispatch(Action::SwitchWorkspace(2));
        assert!(!state.idle_tracker.is_inhibited());
        state.dispatch(Action::SwitchWorkspace(1));
        assert!(state.idle_tracker.is_inhibited());

        // Null-buffer unmap -> unmanaged AND NOT inhibited (role is still "xdg_toplevel").
        tl_surf.attach(None, 0, 0);
        tl_surf.commit();
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(state.windows.is_empty());
        assert!(
            !state.idle_tracker.is_inhibited(),
            "unmapped xdg_toplevel retains its role and must NOT inhibit idle"
        );

        // Remap via initial empty commit + new buffer -> re-mapped AND inhibits again.
        let cfg_before = client.xdg_configure_count;
        tl_surf.commit();
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            client.xdg_configure_count > cfg_before,
            "remapping unmapped toplevel must receive a fresh configure"
        );
        assert!(
            !state.idle_tracker.is_inhibited(),
            "empty remap commit before buffer attach must still not inhibit idle"
        );
        let _tl_buf2 = attach_shm(&shm, &qh, &tl_surf, 320, 240);
        pump_cli(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(state.windows.len(), 1);
        assert!(
            state.idle_tracker.is_inhibited(),
            "remapped xdg_toplevel on visible workspace must inhibit idle again"
        );
    }
}
