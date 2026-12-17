// SPDX-License-Identifier: MIT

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
};
use tracing::{debug, warn};

use crate::state::KylverState;

mod inhibitors;
mod timing;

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
}

/// Compositor runtime coordinating `ext-idle-notify-v1` (v2) Wayland resources and
/// reference-counted `zwp_idle_inhibit_manager_v1` inhibiting surfaces.
#[derive(Debug, Default)]
pub struct IdleTracker {
    clock: IdleClockCore,
    notifications: HashMap<IdleNotificationId, ExtIdleNotificationV1>,
    inhibiting_surfaces: HashMap<ObjectId, (WlSurface, usize)>,
    /// Last effective roots, used to detect membership changes even while still inhibited.
    pub(crate) active_roots: Vec<ObjectId>,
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

#[cfg(test)]
mod tests;

#[cfg(test)]
mod test_client {
    use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool};
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        protocol::{wl_compositor, wl_output, wl_registry, wl_seat, wl_subcompositor, wl_surface},
    };
    use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
        self, ExtSessionLockSurfaceV1,
    };
    use wayland_protocols::{
        ext::{
            idle_notify::v1::client::{
                ext_idle_notification_v1::{self, ExtIdleNotificationV1},
                ext_idle_notifier_v1::ExtIdleNotifierV1,
            },
            session_lock::v1::client::{
                ext_session_lock_manager_v1::ExtSessionLockManagerV1,
                ext_session_lock_v1::{self, ExtSessionLockV1},
            },
        },
        wp::idle_inhibit::zv1::client::{
            zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
            zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
        },
        xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    };

    use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
        Event as ShellMgrEvent, KylverShellManagerV1,
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum NotifEvent {
        Idled,
        Resumed,
    }

    /// Bind only the globals used by each scenario, at its original protocol versions.
    #[derive(Default, PartialEq, Eq)]
    pub(super) enum Profile {
        #[default]
        Notifications,
        LockSurface,
        Roleless,
    }

    impl Profile {
        fn xdg_version(&self) -> Option<u32> {
            match self {
                Self::Notifications => Some(6),
                Self::LockSurface => None,
                Self::Roleless => Some(5),
            }
        }
    }

    #[derive(Default)]
    pub(super) struct IdleTestClient {
        pub(super) profile: Profile,
        shm: Option<wl_shm::WlShm>,
        lock_configured: Option<(u32, u32)>,
        pub(super) xdg_configure_count: usize,
        pub(super) compositor: Option<wl_compositor::WlCompositor>,
        pub(super) subcompositor: Option<wl_subcompositor::WlSubcompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        seat: Option<wl_seat::WlSeat>,
        output: Option<wl_output::WlOutput>,
        pub(super) idle_notifier_version: Option<u32>,
        idle_notifier: Option<ExtIdleNotifierV1>,
        pub(super) inhibit_manager: Option<ZwpIdleInhibitManagerV1>,
        pub(super) lock_manager: Option<ExtSessionLockManagerV1>,
        pub(super) regular_events: Vec<NotifEvent>,
        pub(super) input_events: Vec<NotifEvent>,
        pub(super) lock_confirmed: bool,
    }

    impl IdleTestClient {
        pub(super) fn new(profile: Profile) -> Self {
            Self {
                profile,
                ..Self::default()
            }
        }

        pub(super) fn wm_base(&self) -> xdg_wm_base::XdgWmBase {
            self.wm_base.clone().expect("xdg_wm_base")
        }

        pub(super) fn notification_globals(&self) -> (wl_seat::WlSeat, ExtIdleNotifierV1) {
            let seat = self.seat.clone().expect("wl_seat");
            let notifier = self.idle_notifier.clone().expect("ext_idle_notifier_v1");
            (seat, notifier)
        }

        pub(super) fn surface_globals(
            &self,
        ) -> (
            wl_compositor::WlCompositor,
            wl_shm::WlShm,
            wl_output::WlOutput,
        ) {
            let compositor = self.compositor.clone().expect("compositor");
            let shm = self.shm.clone().expect("shm");
            let output = self.output.clone().expect("output");
            (compositor, shm, output)
        }

        pub(super) fn lock_managers(&self) -> (ZwpIdleInhibitManagerV1, ExtSessionLockManagerV1) {
            let inhibit_mgr = self.inhibit_manager.clone().expect("inhibit_mgr");
            let lock_mgr = self.lock_manager.clone().expect("lock_mgr");
            (inhibit_mgr, lock_mgr)
        }

        pub(super) fn lock_size(&self) -> (u32, u32) {
            self.lock_configured.expect("lock surface configure")
        }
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
            let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            else {
                return;
            };
            let notifications = state.profile == Profile::Notifications;
            match interface.as_str() {
                "wl_shm" if !notifications => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_subcompositor" if notifications => {
                    state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = state
                        .profile
                        .xdg_version()
                        .map(|max_version| registry.bind(name, version.min(max_version), qh, ()));
                }
                "wl_seat" if notifications => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                "wl_output" => {
                    state.output = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "ext_idle_notifier_v1" if notifications => {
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

    wayland_client::delegate_noop!(IdleTestClient: ignore wl_compositor::WlCompositor);
    wayland_client::delegate_noop!(IdleTestClient: ignore wl_surface::WlSurface);
    wayland_client::delegate_noop!(IdleTestClient: ignore wl_output::WlOutput);
    wayland_client::delegate_noop!(IdleTestClient: ignore xdg_toplevel::XdgToplevel);
    wayland_client::delegate_noop!(IdleTestClient: ignore ZwpIdleInhibitManagerV1);
    wayland_client::delegate_noop!(IdleTestClient: ignore ZwpIdleInhibitorV1);
    wayland_client::delegate_noop!(IdleTestClient: ignore ExtSessionLockManagerV1);
    wayland_client::delegate_noop!(IdleTestClient: ignore wl_subcompositor::WlSubcompositor);
    wayland_client::delegate_noop!(IdleTestClient: ignore wayland_client::protocol::wl_subsurface::WlSubsurface);
    wayland_client::delegate_noop!(IdleTestClient: ignore wl_seat::WlSeat);
    wayland_client::delegate_noop!(IdleTestClient: ignore ExtIdleNotifierV1);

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
            state: &mut Self,
            surf: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                if state.profile == Profile::Roleless {
                    state.xdg_configure_count += 1;
                }
                surf.ack_configure(serial);
            }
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
    impl Dispatch<ExtSessionLockV1, ()> for IdleTestClient {
        fn event(
            state: &mut Self,
            _: &ExtSessionLockV1,
            event: ext_session_lock_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if state.profile == Profile::Notifications
                && matches!(event, ext_session_lock_v1::Event::Locked)
            {
                state.lock_confirmed = true;
            }
        }
    }

    wayland_client::delegate_noop!(IdleTestClient: ignore wl_shm::WlShm);
    wayland_client::delegate_noop!(IdleTestClient: ignore wl_shm_pool::WlShmPool);
    wayland_client::delegate_noop!(IdleTestClient: ignore wl_buffer::WlBuffer);
    impl Dispatch<ExtSessionLockSurfaceV1, ()> for IdleTestClient {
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

    #[derive(Default)]
    pub(super) struct HeadlessShellClient {
        pub(super) version: Option<u32>,
        pub(super) manager: Option<KylverShellManagerV1>,
        pub(super) dpms_events: Vec<(String, bool)>,
        pub(super) lock_events: Vec<(bool, bool)>,
        pub(super) idle_apps: Vec<String>,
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
                state.manager =
                    Some(registry.bind::<KylverShellManagerV1, _, _>(name, version.min(4), qh, ()));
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
                ShellMgrEvent::StateSnapshot { json_payload } => {
                    state.read_snapshot(json_payload.as_bytes());
                }
                ShellMgrEvent::StateSnapshotFd { memfd, byte_size } => {
                    use std::os::unix::fs::FileExt;
                    let mut payload = vec![0; byte_size as usize];
                    std::fs::File::from(memfd)
                        .read_exact_at(&mut payload, 0)
                        .expect("snapshot");
                    state.read_snapshot(&payload);
                }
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

    impl HeadlessShellClient {
        fn read_snapshot(&mut self, payload: &[u8]) {
            let snapshot: kylver_protocol::ipc::CompositorSnapshot =
                serde_json::from_slice(payload).expect("snapshot");
            self.idle_apps = snapshot.wayland_inhibitors;
        }
    }
}
