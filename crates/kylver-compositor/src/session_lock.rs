//! Compositor `ext-session-lock-v1` server runtime, direct protocol dispatch, per-output lock
//! surface tracking, commit-readiness evaluation, dead-man crash detection, and exclusive lock
//! input routing.
//!
//! We implement `ext-session-lock-v1` directly on [`KylverState`] rather than delegating through
//! Smithay 0.7.0's `SessionLockManagerState`, because Smithay 0.7.0's `UnlockAndDestroy` handler
//! omits `return;` after posting `Error::InvalidUnlock` and its `GetLockSurface` handler does not
//! validate active lock ownership or prune dead outputs across crashes.

use std::collections::{HashMap, HashSet};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use kylver_core::{Action, OutputId, SessionLockPhase};
use smithay::{
    backend::renderer::buffer_dimensions,
    desktop::PopupManager,
    input::{
        keyboard::xkb,
        pointer::{CursorImageStatus, MotionEvent},
    },
    reexports::{
        wayland_protocols::ext::session_lock::v1::server::{
            ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
            ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
            ext_session_lock_v1::{self, ExtSessionLockV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::{ClientId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{IsAlive, Logical, Point, SERIAL_COUNTER, Serial, Size},
    wayland::{
        compositor::{self, BufferAssignment, SurfaceAttributes},
        selection::{data_device::set_data_device_focus, primary_selection::set_primary_focus},
        viewporter::ViewportCachedState,
    },
};
use tracing::{debug, info, warn};

use crate::{focus::FocusTarget, state::KylverState, xwayland::ManagedWindow};

/// Wayland surface role name assigned to `ext_session_lock_surface_v1` surfaces.
pub const LOCK_SURFACE_ROLE: &str = "ext_session_lock_surface_v1";

/// Protocol version advertised for `ext_session_lock_manager_v1`.
const SESSION_LOCK_MANAGER_VERSION: u32 = 1;

/// Registers the `ext_session_lock_manager_v1` Wayland global on `display_handle`.
pub fn register_session_lock_global(display_handle: &DisplayHandle) {
    display_handle.create_global::<KylverState, ExtSessionLockManagerV1, ()>(
        SESSION_LOCK_MANAGER_VERSION,
        (),
    );
}

/// User data attached to each `ext_session_lock_v1` Wayland resource.
#[derive(Debug)]
pub struct SessionLockUserData {
    /// Whether this lock object was accepted as the active session lock (as opposed to a
    /// competing lock rejected with `finished()` or an unlocked/crashed lock).
    active: AtomicBool,
    /// Whether `ext_session_lock_v1::locked` has been emitted for this resource.
    locked: AtomicBool,
}

impl SessionLockUserData {
    fn accepted() -> Self {
        Self {
            active: AtomicBool::new(true),
            locked: AtomicBool::new(false),
        }
    }

    fn rejected() -> Self {
        Self {
            active: AtomicBool::new(false),
            locked: AtomicBool::new(false),
        }
    }
}

/// User data attached to each `ext_session_lock_surface_v1` Wayland resource.
#[derive(Debug)]
pub struct LockSurfaceUserData {
    surface: Weak<WlSurface>,
    active: bool,
}

impl LockSurfaceUserData {
    fn active(surface: Weak<WlSurface>) -> Self {
        Self {
            surface,
            active: true,
        }
    }

    fn inert(surface: Weak<WlSurface>) -> Self {
        Self {
            surface,
            active: false,
        }
    }
}

/// Configure state sent to an `ext_session_lock_surface_v1`.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct LockSurfaceState {
    /// Configured logical `(width, height)` for the lock surface.
    pub size: Option<Size<u32, Logical>>,
}

/// A pending configure event tracked for `ext_session_lock_surface_v1.ack_configure` validation.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct LockSurfaceConfigure {
    /// Logical size communicated by the configure event.
    pub state: LockSurfaceState,
    /// Protocol serial sent in `ext_session_lock_surface_v1.configure`.
    pub serial: Serial,
}

impl LockSurfaceConfigure {
    fn new(state: LockSurfaceState) -> Self {
        Self {
            serial: SERIAL_COUNTER.next_serial(),
            state,
        }
    }
}

/// Per-`wl_surface` `ext_session_lock_surface_v1` state stored in Smithay's `SurfaceData::data_map`.
#[derive(Debug)]
struct LockSurfaceAttributes {
    surface: ExtSessionLockSurfaceV1,
    configure_serial: Option<Serial>,
    pending_configures: Vec<LockSurfaceConfigure>,
    last_acked: Option<LockSurfaceState>,
    current: LockSurfaceState,
}

impl LockSurfaceAttributes {
    fn new(surface: ExtSessionLockSurfaceV1) -> Self {
        Self {
            surface,
            configure_serial: None,
            pending_configures: Vec::new(),
            last_acked: None,
            current: LockSurfaceState::default(),
        }
    }

    fn ack_configure(&mut self, serial: Serial) -> Option<LockSurfaceConfigure> {
        let pos = self
            .pending_configures
            .iter()
            .position(|configure| configure.serial == serial)?;
        let configure = self.pending_configures[pos];
        self.pending_configures.drain(..=pos);
        self.last_acked = Some(configure.state);
        self.configure_serial = Some(serial);
        Some(configure)
    }
}

/// Handle wrapping an active `ext_session_lock_surface_v1` resource and its underlying `wl_surface`.
#[derive(Clone, Debug)]
pub struct LockSurface {
    shell_surface: ExtSessionLockSurfaceV1,
    surface: WlSurface,
}

impl PartialEq for LockSurface {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.surface == other.surface && self.shell_surface == other.shell_surface
    }
}

impl LockSurface {
    fn new(surface: WlSurface, shell_surface: ExtSessionLockSurfaceV1) -> Self {
        Self {
            shell_surface,
            surface,
        }
    }

    /// Returns `true` while both the `wl_surface` and its `ext_session_lock_surface_v1` role
    /// resource are alive.
    #[inline]
    #[must_use]
    pub fn alive(&self) -> bool {
        self.surface.alive() && self.shell_surface.is_alive()
    }

    /// Accesses the underlying [`WlSurface`].
    #[inline]
    #[must_use]
    pub fn wl_surface(&self) -> &WlSurface {
        &self.surface
    }

    /// Accesses the underlying [`ExtSessionLockSurfaceV1`] role resource.
    #[inline]
    #[must_use]
    pub fn shell_surface(&self) -> &ExtSessionLockSurfaceV1 {
        &self.shell_surface
    }

    /// Records a pending configure for `(width, height)` and sends
    /// `ext_session_lock_surface_v1.configure`.
    pub fn send_configure_size(&self, width: u32, height: u32) {
        let next_state = LockSurfaceState {
            size: Some(Size::from((width, height))),
        };
        let serial = compositor::with_states(&self.surface, |states| {
            let attrs_lock = states.data_map.get::<Mutex<LockSurfaceAttributes>>()?;
            let mut attrs = attrs_lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let configure = LockSurfaceConfigure::new(next_state);
            let serial = configure.serial;
            attrs.pending_configures.push(configure);
            Some(serial)
        });
        if let Some(serial) = serial {
            self.shell_surface.configure(serial.into(), width, height);
        }
    }
}

/// Runtime compositor policy controlling which hardware keys remain active while locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockPolicy {
    /// Whether `Ctrl+Alt+F1..F12` virtual terminal switching is allowed while the session is
    /// locked.
    pub allow_vt_switch_while_locked: bool,
    /// Whether hardware media and brightness keys (`XF86Audio*`, `XF86MonBrightness*`) are
    /// intercepted and dispatched while locked instead of being forwarded to clients.
    pub allow_media_keys: bool,
}

impl Default for LockPolicy {
    fn default() -> Self {
        Self {
            allow_vt_switch_while_locked: true,
            allow_media_keys: true,
        }
    }
}

/// Hardware media or backlight key intercepted while the session is locked (when
/// [`LockPolicy::allow_media_keys`] is enabled).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockedMediaKey {
    /// `XF86AudioRaiseVolume`.
    AudioRaiseVolume,
    /// `XF86AudioLowerVolume`.
    AudioLowerVolume,
    /// `XF86AudioMute`.
    AudioMute,
    /// `XF86AudioMicMute`.
    AudioMicMute,
    /// `XF86AudioPlay`.
    AudioPlay,
    /// `XF86AudioPause`.
    AudioPause,
    /// `XF86AudioNext`.
    AudioNext,
    /// `XF86AudioPrev`.
    AudioPrev,
    /// `XF86MonBrightnessUp`.
    MonBrightnessUp,
    /// `XF86MonBrightnessDown`.
    MonBrightnessDown,
}

/// Classifies an XKB raw keysym into an opted-in [`LockedMediaKey`] when it belongs to the
/// allowlisted hardware media/brightness keysym set.
#[must_use]
pub const fn classify_locked_media_key(raw_keysym: u32) -> Option<LockedMediaKey> {
    match raw_keysym {
        xkb::keysyms::KEY_XF86AudioRaiseVolume => Some(LockedMediaKey::AudioRaiseVolume),
        xkb::keysyms::KEY_XF86AudioLowerVolume => Some(LockedMediaKey::AudioLowerVolume),
        xkb::keysyms::KEY_XF86AudioMute => Some(LockedMediaKey::AudioMute),
        xkb::keysyms::KEY_XF86AudioMicMute => Some(LockedMediaKey::AudioMicMute),
        xkb::keysyms::KEY_XF86AudioPlay => Some(LockedMediaKey::AudioPlay),
        xkb::keysyms::KEY_XF86AudioPause => Some(LockedMediaKey::AudioPause),
        xkb::keysyms::KEY_XF86AudioNext => Some(LockedMediaKey::AudioNext),
        xkb::keysyms::KEY_XF86AudioPrev => Some(LockedMediaKey::AudioPrev),
        xkb::keysyms::KEY_XF86MonBrightnessUp => Some(LockedMediaKey::MonBrightnessUp),
        xkb::keysyms::KEY_XF86MonBrightnessDown => Some(LockedMediaKey::MonBrightnessDown),
        _ => None,
    }
}

/// Per-output `ext_session_lock_surface_v1` tracking record owned by an [`ActiveLockSession`].
#[derive(Debug, Clone)]
pub struct LockSurfaceEntry {
    /// Handle wrapping the `ext_session_lock_surface_v1` resource and its `wl_surface`.
    pub lock_surface: LockSurface,
    /// Stable compositor output identifier owning this lock surface.
    pub output_id: OutputId,
    /// Connector name of the output (e.g. `"DP-1"`, `"eDP-1"`, `"kylver-0"`).
    pub output_name: String,
    /// Logical `(width, height)` configured on this lock surface.
    pub configured_size: (u32, u32),
    /// Whether the owning locker has committed at least one valid frame (`wl_buffer` or a
    /// `kylver_rune_surface_v1` frame matching [`Self::configured_size`]).
    pub committed_frame: bool,
}

/// Live `ext-session-lock-v1` session held by a single Wayland client.
#[derive(Debug)]
pub struct ActiveLockSession {
    /// Active `ext_session_lock_v1` protocol resource for the owning locker client.
    pub lock_resource: ExtSessionLockV1,
    /// Wayland client identifier of the owning locker.
    pub client_id: ClientId,
    /// Whether `ext_session_lock_v1::locked` has been sent to the owning client.
    pub confirmed: bool,
    /// Active (enabled and powered-on) outputs that still must present a blank or lock-surface
    /// frame before `ext_session_lock_v1::locked` may be emitted.
    ///
    /// Empty once [`Self::confirmed`] is `true`.
    pub pending_locked_outputs: HashSet<OutputId>,
    /// Per-output lock surfaces keyed by compositor [`OutputId`].
    pub surfaces: HashMap<OutputId, LockSurfaceEntry>,
}

/// Compositor-side runtime state for `ext-session-lock-v1` sessions, per-output lock surfaces,
/// commit-readiness evaluation, and locked key policies.
#[derive(Debug, Default)]
pub struct SessionLockRuntime {
    /// Active lock session (either awaiting initial locked-frame presentation or confirmed), if
    /// any (`None` when unlocked, waiting for a locker to connect, or crashed).
    pub active: Option<ActiveLockSession>,
    /// Policy governing VT switching and media/brightness keys while locked.
    pub policy: LockPolicy,
    /// Queue of opted-in [`LockedMediaKey`] presses intercepted while locked for downstream
    /// audio/backlight dispatch hooks.
    pub pending_media_keys: Vec<LockedMediaKey>,
    /// Outputs currently powered off / blanked by the active backend (e.g. DRM CRTC cleared via
    /// DPMS-off or nested solid-black standby already presented).
    powered_off_outputs: HashSet<OutputId>,
    /// Whether display presentation is currently paused at the session level (e.g. DRM VT
    /// switched away via `SessionEvent::PauseSession`).
    presentation_paused: bool,
}

impl SessionLockRuntime {
    /// Creates an unlocked [`SessionLockRuntime`] with default [`LockPolicy`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if a live lock session is active (either awaiting initial locked-frame
    /// presentation or already confirmed) and its owning `ext_session_lock_v1` resource is still
    /// alive.
    #[must_use]
    pub fn has_live_lock(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|session| session.lock_resource.is_alive())
    }

    /// Returns `true` if a confirmed lock session (`ext_session_lock_v1::locked` already sent) is
    /// active and its owning resource is still alive.
    #[must_use]
    pub fn has_confirmed_lock(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|session| session.confirmed && session.lock_resource.is_alive())
    }

    /// Returns `true` if an accepted lock session is currently waiting for one or more active
    /// outputs to present a blank or lock-surface frame before emitting
    /// `ext_session_lock_v1::locked`.
    #[must_use]
    pub fn has_pending_locked_outputs(&self) -> bool {
        self.active.as_ref().is_some_and(|session| {
            !session.confirmed
                && session.lock_resource.is_alive()
                && !session.pending_locked_outputs.is_empty()
        })
    }

    /// Returns `true` if `output_id` is currently awaited before `ext_session_lock_v1::locked` can
    /// be emitted.
    #[must_use]
    pub fn is_output_pending_locked(&self, output_id: OutputId) -> bool {
        self.active.as_ref().is_some_and(|session| {
            !session.confirmed
                && session.lock_resource.is_alive()
                && session.pending_locked_outputs.contains(&output_id)
        })
    }

    /// Returns `true` if `output_id` is currently tracked as powered off (DPMS-off / blanked) for
    /// session-lock presentation gating.
    #[must_use]
    pub fn is_output_powered_off(&self, output_id: OutputId) -> bool {
        self.powered_off_outputs.contains(&output_id)
    }

    /// Returns `true` if display presentation is currently paused (e.g. inactive VT session).
    #[must_use]
    pub const fn is_presentation_paused(&self) -> bool {
        self.presentation_paused
    }

    /// Removes `output_id` from tracked powered-off outputs when an output is unplugged.
    pub fn handle_output_removed(&mut self, output_id: OutputId) {
        self.powered_off_outputs.remove(&output_id);
    }

    /// Returns `true` iff `lock` is the exact live `ext_session_lock_v1` resource owning the
    /// active lock session (whether awaiting initial frame presentation or already confirmed).
    #[must_use]
    pub fn active_lock_matches(&self, lock: &ExtSessionLockV1) -> bool {
        self.active.as_ref().is_some_and(|session| {
            session.lock_resource.is_alive() && session.lock_resource.id() == lock.id()
        })
    }

    /// Returns `true` iff `lock` is the exact live, confirmed (`locked()` already sent)
    /// `ext_session_lock_v1` resource owning the active lock session.
    #[must_use]
    pub fn active_confirmed_lock_matches(&self, lock: &ExtSessionLockV1) -> bool {
        self.active.as_ref().is_some_and(|session| {
            session.confirmed
                && session.lock_resource.is_alive()
                && session.lock_resource.id() == lock.id()
        })
    }

    /// Returns the Wayland [`ClientId`] of the currently live owning locker (whether awaiting
    /// initial frame presentation or already confirmed), if any.
    #[must_use]
    pub fn active_client_id(&self) -> Option<ClientId> {
        self.active
            .as_ref()
            .filter(|session| session.lock_resource.is_alive())
            .map(|session| session.client_id.clone())
    }

    /// Returns `true` iff the active lock is confirmed, its client is alive,
    /// `independent_outputs` is non-empty, and every output in `independent_outputs` has a live
    /// lock surface with `committed_frame == true`.
    #[must_use]
    pub fn is_secure(&self, independent_outputs: &[OutputId]) -> bool {
        let Some(session) = self.active.as_ref() else {
            return false;
        };
        if !session.confirmed || !session.lock_resource.is_alive() || independent_outputs.is_empty()
        {
            return false;
        }
        independent_outputs.iter().all(|output_id| {
            session
                .surfaces
                .get(output_id)
                .is_some_and(|entry| entry.committed_frame && entry.lock_surface.alive())
        })
    }

    /// Looks up the lock surface entry registered for `output_id` on the confirmed active lock
    /// session, if any.
    #[must_use]
    pub fn surface_for_output(&self, output_id: OutputId) -> Option<&LockSurfaceEntry> {
        let session = self.active.as_ref()?;
        if !session.confirmed || !session.lock_resource.is_alive() {
            return None;
        }
        session
            .surfaces
            .get(&output_id)
            .filter(|entry| entry.lock_surface.alive())
    }

    /// Looks up the lock surface entry registered for `output_id` on the active lock session
    /// (including while initial locked-frame presentation is still pending), if any.
    #[must_use]
    pub fn active_surface_for_output(&self, output_id: OutputId) -> Option<&LockSurfaceEntry> {
        let session = self.active.as_ref()?;
        if !session.lock_resource.is_alive() {
            return None;
        }
        session
            .surfaces
            .get(&output_id)
            .filter(|entry| entry.lock_surface.alive())
    }

    /// Looks up the committed, live lock surface entry for `output_id`.
    ///
    /// Returns `None` if no confirmed live lock exists, if `output_id` has no lock surface, or if
    /// that lock surface has not yet committed a valid frame.
    #[must_use]
    pub fn committed_surface_for_output(&self, output_id: OutputId) -> Option<&LockSurfaceEntry> {
        self.surface_for_output(output_id)
            .filter(|entry| entry.committed_frame)
    }

    /// Returns the deterministic primary live lock surface (lowest [`OutputId`], preferring a
    /// surface with `committed_frame == true` when available).
    #[must_use]
    pub fn preferred_live_surface(&self) -> Option<&LockSurfaceEntry> {
        let session = self.active.as_ref()?;
        if !session.confirmed || !session.lock_resource.is_alive() {
            return None;
        }
        let committed = session
            .surfaces
            .values()
            .filter(|entry| entry.committed_frame && entry.lock_surface.alive())
            .min_by_key(|entry| entry.output_id);
        committed.or_else(|| {
            session
                .surfaces
                .values()
                .filter(|entry| entry.lock_surface.alive())
                .min_by_key(|entry| entry.output_id)
        })
    }

    /// Returns `true` if `surface_id` matches a tracked lock surface in the active lock session.
    #[must_use]
    pub fn contains_surface(&self, surface_id: &ObjectId) -> bool {
        self.active.as_ref().is_some_and(|session| {
            session
                .surfaces
                .values()
                .any(|entry| entry.lock_surface.wl_surface().id() == *surface_id)
        })
    }

    /// Finds a mutable lock surface entry matching `surface_id`.
    #[must_use]
    pub fn find_entry_by_surface_mut(
        &mut self,
        surface_id: &ObjectId,
    ) -> Option<&mut LockSurfaceEntry> {
        self.active.as_mut().and_then(|session| {
            session
                .surfaces
                .values_mut()
                .find(|entry| entry.lock_surface.wl_surface().id() == *surface_id)
        })
    }

    /// Iterates over all live lock surfaces in the active confirmed lock session.
    pub fn live_surfaces(&self) -> impl Iterator<Item = &LockSurfaceEntry> {
        self.active
            .iter()
            .filter(|session| session.confirmed && session.lock_resource.is_alive())
            .flat_map(|session| session.surfaces.values())
            .filter(|entry| entry.lock_surface.alive())
    }

    /// Prunes any lock surface entries whose underlying `wl_surface` or role resource is no longer
    /// alive.
    ///
    /// Returns `true` if any dead entries were removed.
    pub fn prune_dead_surfaces(&mut self) -> bool {
        let Some(session) = self.active.as_mut() else {
            return false;
        };
        let before = session.surfaces.len();
        session
            .surfaces
            .retain(|_, entry| entry.lock_surface.alive());
        session.surfaces.len() != before
    }

    /// Removes the lock surface entry matching the given `ext_session_lock_surface_v1` resource ID.
    ///
    /// Returns `true` if an entry was removed.
    pub fn remove_surface_by_resource(&mut self, lock_surface_id: &ObjectId) -> bool {
        let Some(session) = self.active.as_mut() else {
            return false;
        };
        let before = session.surfaces.len();
        session
            .surfaces
            .retain(|_, entry| entry.lock_surface.shell_surface().id() != *lock_surface_id);
        session.surfaces.len() != before
    }

    /// Clears the active lock session and all per-output lock surface entries.
    pub fn clear(&mut self) {
        self.active = None;
    }

    /// Records an opted-in hardware media/brightness key intercepted while locked.
    pub fn record_media_key(&mut self, key: LockedMediaKey) {
        self.pending_media_keys.push(key);
    }

    /// Drains all intercepted hardware media/brightness keys queued while locked.
    pub fn take_pending_media_keys(&mut self) -> Vec<LockedMediaKey> {
        std::mem::take(&mut self.pending_media_keys)
    }
}

impl GlobalDispatch<ExtSessionLockManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _display: &DisplayHandle,
        _client: &Client,
        resource: New<ExtSessionLockManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security_context::can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ExtSessionLockManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        _manager: &ExtSessionLockManagerV1,
        request: ext_session_lock_manager_v1::Request,
        _data: &(),
        _display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_session_lock_manager_v1::Request::Lock { id } => {
                // Reconcile any dead previous locker before deciding whether the lock is occupied.
                let _ = state.poll_session_lock();

                if state.session_lock.has_live_lock() {
                    debug!(
                        client_id = ?client.id(),
                        "rejecting competing ext-session-lock-v1 lock request while already locked"
                    );
                    let lock = data_init.init(id, SessionLockUserData::rejected());
                    lock.finished();
                    return;
                }

                let client_id = client.id();
                let lock = data_init.init(id, SessionLockUserData::accepted());

                // Ensure pure core state enters `Locking` first when an external locker locks
                // directly from `Unlocked`, so `pre_lock_focus` is preserved and overview/grabs
                // are torn down.
                if state.core.session_lock_phase() == SessionLockPhase::Unlocked {
                    state.dispatch(Action::LockSession);
                }
                // Always enforce full compositor lockdown (grabs, popups, DnD, constraints,
                // selection, cursor reset, screencopy/recording) across `Unlocked`, `Locking`,
                // and `LockedCrashed` recovery paths.
                state.enforce_lock_entry_lockdown();

                let pending_locked_outputs = state.collect_pending_locked_outputs();
                let pending_count = pending_locked_outputs.len();

                state.session_lock.active = Some(ActiveLockSession {
                    lock_resource: lock,
                    client_id: client_id.clone(),
                    confirmed: false,
                    pending_locked_outputs,
                    surfaces: HashMap::new(),
                });

                state.clear_seat_focus_for_lock();
                state.needs_redraw = true;

                // Per `ext-session-lock-v1`, `locked` MUST NOT be sent until every active
                // (enabled, powered-on) output has presented a blank or lock-surface frame.
                // When zero active outputs need presentation (e.g. headless 0-output, all DPMS-off,
                // or inactive VT), confirm immediately.
                if !state.try_confirm_pending_session_lock() {
                    info!(
                        ?client_id,
                        pending_outputs = pending_count,
                        phase = state.core.session_lock_phase().as_str(),
                        "accepted ext-session-lock-v1 request; deferring locked() until active outputs present"
                    );
                }
            }
            ext_session_lock_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockV1, SessionLockUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        lock: &ExtSessionLockV1,
        request: ext_session_lock_v1::Request,
        data: &SessionLockUserData,
        _display: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_session_lock_v1::Request::GetLockSurface {
                id,
                surface,
                output,
            } => {
                // Reject competing or inactive locks immediately without touching active state.
                // Accepted locks may create lock surfaces before `locked` is sent (pipelining).
                if !data.active.load(Ordering::Acquire)
                    || !state.session_lock.active_lock_matches(lock)
                {
                    let _ = data_init.init(id, LockSurfaceUserData::inert(surface.downgrade()));
                    debug!(
                        "ignoring ext_session_lock_v1.get_lock_surface on inactive/competing lock"
                    );
                    return;
                }

                // Prune any destroyed surfaces first so duplicate-output checks only consider
                // live lock surfaces owned by the active lock.
                let _ = state.session_lock.prune_dead_surfaces();

                // Assign role and ensure the surface never had another role before.
                if compositor::give_role(&surface, LOCK_SURFACE_ROLE).is_err() {
                    let _ = data_init.init(id, LockSurfaceUserData::inert(surface.downgrade()));
                    lock.post_error(
                        ext_session_lock_v1::Error::Role,
                        "surface already has a role",
                    );
                    return;
                }

                // Ensure the surface has no existing pending or committed buffer attached.
                let has_buffer = compositor::with_states(&surface, |states| {
                    let mut guard = states.cached_state.get::<SurfaceAttributes>();
                    let pending =
                        matches!(guard.pending().buffer, Some(BufferAssignment::NewBuffer(_)));
                    let current =
                        matches!(guard.current().buffer, Some(BufferAssignment::NewBuffer(_)));
                    pending || current
                });
                if has_buffer {
                    let _ = data_init.init(id, LockSurfaceUserData::inert(surface.downgrade()));
                    lock.post_error(
                        ext_session_lock_v1::Error::AlreadyConstructed,
                        "surface already has a buffer attached or committed",
                    );
                    return;
                }

                // Resolve output and enforce per-output uniqueness strictly against live surfaces.
                let Some(managed) = state
                    .outputs
                    .output_by_resource(&output)
                    .filter(|out| out.is_independent())
                else {
                    let _ = data_init.init(id, LockSurfaceUserData::inert(surface.downgrade()));
                    warn!(
                        "ignoring ext_session_lock_surface_v1 for unknown or non-independent wl_output resource"
                    );
                    return;
                };
                let output_id = managed.id;
                let output_name = managed.info.name.clone();
                let logical_rect = managed.logical_rect;
                let logical = managed.logical_size();
                let width = u32::try_from(logical.width.max(1)).unwrap_or(1);
                let height = u32::try_from(logical.height.max(1)).unwrap_or(1);

                if state
                    .session_lock
                    .active_surface_for_output(output_id)
                    .is_some()
                {
                    let _ = data_init.init(id, LockSurfaceUserData::inert(surface.downgrade()));
                    lock.post_error(
                        ext_session_lock_v1::Error::DuplicateOutput,
                        "output already has an active ext_session_lock_surface_v1",
                    );
                    return;
                }

                let lock_surface_res =
                    data_init.init(id, LockSurfaceUserData::active(surface.downgrade()));

                // Initialize surface-local configure tracking attributes.
                compositor::with_states(&surface, |states| {
                    let inserted = states.data_map.insert_if_missing_threadsafe(|| {
                        Mutex::new(LockSurfaceAttributes::new(lock_surface_res.clone()))
                    });
                    if !inserted
                        && let Some(attrs_lock) =
                            states.data_map.get::<Mutex<LockSurfaceAttributes>>()
                    {
                        let mut attrs = attrs_lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        attrs.surface = lock_surface_res.clone();
                        attrs.pending_configures.clear();
                        attrs.last_acked = None;
                        attrs.configure_serial = None;
                        attrs.current = LockSurfaceState::default();
                    }
                });

                // Validate commit-time protocol invariants (`CommitBeforeFirstAck`, `NullBuffer`,
                // and `DimensionsMismatch`) without panicking.
                compositor::add_pre_commit_hook::<Self, _>(&surface, |_state, _dh, surf| {
                    compositor::with_states(surf, |states| {
                        let Some(attrs_lock) =
                            states.data_map.get::<Mutex<LockSurfaceAttributes>>()
                        else {
                            return;
                        };
                        let attrs = attrs_lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if !attrs.surface.is_alive() {
                            return;
                        }

                        let Some(acked_state) = attrs.last_acked else {
                            attrs.surface.post_error(
                                ext_session_lock_surface_v1::Error::CommitBeforeFirstAck,
                                "committed lock surface before first ack_configure",
                            );
                            return;
                        };

                        let mut guard = states.cached_state.get::<SurfaceAttributes>();
                        let surface_attrs = guard.pending();
                        if let Some(assignment) = surface_attrs.buffer.as_ref() {
                            match assignment {
                                BufferAssignment::Removed => {
                                    attrs.surface.post_error(
                                        ext_session_lock_surface_v1::Error::NullBuffer,
                                        "lock surface committed with a null buffer",
                                    );
                                }
                                BufferAssignment::NewBuffer(buffer) => {
                                    if let Some(buf_size) = buffer_dimensions(buffer) {
                                        let viewport_dst = states
                                            .cached_state
                                            .get::<ViewportCachedState>()
                                            .pending()
                                            .dst;
                                        let surface_size = if let Some(dest) = viewport_dst {
                                            Size::from((
                                                u32::try_from(dest.w.max(0)).unwrap_or(0),
                                                u32::try_from(dest.h.max(0)).unwrap_or(0),
                                            ))
                                        } else {
                                            let scale = surface_attrs.buffer_scale;
                                            let transform = surface_attrs.buffer_transform.into();
                                            let logical_size =
                                                buf_size.to_logical(scale, transform);
                                            Size::from((
                                                u32::try_from(logical_size.w.max(0)).unwrap_or(0),
                                                u32::try_from(logical_size.h.max(0)).unwrap_or(0),
                                            ))
                                        };

                                        if Some(surface_size) != acked_state.size {
                                            attrs.surface.post_error(
                                                ext_session_lock_surface_v1::Error::DimensionsMismatch,
                                                "lock surface dimensions do not match acked configure",
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    });
                });

                compositor::add_post_commit_hook::<Self, _>(&surface, |_state, _dh, surf| {
                    compositor::with_states(surf, |states| {
                        let Some(attrs_lock) =
                            states.data_map.get::<Mutex<LockSurfaceAttributes>>()
                        else {
                            return;
                        };
                        let mut attrs = attrs_lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if let Some(acked_state) = attrs.last_acked {
                            attrs.current = acked_state;
                        }
                    });
                });

                let lock_surface = LockSurface::new(surface.clone(), lock_surface_res);
                lock_surface.send_configure_size(width, height);
                state.sync_surface_outputs_for_lock(&surface, logical_rect, output_id);

                if let Some(active) = state.session_lock.active.as_mut() {
                    active.surfaces.insert(
                        output_id,
                        LockSurfaceEntry {
                            lock_surface,
                            output_id,
                            output_name: output_name.clone(),
                            configured_size: (width, height),
                            committed_frame: false,
                        },
                    );
                }

                // Focus the new lock surface once the lock is confirmed (`locked` sent) if no live
                // lock surface already holds keyboard focus. While `locked` is still pending,
                // keyboard focus stays cleared until confirmation.
                if state.session_lock.has_confirmed_lock()
                    && state.core.session_lock_phase() == SessionLockPhase::Locked
                {
                    let already_focused_lock = matches!(
                        state.keyboard.current_focus(),
                        Some(FocusTarget::LockSurface(ref surf))
                            if surf.alive() && state.session_lock.contains_surface(&surf.id())
                    );
                    if !already_focused_lock {
                        let keyboard = state.keyboard.clone();
                        if keyboard.is_grabbed() {
                            keyboard.unset_grab(state);
                        }
                        let serial = SERIAL_COUNTER.next_serial();
                        keyboard.set_focus(state, Some(FocusTarget::LockSurface(surface)), serial);
                    }
                }

                state.needs_redraw = true;
                debug!(
                    output = %output_name,
                    output_id = output_id.0,
                    width,
                    height,
                    "configured ext_session_lock_surface_v1 for output"
                );
            }
            ext_session_lock_v1::Request::UnlockAndDestroy => {
                // CRITICAL SECURITY INVARIANT: ONLY the exact active, confirmed `ext_session_lock_v1`
                // resource (for which `locked` has already been sent) may unlock the session.
                // Competing, rejected, or not-yet-locked objects MUST receive `Error::InvalidUnlock`
                // and return immediately without touching lock state.
                if !data.locked.load(Ordering::Acquire)
                    || !state.session_lock.active_confirmed_lock_matches(lock)
                {
                    lock.post_error(
                        ext_session_lock_v1::Error::InvalidUnlock,
                        "cannot unlock session: lock is not active",
                    );
                    return;
                }

                data.locked.store(false, Ordering::Release);
                data.active.store(false, Ordering::Release);
                let client_id = state.session_lock.active_client_id();
                state.session_lock.clear();
                state.dispatch(Action::SessionUnlocked);
                state.sync_shell_keyboard_focus();
                state.refresh_pointer_focus(state.elapsed_ms());
                let _ = state.poll_clipboard_persistence();
                state.needs_redraw = true;

                info!(
                    ?client_id,
                    phase = state.core.session_lock_phase().as_str(),
                    "unlocked ext-session-lock-v1 session"
                );
            }
            ext_session_lock_v1::Request::Destroy => {
                if data.locked.load(Ordering::Acquire)
                    && state.session_lock.active_confirmed_lock_matches(lock)
                {
                    lock.post_error(
                        ext_session_lock_v1::Error::InvalidDestroy,
                        "cannot destroy active session lock without unlock_and_destroy",
                    );
                } else if data.active.swap(false, Ordering::AcqRel)
                    && state.session_lock.active_lock_matches(lock)
                {
                    // Valid protocol destruction before `locked` was sent: stay safely locked in
                    // `LockedCrashed` so a replacement locker can take over and never emit
                    // `locked` on the destroyed resource.
                    state.handle_active_lock_crash();
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtSessionLockV1,
        data: &SessionLockUserData,
    ) {
        data.locked.store(false, Ordering::Release);
        if data.active.swap(false, Ordering::AcqRel)
            && state
                .session_lock
                .active
                .as_ref()
                .is_some_and(|active| active.lock_resource.id() == resource.id())
        {
            state.handle_active_lock_crash();
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, LockSurfaceUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        lock_surface: &ExtSessionLockSurfaceV1,
        request: ext_session_lock_surface_v1::Request,
        data: &LockSurfaceUserData,
        _display: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_session_lock_surface_v1::Request::AckConfigure { serial } => {
                if !data.active {
                    return;
                }
                let Ok(surface) = data.surface.upgrade() else {
                    return;
                };
                let serial = Serial::from(serial);
                let configure = compositor::with_states(&surface, |states| {
                    let attrs_lock = states.data_map.get::<Mutex<LockSurfaceAttributes>>()?;
                    let mut attrs = attrs_lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    attrs.ack_configure(serial)
                });
                if configure.is_none() {
                    lock_surface.post_error(
                        ext_session_lock_surface_v1::Error::InvalidSerial,
                        format!("invalid configure serial: {}", u32::from(serial)),
                    );
                }
            }
            ext_session_lock_surface_v1::Request::Destroy => {
                state.remove_lock_surface_resource(&lock_surface.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtSessionLockSurfaceV1,
        _data: &LockSurfaceUserData,
    ) {
        state.remove_lock_surface_resource(&resource.id());
    }
}

impl KylverState {
    /// Transitions the compositor into [`SessionLockPhase::LockedCrashed`] when the owning
    /// `ext_session_lock_v1` client dies without issuing `unlock_and_destroy`.
    fn handle_active_lock_crash(&mut self) {
        warn!(
            phase = self.core.session_lock_phase().as_str(),
            "owning ext-session-lock-v1 client died without unlock_and_destroy; entering LockedCrashed"
        );
        self.session_lock.clear();
        if self.core.session_lock_phase() == SessionLockPhase::Locked
            || self.core.session_lock_phase() == SessionLockPhase::Locking
        {
            self.dispatch(Action::SessionLockCrashed);
        }
        self.clear_seat_focus_for_lock();
        self.sync_lock_state_broadcast();
        self.recompute_idle_inhibition(std::time::Instant::now());
        self.needs_redraw = true;
    }

    /// Collects all currently active (enabled, powered-on) outputs that must present a blank or
    /// lock-surface frame before `ext_session_lock_v1::locked` may be sent.
    ///
    /// Returns an empty set when display presentation is paused (inactive VT) or no outputs are
    /// enabled and powered on.
    fn collect_pending_locked_outputs(&self) -> HashSet<OutputId> {
        if self.session_lock.presentation_paused {
            return HashSet::new();
        }
        self.outputs
            .iter()
            .filter(|out| out.enabled && !self.session_lock.powered_off_outputs.contains(&out.id))
            .map(|out| out.id)
            .collect()
    }

    /// Emits `ext_session_lock_v1::locked` and transitions core state to
    /// [`SessionLockPhase::Locked`] when an accepted lock session has no remaining
    /// `pending_locked_outputs` waiting for initial locked-frame presentation.
    ///
    /// Returns `true` iff `ext_session_lock_v1::locked` was just emitted.
    fn try_confirm_pending_session_lock(&mut self) -> bool {
        let (lock_resource, client_id) = {
            let Some(active) = self.session_lock.active.as_mut() else {
                return false;
            };
            if active.confirmed {
                return false;
            }
            if !active.lock_resource.is_alive() {
                self.handle_active_lock_crash();
                return false;
            }
            if !active.pending_locked_outputs.is_empty() {
                return false;
            }
            active.confirmed = true;
            (active.lock_resource.clone(), active.client_id.clone())
        };

        if let Some(user_data) = lock_resource.data::<SessionLockUserData>() {
            user_data.locked.store(true, Ordering::Release);
        }
        lock_resource.locked();
        self.dispatch(Action::SessionLockConfirmed);
        self.sync_lock_keyboard_focus();
        self.refresh_pointer_focus(self.elapsed_ms());
        self.sync_lock_state_broadcast();
        self.recompute_idle_inhibition(std::time::Instant::now());
        self.needs_redraw = true;
        let _ = self.display_handle.flush_clients();

        info!(
            ?client_id,
            phase = self.core.session_lock_phase().as_str(),
            "confirmed ext-session-lock-v1 session lock after locked frame presentation"
        );
        true
    }

    /// Notifies the session-lock runtime that a locked (blank or lock-surface) frame has been
    /// physically presented on `output_id` (e.g. DRM `DrmEvent::VBlank` completion, post-present
    /// in nested `wgpu::Surface`, or headless present tick).
    ///
    /// Once every required active output has presented a locked frame, emits
    /// `ext_session_lock_v1::locked`, flushes Wayland clients immediately, and returns `true`.
    pub fn mark_output_locked_frame_presented(&mut self, output_id: OutputId) -> bool {
        let should_try_confirm = {
            let Some(active) = self.session_lock.active.as_mut() else {
                return false;
            };
            if active.confirmed {
                return false;
            }
            if !active.lock_resource.is_alive() {
                self.handle_active_lock_crash();
                return false;
            }
            let _ = active.pending_locked_outputs.remove(&output_id);
            active.pending_locked_outputs.is_empty()
        };
        if should_try_confirm {
            self.try_confirm_pending_session_lock()
        } else {
            false
        }
    }

    /// Marks every currently enabled output as having presented a locked frame.
    ///
    /// Used by the headless backend frame tick and deterministic direct-state tests. Returns
    /// `true` iff `ext_session_lock_v1::locked` was just emitted.
    pub fn mark_all_outputs_locked_frame_presented(&mut self) -> bool {
        let ids: Vec<OutputId> = self
            .outputs
            .iter()
            .filter(|out| out.enabled)
            .map(|out| out.id)
            .collect();
        let mut confirmed = false;
        for id in ids {
            if self.mark_output_locked_frame_presented(id) {
                confirmed = true;
            }
        }
        if !confirmed {
            confirmed = self.try_confirm_pending_session_lock();
        }
        confirmed
    }

    /// Updates whether `output_id` is currently powered on (`true`) or powered off / blanked
    /// (`false`, e.g. DRM CRTC cleared via DPMS-off or nested DPMS solid-black standby presented)
    /// for `ext-session-lock-v1` presentation gating.
    ///
    /// Powering off an output removes it from any pending lock-confirmation set and immediately
    /// emits `ext_session_lock_v1::locked` if all remaining active outputs have presented.
    /// Returns `true` iff `ext_session_lock_v1::locked` was just emitted.
    pub fn set_output_powered_for_lock(&mut self, output_id: OutputId, powered: bool) -> bool {
        if powered {
            self.session_lock.powered_off_outputs.remove(&output_id);
            if !self.session_lock.presentation_paused
                && self.outputs.get(output_id).is_some_and(|out| out.enabled)
                && let Some(active) = self.session_lock.active.as_mut()
                && !active.confirmed
                && active.lock_resource.is_alive()
            {
                active.pending_locked_outputs.insert(output_id);
                self.needs_redraw = true;
            }
            return false;
        }

        self.session_lock.powered_off_outputs.insert(output_id);
        let should_try_confirm = {
            let Some(active) = self.session_lock.active.as_mut() else {
                return false;
            };
            if active.confirmed {
                return false;
            }
            let _ = active.pending_locked_outputs.remove(&output_id);
            active.pending_locked_outputs.is_empty()
        };
        if should_try_confirm {
            self.try_confirm_pending_session_lock()
        } else {
            false
        }
    }

    /// Updates whether display presentation is currently paused at the session level (e.g.
    /// inactive VT after `SessionEvent::PauseSession`).
    ///
    /// Pausing presentation clears any pending lock-confirmation outputs and immediately emits
    /// `ext_session_lock_v1::locked` so a lock requested while the VT is inactive never hangs.
    /// Returns `true` iff `ext_session_lock_v1::locked` was just emitted.
    pub fn set_session_lock_presentation_paused(&mut self, paused: bool) -> bool {
        self.session_lock.presentation_paused = paused;
        if !paused {
            return false;
        }
        let should_try_confirm = {
            let Some(active) = self.session_lock.active.as_mut() else {
                return false;
            };
            if active.confirmed {
                return false;
            }
            active.pending_locked_outputs.clear();
            true
        };
        if should_try_confirm {
            self.try_confirm_pending_session_lock()
        } else {
            false
        }
    }

    /// Adds a newly enabled, powered-on output to `pending_locked_outputs` if an accepted lock is
    /// still waiting for initial locked-frame presentation.
    pub(crate) fn on_output_added_for_session_lock(&mut self, output_id: OutputId) {
        if self.session_lock.presentation_paused
            || self.session_lock.powered_off_outputs.contains(&output_id)
            || !self.outputs.get(output_id).is_some_and(|out| out.enabled)
        {
            return;
        }
        if let Some(active) = self.session_lock.active.as_mut()
            && !active.confirmed
            && active.lock_resource.is_alive()
        {
            active.pending_locked_outputs.insert(output_id);
            self.needs_redraw = true;
        }
    }

    /// Administratively unlocks the session in response to a trusted `systemd-logind`
    /// `org.freedesktop.login1.Session.Unlock` signal (`loginctl unlock-session`).
    ///
    /// Terminates any active `ext_session_lock_v1` resource cleanly by marking its lock flag
    /// inactive and emitting `ext_session_lock_v1.finished`, clears `ActiveLockSession`,
    /// dispatches [`Action::SessionUnlocked`], restores keyboard/pointer focus, and marks
    /// `needs_redraw = true`.
    ///
    /// Returns `true` if a locked session (or stale lock handle) was unlocked, or `false` if the
    /// session was already unlocked.
    pub fn admin_unlock_from_logind(&mut self) -> bool {
        if !self.core.is_locked() && self.session_lock.active.is_none() {
            return false;
        }

        let client_id = self.session_lock.active_client_id();
        if let Some(active) = self.session_lock.active.take() {
            if let Some(user_data) = active.lock_resource.data::<SessionLockUserData>() {
                user_data.active.store(false, Ordering::Release);
                user_data.locked.store(false, Ordering::Release);
            }
            if active.lock_resource.is_alive() {
                active.lock_resource.finished();
            }
        }

        self.dispatch(Action::SessionUnlocked);
        self.sync_shell_keyboard_focus();
        self.refresh_pointer_focus(self.elapsed_ms());
        let _ = self.poll_clipboard_persistence();
        self.needs_redraw = true;

        info!(
            ?client_id,
            phase = self.core.session_lock_phase().as_str(),
            "administratively unlocked session via trusted systemd-logind"
        );
        true
    }

    /// Removes a destroyed `ext_session_lock_surface_v1` resource from the active lock session and
    /// immediately resyncs lock focus and redraw so the output falls back to solid black.
    fn remove_lock_surface_resource(&mut self, lock_surface_id: &ObjectId) {
        if self
            .session_lock
            .remove_surface_by_resource(lock_surface_id)
            && self.core.is_locked()
        {
            self.sync_lock_keyboard_focus();
            self.refresh_pointer_focus(self.elapsed_ms());
            self.sync_lock_state_broadcast();
            self.recompute_idle_inhibition(std::time::Instant::now());
            self.needs_redraw = true;
        }
    }

    /// Returns `true` when the active session lock is confirmed, the owning locker is alive, at
    /// least one independent output is enabled, and every independent enabled output has a live
    /// committed lock surface (`wl_buffer` or matching `kylver_rune_surface_v1` frame).
    #[must_use]
    pub fn is_session_lock_secure(&self) -> bool {
        if self.core.session_lock_phase() != SessionLockPhase::Locked {
            return false;
        }
        let Some(active) = self.session_lock.active.as_ref() else {
            return false;
        };
        if !active.confirmed || !active.lock_resource.is_alive() {
            return false;
        }
        let independent: Vec<OutputId> = self
            .outputs
            .iter()
            .filter(|out| out.is_independent())
            .map(|out| out.id)
            .collect();
        if independent.is_empty() {
            return false;
        }
        independent.iter().all(|output_id| {
            let Some(entry) = active.surfaces.get(output_id) else {
                return false;
            };
            if !entry.lock_surface.alive() {
                return false;
            }
            entry.committed_frame || self.rune_lock_surface_matches_configured(entry)
        })
    }

    /// Checks whether a live `kylver_rune_surface_v1` lock surface has committed a valid frame
    /// matching `entry.configured_size`.
    fn rune_lock_surface_matches_configured(&self, entry: &LockSurfaceEntry) -> bool {
        let surf_id = entry.lock_surface.wl_surface().id();
        self.rune_surfaces.surface(&surf_id).is_some_and(|record| {
            record.surface.is_alive()
                && record.ring_layout.is_some()
                && (record.last_frame_seq.is_some() || record.pending_commit.is_some())
                && (record.logical_width, record.logical_height) == entry.configured_size
        })
    }

    /// Synchronizes `committed_frame = true` for any active lock surface backed by
    /// `kylver_rune_surface_v1` whose latest valid `commit_frame` matches its configured logical
    /// size.
    ///
    /// Returns `true` if any lock surface newly transitioned to `committed_frame == true`.
    pub fn sync_rune_lock_surface_commits(&mut self) -> bool {
        let mut newly_committed: Vec<OutputId> = Vec::new();
        if let Some(active) = self.session_lock.active.as_ref()
            && active.lock_resource.is_alive()
        {
            for (&output_id, entry) in &active.surfaces {
                if !entry.committed_frame
                    && entry.lock_surface.alive()
                    && self.rune_lock_surface_matches_configured(entry)
                {
                    newly_committed.push(output_id);
                }
            }
        }
        if newly_committed.is_empty() {
            return false;
        }
        if let Some(active) = self.session_lock.active.as_mut() {
            for output_id in &newly_committed {
                if let Some(entry) = active.surfaces.get_mut(output_id) {
                    entry.committed_frame = true;
                }
            }
        }
        self.sync_lock_keyboard_focus();
        self.refresh_pointer_focus(self.elapsed_ms());
        self.sync_lock_state_broadcast();
        self.recompute_idle_inhibition(std::time::Instant::now());
        self.needs_redraw = true;
        true
    }

    /// Dead-man crash detector for `ext-session-lock-v1`.
    ///
    /// If the compositor is in [`SessionLockPhase::Locked`] and the owning `ext_session_lock_v1`
    /// resource is no longer alive (locker crashed or disconnected without `unlock_and_destroy`),
    /// clears the dead session, dispatches [`Action::SessionLockCrashed`] (**never**
    /// [`Action::SessionUnlocked`]), strips all keyboard/pointer/selection focus, and marks
    /// `needs_redraw = true` so every output immediately renders solid black.
    ///
    /// Returns `true` if session lock state changed.
    pub fn poll_session_lock(&mut self) -> bool {
        let mut changed = self.sync_rune_lock_surface_commits();

        let lock_died = self
            .session_lock
            .active
            .as_ref()
            .is_some_and(|active| !active.lock_resource.is_alive());

        if lock_died {
            self.handle_active_lock_crash();
            return true;
        }

        if self.session_lock.prune_dead_surfaces() {
            changed = true;
            if self.core.is_locked() {
                self.sync_lock_keyboard_focus();
                self.refresh_pointer_focus(self.elapsed_ms());
                self.sync_lock_state_broadcast();
                self.recompute_idle_inhibition(std::time::Instant::now());
                self.needs_redraw = true;
            }
        }

        changed
    }

    /// Handles a `wl_surface.commit` for a tracked `ext_session_lock_surface_v1`, marking
    /// `committed_frame = true` when either a valid `wl_buffer` is attached or a matching
    /// `kylver_rune_surface_v1` frame has been committed.
    pub(crate) fn on_lock_surface_commit(
        &mut self,
        surface: &WlSurface,
        has_valid_wl_buffer: bool,
    ) {
        let surf_id = surface.id();
        let rune_ready = self
            .session_lock
            .active
            .as_ref()
            .and_then(|active| {
                active
                    .surfaces
                    .values()
                    .find(|entry| entry.lock_surface.wl_surface().id() == surf_id)
            })
            .is_some_and(|entry| self.rune_lock_surface_matches_configured(entry));

        if !has_valid_wl_buffer && !rune_ready {
            return;
        }

        let mut became_committed = false;
        if let Some(entry) = self.session_lock.find_entry_by_surface_mut(&surf_id)
            && !entry.committed_frame
        {
            entry.committed_frame = true;
            became_committed = true;
            debug!(
                output = %entry.output_name,
                output_id = entry.output_id.0,
                has_valid_wl_buffer,
                rune_ready,
                "ext_session_lock_surface_v1 committed initial frame"
            );
        }
        if became_committed {
            self.sync_lock_keyboard_focus();
            self.refresh_pointer_focus(self.elapsed_ms());
            self.sync_lock_state_broadcast();
            self.recompute_idle_inhibition(std::time::Instant::now());
        }
        self.needs_redraw = true;
    }

    /// Enforces all compositor-side security lockdown invariants upon entering a locked phase:
    /// cancels grabs, popups, DnD, pointer constraints, overview/swipe state, clears
    /// `wl_data_device` & primary selection focus, resets cursor state, aborts pending
    /// `zwlr_screencopy` frames & screenshots, stops active screen recordings, and strips
    /// keyboard/pointer focus.
    pub(crate) fn enforce_lock_entry_lockdown(&mut self) {
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();

        // 1. Cancel any active drag-and-drop session without re-entering desktop surfaces.
        if self.dnd_active {
            self.last_pointer_surface_local = None;
            let pointer = self.pointer.clone();
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: self.pointer_location,
                    serial,
                    time: time_ms,
                },
            );
            pointer.unset_grab(self, serial, time_ms);
            pointer.frame(self);
            self.dnd_active = false;
        }
        self.dnd_icon = None;

        // 2. Dismiss all active `xdg_popup`s and unset pointer/keyboard grabs.
        let toplevel_surfaces: Vec<WlSurface> = self
            .windows
            .values()
            .filter_map(|win| match win {
                ManagedWindow::Wayland(toplevel) => Some(toplevel.wl_surface().clone()),
                ManagedWindow::X11(_) => None,
            })
            .collect();
        for root in &toplevel_surfaces {
            let popups: Vec<_> = PopupManager::popups_for_surface(root)
                .map(|(popup, _)| popup)
                .collect();
            for popup in popups {
                let _ = PopupManager::dismiss_popup(root, &popup);
            }
        }
        self.popups.cleanup();

        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() {
            pointer.unset_grab(self, serial, time_ms);
        }

        // 3. Deactivate any active pointer lock/confinement constraint and clear gesture drags.
        self.deactivate_pointer_constraint();
        self.clear_lock_transient_input_state();

        // 4. Clear keyboard, pointer, cursor bitmap, clipboard, and primary selection focus.
        self.clear_seat_focus_for_lock();

        // 5. Abort pending `zwlr_screencopy` and `ext-image-copy-capture-v1` frames, drop queued
        //    screenshots, and stop any active screen recording immediately so locked credentials
        //    can never be captured.
        if let Some(stop_event) = self.capture.abort_all_for_session_lock() {
            self.shell.send_capture_event(&stop_event);
        }
        self.image_capture.abort_all_for_session_lock();
        self.sync_x11_hidden_states();

        self.needs_redraw = true;
    }

    /// Strips seat keyboard, pointer, cursor bitmap, clipboard, and primary selection focus while
    /// locked.
    pub(crate) fn clear_seat_focus_for_lock(&mut self) {
        let serial = SERIAL_COUNTER.next_serial();
        let time_ms = self.elapsed_ms();
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() {
            keyboard.unset_grab(self);
        }
        keyboard.set_focus(self, None, serial);

        self.last_pointer_surface_local = None;
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            None,
            &MotionEvent {
                location: self.pointer_location,
                serial,
                time: time_ms,
            },
        );
        pointer.frame(self);

        // Reset cursor image so a pre-lock background client's custom cursor bitmap or hidden
        // cursor never persists onto the lock screen.
        self.set_cursor_status(CursorImageStatus::default_named());

        set_data_device_focus(&self.display_handle, &self.seat, None);
        set_primary_focus(&self.display_handle, &self.seat, None);
        crate::ime::clear_ime_for_session_lock(self);
        self.suspend_selections_for_session_lock();
    }

    /// Enforces exclusive keyboard focus on an active `FocusTarget::LockSurface` (or `None` while
    /// locking, before any lock surface exists, or in `LockedCrashed`).
    pub(crate) fn sync_lock_keyboard_focus(&mut self) {
        let desired = if self.core.session_lock_phase() == SessionLockPhase::Locked
            && self.session_lock.has_confirmed_lock()
        {
            let keep_current = match self.keyboard.current_focus() {
                Some(FocusTarget::LockSurface(ref surf))
                    if surf.alive() && self.session_lock.contains_surface(&surf.id()) =>
                {
                    Some(FocusTarget::LockSurface(surf.clone()))
                }
                _ => None,
            };
            keep_current.or_else(|| {
                let under_output = self
                    .outputs
                    .output_at_point(self.pointer_location)
                    .or_else(|| self.outputs.primary_output())
                    .map(|out| out.id);
                under_output
                    .and_then(|oid| self.session_lock.surface_for_output(oid))
                    .or_else(|| self.session_lock.preferred_live_surface())
                    .map(|entry| FocusTarget::LockSurface(entry.lock_surface.wl_surface().clone()))
            })
        } else {
            None
        };

        if self.keyboard.current_focus() != desired {
            self.deactivate_pointer_constraint();
            let keyboard = self.keyboard.clone();
            if keyboard.is_grabbed() {
                keyboard.unset_grab(self);
            }
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.set_focus(self, desired, serial);
        }
    }

    /// Resolves the exclusive pointer focus target while locked: returns
    /// `Some((FocusTarget::LockSurface(surf), (out_x, out_y)))` ONLY for the active output's
    /// committed live lock surface, and `None` otherwise (never windows, popups, or shell panels).
    #[must_use]
    pub(crate) fn lock_surface_under_pointer(&self) -> Option<(FocusTarget, Point<f64, Logical>)> {
        if self.core.session_lock_phase() != SessionLockPhase::Locked {
            return None;
        }
        let out = self
            .outputs
            .output_at_point(self.pointer_location)
            .or_else(|| self.outputs.primary_output())?;
        let entry = self.session_lock.committed_surface_for_output(out.id)?;
        let origin: Point<f64, Logical> =
            (f64::from(out.logical_rect.x), f64::from(out.logical_rect.y)).into();
        Some((
            FocusTarget::LockSurface(entry.lock_surface.wl_surface().clone()),
            origin,
        ))
    }

    /// Re-configures any live lock surfaces whose owning output changed logical dimensions, prunes
    /// entries and pending-locked outputs for removed/disabled outputs, and confirms a pending
    /// lock immediately if no active outputs remain unpresented.
    pub(crate) fn reconfigure_lock_surfaces_for_outputs(&mut self) {
        self.session_lock
            .powered_off_outputs
            .retain(|&output_id| self.outputs.get(output_id).is_some());

        let mut updates: Vec<(OutputId, u32, u32, kylver_core::Rect, WlSurface)> = Vec::new();
        let mut removed_any = false;
        let mut should_try_confirm = false;
        if let Some(active) = self.session_lock.active.as_mut() {
            let before = active.surfaces.len();
            active.surfaces.retain(|&output_id, entry| {
                if !entry.lock_surface.alive() {
                    return false;
                }
                let Some(managed) = self.outputs.get(output_id) else {
                    return false;
                };
                if !managed.is_independent() {
                    return false;
                }
                let logical = managed.logical_size();
                let w = u32::try_from(logical.width.max(1)).unwrap_or(1);
                let h = u32::try_from(logical.height.max(1)).unwrap_or(1);
                if entry.configured_size != (w, h) {
                    entry.configured_size = (w, h);
                    entry.lock_surface.send_configure_size(w, h);
                    updates.push((
                        output_id,
                        w,
                        h,
                        managed.logical_rect,
                        entry.lock_surface.wl_surface().clone(),
                    ));
                }
                true
            });
            removed_any = active.surfaces.len() != before;

            if !active.confirmed {
                active.pending_locked_outputs.retain(|&output_id| {
                    self.outputs.get(output_id).is_some_and(|out| out.enabled)
                        && !self.session_lock.powered_off_outputs.contains(&output_id)
                });
                should_try_confirm = active.pending_locked_outputs.is_empty();
            }
        }
        for (output_id, _w, _h, rect, surf) in updates {
            self.sync_surface_outputs_for_lock(&surf, rect, output_id);
        }
        if should_try_confirm {
            let _ = self.try_confirm_pending_session_lock();
        }
        if removed_any && self.core.is_locked() {
            self.sync_lock_keyboard_focus();
            self.refresh_pointer_focus(self.elapsed_ms());
            self.needs_redraw = true;
        }
        self.sync_lock_state_broadcast();
        self.recompute_idle_inhibition(std::time::Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_policy_defaults_enable_vt_switch_and_media_keys() {
        let policy = LockPolicy::default();
        assert!(policy.allow_vt_switch_while_locked);
        assert!(policy.allow_media_keys);
    }

    #[test]
    fn classify_locked_media_key_matches_allowlisted_xf86_keysyms_only() {
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86AudioRaiseVolume),
            Some(LockedMediaKey::AudioRaiseVolume)
        );
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86AudioLowerVolume),
            Some(LockedMediaKey::AudioLowerVolume)
        );
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86AudioMute),
            Some(LockedMediaKey::AudioMute)
        );
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86AudioMicMute),
            Some(LockedMediaKey::AudioMicMute)
        );
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86AudioPlay),
            Some(LockedMediaKey::AudioPlay)
        );
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86AudioPause),
            Some(LockedMediaKey::AudioPause)
        );
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86AudioNext),
            Some(LockedMediaKey::AudioNext)
        );
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86AudioPrev),
            Some(LockedMediaKey::AudioPrev)
        );
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86MonBrightnessUp),
            Some(LockedMediaKey::MonBrightnessUp)
        );
        assert_eq!(
            classify_locked_media_key(xkb::keysyms::KEY_XF86MonBrightnessDown),
            Some(LockedMediaKey::MonBrightnessDown)
        );
        assert_eq!(classify_locked_media_key(xkb::keysyms::KEY_Return), None);
        assert_eq!(classify_locked_media_key(xkb::keysyms::KEY_a), None);
        assert_eq!(classify_locked_media_key(xkb::keysyms::KEY_Escape), None);
    }

    #[test]
    fn empty_session_lock_runtime_is_not_secure_and_has_no_live_lock() {
        let mut runtime = SessionLockRuntime::new();
        assert!(!runtime.has_live_lock());
        assert!(runtime.active_client_id().is_none());
        assert!(!runtime.is_secure(&[]));
        assert!(!runtime.is_secure(&[OutputId::DEFAULT]));
        assert!(runtime.preferred_live_surface().is_none());

        runtime.record_media_key(LockedMediaKey::AudioMute);
        assert_eq!(
            runtime.take_pending_media_keys(),
            vec![LockedMediaKey::AudioMute]
        );
        assert!(runtime.take_pending_media_keys().is_empty());
    }

    mod wayland_and_lavapipe_tests {
        use std::{
            fs::File,
            io::Write,
            os::{fd::AsFd, unix::net::UnixStream},
            sync::{Arc, Mutex},
        };

        use kylver_core::{KeyChord, KeyModifiers, Size};
        use kylver_gpu::{
            DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888, DirectScanoutDecision,
            DirectScanoutFallbackReason, MemfdPanelHost, OutputScanoutCaps, OutputTransform,
            ScanoutFormatModifier, VulkanHostContext, readback_texture_rgba,
        };
        use kylver_protocol::{
            ipc::{CaptureAction, CaptureAudioMode, CaptureTarget},
            shm_ring::{RingLayout, ShmRingWriter},
            wayland::client::{
                kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
                kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
            },
        };
        use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, col};
        use smithay::{
            backend::input::{ButtonState, KeyState, Keycode},
            reexports::{
                wayland_protocols_wlr::screencopy::v1::server::{
                    zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1 as ServerScFrame,
                    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1 as ServerScMgr,
                },
                wayland_server::{Display, Resource as ServerResource},
            },
        };
        use wayland_client::{
            Connection, Dispatch, EventQueue, Proxy, QueueHandle,
            backend::{
                Backend, ObjectData, ObjectId as ClientObjectId,
                protocol::{Argument, Message},
            },
            protocol::{
                wl_buffer::{self, WlBuffer},
                wl_compositor::{self, WlCompositor},
                wl_keyboard::{self, WlKeyboard},
                wl_output::{self, WlOutput as ClientOutput},
                wl_pointer::{self, WlPointer},
                wl_registry::{self, WlRegistry},
                wl_seat::{self, WlSeat},
                wl_shm::{self, Format as ShmFormat, WlShm},
                wl_shm_pool::{self, WlShmPool},
                wl_surface::{self, WlSurface as ClientSurface},
            },
        };
        use wayland_protocols::{
            ext::session_lock::v1::client::{
                ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
                ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
                ext_session_lock_v1::{self, ExtSessionLockV1},
            },
            xdg::shell::client::{
                xdg_surface::{self, XdgSurface},
                xdg_toplevel::{self, XdgToplevel},
                xdg_wm_base::{self, XdgWmBase},
            },
        };

        use super::*;
        use crate::{
            backend::scene::{StageBRenderOptions, StageBSceneHost},
            state::ClientState,
        };

        #[derive(Default)]
        struct TestAppClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            wm_base: Option<XdgWmBase>,
            seat: Option<WlSeat>,
            keyboard: Option<WlKeyboard>,
            pointer: Option<WlPointer>,
            output: Option<ClientOutput>,
            screencopy_global: Option<(u32, u32)>,
            xdg_configure_serials: Vec<u32>,
            kb_enters: u32,
            kb_leaves: u32,
            keys_received: Vec<(u32, u32)>,
            ptr_enters: u32,
            ptr_leaves: u32,
            ptr_motions: u32,
            ptr_buttons: Vec<(u32, u32)>,
        }

        impl Dispatch<WlRegistry, ()> for TestAppClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wl_registry::Event,
                _data: &(),
                _conn: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" if state.compositor.is_none() => {
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "wl_shm" if state.shm.is_none() => {
                            state.shm =
                                Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" if state.wm_base.is_none() => {
                            state.wm_base = Some(registry.bind::<XdgWmBase, _, _>(
                                name,
                                version.min(3),
                                qh,
                                (),
                            ));
                        }
                        "wl_seat" if state.seat.is_none() => {
                            state.seat =
                                Some(registry.bind::<WlSeat, _, _>(name, version.min(5), qh, ()));
                        }
                        "wl_output" if state.output.is_none() => {
                            state.output = Some(registry.bind::<ClientOutput, _, _>(
                                name,
                                version.min(4),
                                qh,
                                (),
                            ));
                        }
                        "zwlr_screencopy_manager_v1" => {
                            state.screencopy_global = Some((name, version.min(3)));
                        }
                        _ => {}
                    }
                }
            }
        }

        impl Dispatch<WlCompositor, ()> for TestAppClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlSurfaceProxy, ()> for TestAppClient {
            fn event(
                _: &mut Self,
                _: &WlSurfaceProxy,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        type WlSurfaceProxy = ClientSurface;

        impl Dispatch<WlShm, ()> for TestAppClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlShmPool, ()> for TestAppClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlBuffer, ()> for TestAppClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<ClientOutput, ()> for TestAppClient {
            fn event(
                _: &mut Self,
                _: &ClientOutput,
                _: wl_output::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<XdgWmBase, ()> for TestAppClient {
            fn event(
                _: &mut Self,
                wm_base: &XdgWmBase,
                event: xdg_wm_base::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }

        impl Dispatch<XdgSurface, ()> for TestAppClient {
            fn event(
                state: &mut Self,
                xdg_surface: &XdgSurface,
                event: xdg_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    state.xdg_configure_serials.push(serial);
                    xdg_surface.ack_configure(serial);
                }
            }
        }

        impl Dispatch<XdgToplevel, ()> for TestAppClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlSeat, ()> for TestAppClient {
            fn event(
                state: &mut Self,
                seat: &WlSeat,
                event: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: wayland_client::WEnum::Value(caps),
                } = event
                {
                    if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                        state.keyboard = Some(seat.get_keyboard(qh, ()));
                    }
                    if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                        state.pointer = Some(seat.get_pointer(qh, ()));
                    }
                }
            }
        }

        impl Dispatch<WlKeyboard, ()> for TestAppClient {
            fn event(
                state: &mut Self,
                _: &WlKeyboard,
                event: wl_keyboard::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    wl_keyboard::Event::Enter { .. } => state.kb_enters += 1,
                    wl_keyboard::Event::Leave { .. } => state.kb_leaves += 1,
                    wl_keyboard::Event::Key {
                        key,
                        state: wayland_client::WEnum::Value(st),
                        ..
                    } => {
                        state.keys_received.push((key, st as u32));
                    }
                    _ => {}
                }
            }
        }

        impl Dispatch<WlPointer, ()> for TestAppClient {
            fn event(
                state: &mut Self,
                _: &WlPointer,
                event: wl_pointer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    wl_pointer::Event::Enter { .. } => state.ptr_enters += 1,
                    wl_pointer::Event::Leave { .. } => state.ptr_leaves += 1,
                    wl_pointer::Event::Motion { .. } => state.ptr_motions += 1,
                    wl_pointer::Event::Button {
                        button,
                        state: wayland_client::WEnum::Value(st),
                        ..
                    } => {
                        state.ptr_buttons.push((button, st as u32));
                    }
                    _ => {}
                }
            }
        }

        #[derive(Default)]
        struct TestLockerClient {
            compositor: Option<WlCompositor>,
            shm: Option<WlShm>,
            seat: Option<WlSeat>,
            keyboard: Option<WlKeyboard>,
            pointer: Option<WlPointer>,
            output: Option<ClientOutput>,
            lock_manager: Option<ExtSessionLockManagerV1>,
            rune_manager: Option<KylverRuneSurfaceManagerV1>,
            locked_events: u32,
            finished_events: u32,
            configures: Vec<(u32, u32, u32)>,
            kb_enters: u32,
            keys_received: Vec<(u32, u32)>,
            ptr_enters: u32,
            ptr_motions: u32,
            ptr_buttons: Vec<(u32, u32)>,
            rune_frame_dones: u32,
        }

        impl Dispatch<WlRegistry, ()> for TestLockerClient {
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
                    match interface.as_str() {
                        "wl_compositor" if state.compositor.is_none() => {
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "wl_shm" if state.shm.is_none() => {
                            state.shm =
                                Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                        }
                        "wl_seat" if state.seat.is_none() => {
                            state.seat =
                                Some(registry.bind::<WlSeat, _, _>(name, version.min(5), qh, ()));
                        }
                        "wl_output" if state.output.is_none() => {
                            state.output = Some(registry.bind::<ClientOutput, _, _>(
                                name,
                                version.min(4),
                                qh,
                                (),
                            ));
                        }
                        "ext_session_lock_manager_v1" if state.lock_manager.is_none() => {
                            state.lock_manager =
                                Some(registry.bind::<ExtSessionLockManagerV1, _, _>(
                                    name,
                                    version.min(1),
                                    qh,
                                    (),
                                ));
                        }
                        "kylver_rune_surface_manager_v1" if state.rune_manager.is_none() => {
                            state.rune_manager =
                                Some(registry.bind::<KylverRuneSurfaceManagerV1, _, _>(
                                    name,
                                    version.min(1),
                                    qh,
                                    (),
                                ));
                        }
                        _ => {}
                    }
                }
            }
        }

        impl Dispatch<WlCompositor, ()> for TestLockerClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<ClientSurface, ()> for TestLockerClient {
            fn event(
                _: &mut Self,
                _: &ClientSurface,
                _: wl_surface::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlShm, ()> for TestLockerClient {
            fn event(
                _: &mut Self,
                _: &WlShm,
                _: wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlShmPool, ()> for TestLockerClient {
            fn event(
                _: &mut Self,
                _: &WlShmPool,
                _: wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlBuffer, ()> for TestLockerClient {
            fn event(
                _: &mut Self,
                _: &WlBuffer,
                _: wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<ClientOutput, ()> for TestLockerClient {
            fn event(
                _: &mut Self,
                _: &ClientOutput,
                _: wl_output::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlSeat, ()> for TestLockerClient {
            fn event(
                state: &mut Self,
                seat: &WlSeat,
                event: wl_seat::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_seat::Event::Capabilities {
                    capabilities: wayland_client::WEnum::Value(caps),
                } = event
                {
                    if caps.contains(wl_seat::Capability::Keyboard) && state.keyboard.is_none() {
                        state.keyboard = Some(seat.get_keyboard(qh, ()));
                    }
                    if caps.contains(wl_seat::Capability::Pointer) && state.pointer.is_none() {
                        state.pointer = Some(seat.get_pointer(qh, ()));
                    }
                }
            }
        }

        impl Dispatch<WlKeyboard, ()> for TestLockerClient {
            fn event(
                state: &mut Self,
                _: &WlKeyboard,
                event: wl_keyboard::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    wl_keyboard::Event::Enter { .. } => state.kb_enters += 1,
                    wl_keyboard::Event::Key {
                        key,
                        state: wayland_client::WEnum::Value(st),
                        ..
                    } => {
                        state.keys_received.push((key, st as u32));
                    }
                    _ => {}
                }
            }
        }

        impl Dispatch<WlPointer, ()> for TestLockerClient {
            fn event(
                state: &mut Self,
                _: &WlPointer,
                event: wl_pointer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    wl_pointer::Event::Enter { .. } => state.ptr_enters += 1,
                    wl_pointer::Event::Motion { .. } => state.ptr_motions += 1,
                    wl_pointer::Event::Button {
                        button,
                        state: wayland_client::WEnum::Value(st),
                        ..
                    } => {
                        state.ptr_buttons.push((button, st as u32));
                    }
                    _ => {}
                }
            }
        }

        impl Dispatch<ExtSessionLockManagerV1, ()> for TestLockerClient {
            fn event(
                _: &mut Self,
                _: &ExtSessionLockManagerV1,
                _: ext_session_lock_manager_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<ExtSessionLockV1, ()> for TestLockerClient {
            fn event(
                state: &mut Self,
                _: &ExtSessionLockV1,
                event: ext_session_lock_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    ext_session_lock_v1::Event::Locked => state.locked_events += 1,
                    ext_session_lock_v1::Event::Finished => state.finished_events += 1,
                    _ => {}
                }
            }
        }

        impl Dispatch<ExtSessionLockSurfaceV1, ()> for TestLockerClient {
            fn event(
                state: &mut Self,
                _: &ExtSessionLockSurfaceV1,
                event: ext_session_lock_surface_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_session_lock_surface_v1::Event::Configure {
                    serial,
                    width,
                    height,
                } = event
                {
                    state.configures.push((serial, width, height));
                }
            }
        }

        impl Dispatch<KylverRuneSurfaceManagerV1, ()> for TestLockerClient {
            fn event(
                _: &mut Self,
                _: &KylverRuneSurfaceManagerV1,
                _: kylver_rune_surface_manager_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<KylverRuneSurfaceV1, ()> for TestLockerClient {
            fn event(
                state: &mut Self,
                _: &KylverRuneSurfaceV1,
                event: kylver_rune_surface_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(event, kylver_rune_surface_v1::Event::FrameDone { .. }) {
                    state.rune_frame_dones += 1;
                }
            }
        }

        struct NoopObjData;
        impl ObjectData for NoopObjData {
            fn event(
                self: Arc<Self>,
                _backend: &Backend,
                _msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
            ) -> Option<Arc<dyn ObjectData>> {
                None
            }
            fn destroyed(&self, _object_id: ClientObjectId) {}
        }

        #[derive(Default)]
        struct ScFrameLog {
            buffer_events: u32,
            ready_events: u32,
            failed_events: u32,
        }

        struct ScFrameData(Arc<Mutex<ScFrameLog>>);
        impl ObjectData for ScFrameData {
            fn event(
                self: Arc<Self>,
                _backend: &Backend,
                msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
            ) -> Option<Arc<dyn ObjectData>> {
                let mut log = self.0.lock().expect("lock ScFrameLog");
                match msg.opcode {
                    0 => log.buffer_events += 1,
                    2 => log.ready_events += 1,
                    3 => log.failed_events += 1,
                    _ => {}
                }
                None
            }
            fn destroyed(&self, _object_id: ClientObjectId) {}
        }

        fn pump_pair<T: 'static>(
            display: &mut Display<KylverState>,
            state: &mut KylverState,
            conn: &Connection,
            queue: &mut EventQueue<T>,
            client: &mut T,
        ) {
            for _ in 0..8 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch clients");
                display.flush_clients().expect("flush clients");
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch pending");
            }
        }

        fn create_solid_shm_buffer<T>(
            shm: &WlShm,
            qh: &QueueHandle<T>,
            width: u32,
            height: u32,
            rgba: [u8; 4],
        ) -> (File, WlShmPool, WlBuffer)
        where
            T: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
        {
            let stride = width * 4;
            let byte_len = (stride * height) as usize;
            let mut pixels = vec![0_u8; byte_len];
            // wl_shm::Format::Argb8888 little-endian byte order is [B, G, R, A].
            for px in pixels.as_chunks_mut::<4>().0 {
                px[0] = rgba[2];
                px[1] = rgba[1];
                px[2] = rgba[0];
                px[3] = rgba[3];
            }
            let mut file = tempfile::tempfile().expect("create shm tempfile");
            file.write_all(&pixels).expect("write shm pixels");
            file.flush().expect("flush shm file");
            let pool = shm.create_pool(file.as_fd(), byte_len as i32, qh, ());
            let buffer = pool.create_buffer(
                0,
                width as i32,
                height as i32,
                stride as i32,
                ShmFormat::Argb8888,
                qh,
                (),
            );
            (file, pool, buffer)
        }

        fn create_offscreen_target(
            ctx: &VulkanHostContext,
            width: u32,
            height: u32,
        ) -> (wgpu::Texture, wgpu::TextureView) {
            let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
                label: Some("session-lock-test-target"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        }

        fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
            let idx = ((y * width + x) * 4) as usize;
            [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
        }

        #[test]
        fn session_lock_lavapipe_censoring_shm_and_rune_surfaces_and_direct_scanout() {
            let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
                eprintln!("skipping Lavapipe pixel test: no headless Vulkan adapter available");
                return;
            };
            let out_w = 256_u32;
            let out_h = 192_u32;
            let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
            let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
            let (target_tex, target_view) =
                create_offscreen_target(panel_host.context(), out_w, out_h);

            let mut display: Display<KylverState> = Display::new().expect("Wayland display");
            let mut state = KylverState::new(
                display.handle(),
                "kylver-lock-pixel-test".to_owned(),
                Size::new(out_w as i32, out_h as i32),
                true,
                None,
                None,
                None,
            )
            .expect("KylverState");

            // 1. Connect a regular app client with a bright RED wl_shm toplevel surface.
            let (srv_app, cli_app) = UnixStream::pair().expect("app socket pair");
            display
                .handle()
                .insert_client(srv_app, Arc::new(ClientState::default()))
                .expect("insert app client");
            let app_conn = Connection::from_socket(cli_app).expect("app conn");
            let mut app_queue = app_conn.new_event_queue::<TestAppClient>();
            let app_qh = app_queue.handle();
            let _app_reg = app_conn.display().get_registry(&app_qh, ());
            let mut app = TestAppClient::default();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );

            let app_comp = app.compositor.clone().expect("app wl_compositor");
            let app_shm = app.shm.clone().expect("app wl_shm");
            let app_wm = app.wm_base.clone().expect("app xdg_wm_base");
            let app_surf = app_comp.create_surface(&app_qh, ());
            let app_xdg = app_wm.get_xdg_surface(&app_surf, &app_qh, ());
            let _app_top = app_xdg.get_toplevel(&app_qh, ());
            app_surf.commit();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );

            let (_app_file, _app_pool, app_buf) =
                create_solid_shm_buffer(&app_shm, &app_qh, out_w, out_h, [240, 20, 20, 255]);
            app_surf.attach(Some(&app_buf), 0, 0);
            app_surf.damage_buffer(0, 0, out_w as i32, out_h as i32);
            app_surf.commit();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );

            // Settle initial spawn spring/fade animation so the window reaches full opacity.
            for _ in 0..200 {
                state.last_tick = state
                    .last_tick
                    .checked_sub(std::time::Duration::from_millis(16))
                    .unwrap_or(state.last_tick);
                if !state.tick_animations() {
                    break;
                }
            }

            // Render unlocked frame -> center pixel MUST be bright RED.
            scene
                .render_frame_into_view(
                    &mut state,
                    &mut panel_host,
                    &target_view,
                    Some(&target_tex),
                    wgpu::TextureFormat::Rgba8Unorm,
                    (out_w, out_h),
                    StageBRenderOptions {
                        include_cursor: false,
                        ..StageBRenderOptions::display()
                    },
                )
                .expect("render unlocked frame");
            let unlocked_px =
                readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
                    .expect("readback unlocked frame");
            let center_unlocked = pixel_at(&unlocked_px, out_w, out_w / 2, out_h / 2);
            assert!(
                center_unlocked[0] > 200 && center_unlocked[1] < 40 && center_unlocked[2] < 40,
                "unlocked frame must show bright RED app window, got {center_unlocked:?}"
            );

            // 2. Connect Locker Client 1 and lock via ext-session-lock-v1.
            let (srv_lock, cli_lock) = UnixStream::pair().expect("lock socket pair");
            display
                .handle()
                .insert_client(srv_lock, Arc::new(ClientState::default()))
                .expect("insert lock client");
            let lock_conn = Connection::from_socket(cli_lock).expect("lock conn");
            let mut lock_queue = lock_conn.new_event_queue::<TestLockerClient>();
            let lock_qh = lock_queue.handle();
            let _lock_reg = lock_conn.display().get_registry(&lock_qh, ());
            let mut locker = TestLockerClient::default();
            pump_pair(
                &mut display,
                &mut state,
                &lock_conn,
                &mut lock_queue,
                &mut locker,
            );

            let lock_mgr = locker
                .lock_manager
                .clone()
                .expect("ext_session_lock_manager_v1 global");
            let lock_obj = lock_mgr.lock(&lock_qh, ());
            pump_pair(
                &mut display,
                &mut state,
                &lock_conn,
                &mut lock_queue,
                &mut locker,
            );
            assert_eq!(
                locker.locked_events, 0,
                "locker must NOT receive Locked before a locked frame is presented"
            );
            assert!(state.mark_all_outputs_locked_frame_presented());
            pump_pair(
                &mut display,
                &mut state,
                &lock_conn,
                &mut lock_queue,
                &mut locker,
            );

            assert_eq!(locker.locked_events, 1, "locker must receive Locked event");
            assert_eq!(locker.finished_events, 0);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
            assert!(
                !state.is_session_lock_secure(),
                "lock must not be secure before lock surface commits"
            );

            // Direct scanout MUST fall back immediately with SessionLocked while locked.
            let scanout_caps = OutputScanoutCaps {
                output_size: Size::new(out_w as i32, out_h as i32),
                scale: 1.0,
                transform: OutputTransform::Normal,
                primary_plane_formats: vec![ScanoutFormatModifier::new(
                    DRM_FORMAT_XRGB8888,
                    DRM_FORMAT_MOD_LINEAR,
                )],
                supports_explicit_sync: false,
                has_hardware_cursor: true,
                has_ctm_color_override: false,
                supports_async_flip: false,
                tearing_policy: kylver_gpu::TearingPolicy::Off,
            };
            assert_eq!(
                scene.evaluate_output_scanout(&state, &scanout_caps),
                DirectScanoutDecision::Composite {
                    reason: DirectScanoutFallbackReason::SessionLocked,
                }
            );

            // (a) Before any lock surface commits, EVERY single pixel must be opaque solid black.
            scene
                .render_frame_into_view(
                    &mut state,
                    &mut panel_host,
                    &target_view,
                    Some(&target_tex),
                    wgpu::TextureFormat::Rgba8Unorm,
                    (out_w, out_h),
                    StageBRenderOptions {
                        include_cursor: false,
                        ..StageBRenderOptions::display()
                    },
                )
                .expect("render censored black frame");
            let censored_px =
                readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
                    .expect("readback censored frame");
            assert!(
                censored_px
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| *px == [0, 0, 0, 255]),
                "locked frame before commit must be 100% opaque solid black with 0% client pixels"
            );

            // (b) Create ext_session_lock_surface_v1 and commit a solid GREEN wl_shm buffer.
            let lock_comp = locker.compositor.clone().expect("locker wl_compositor");
            let lock_shm = locker.shm.clone().expect("locker wl_shm");
            let lock_out = locker.output.clone().expect("locker wl_output");
            let lock_surf = lock_comp.create_surface(&lock_qh, ());
            let lock_role = lock_obj.get_lock_surface(&lock_surf, &lock_out, &lock_qh, ());
            pump_pair(
                &mut display,
                &mut state,
                &lock_conn,
                &mut lock_queue,
                &mut locker,
            );
            let &(cfg_serial, cfg_w, cfg_h) = locker
                .configures
                .last()
                .expect("lock surface must receive configure");
            assert_eq!((cfg_w, cfg_h), (out_w, out_h));

            let (_lock_file, _lock_pool, lock_buf) =
                create_solid_shm_buffer(&lock_shm, &lock_qh, cfg_w, cfg_h, [20, 225, 45, 255]);
            lock_role.ack_configure(cfg_serial);
            lock_surf.attach(Some(&lock_buf), 0, 0);
            lock_surf.damage_buffer(0, 0, cfg_w as i32, cfg_h as i32);
            lock_surf.commit();
            pump_pair(
                &mut display,
                &mut state,
                &lock_conn,
                &mut lock_queue,
                &mut locker,
            );
            assert!(
                state.is_session_lock_secure(),
                "lock must become secure once wl_shm lock surface commits"
            );

            scene
                .render_frame_into_view(
                    &mut state,
                    &mut panel_host,
                    &target_view,
                    Some(&target_tex),
                    wgpu::TextureFormat::Rgba8Unorm,
                    (out_w, out_h),
                    StageBRenderOptions {
                        include_cursor: false,
                        ..StageBRenderOptions::display()
                    },
                )
                .expect("render wl_shm lock surface frame");
            let shm_lock_px =
                readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
                    .expect("readback wl_shm lock frame");
            let center_shm = pixel_at(&shm_lock_px, out_w, out_w / 2, out_h / 2);
            assert!(
                center_shm[1] > 200 && center_shm[0] < 40 && center_shm[2] < 60,
                "wl_shm lock surface must render exclusively bright GREEN, got {center_shm:?}"
            );

            // (f) Unlock via unlock_and_destroy -> restores desktop rendering and app focus.
            lock_role.destroy();
            lock_obj.unlock_and_destroy();
            pump_pair(
                &mut display,
                &mut state,
                &lock_conn,
                &mut lock_queue,
                &mut locker,
            );
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
            assert!(!state.is_session_lock_secure());
            assert!(
                matches!(
                    state.keyboard.current_focus(),
                    Some(FocusTarget::Wayland(_))
                ),
                "unlock_and_destroy must restore keyboard focus to underlying Wayland app"
            );

            scene
                .render_frame_into_view(
                    &mut state,
                    &mut panel_host,
                    &target_view,
                    Some(&target_tex),
                    wgpu::TextureFormat::Rgba8Unorm,
                    (out_w, out_h),
                    StageBRenderOptions {
                        include_cursor: false,
                        ..StageBRenderOptions::display()
                    },
                )
                .expect("render post-unlock desktop frame");
            let restored_px =
                readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
                    .expect("readback restored frame");
            let center_restored = pixel_at(&restored_px, out_w, out_w / 2, out_h / 2);
            assert!(
                center_restored[0] > 200 && center_restored[1] < 40 && center_restored[2] < 40,
                "post-unlock frame must restore bright RED desktop app, got {center_restored:?}"
            );

            // (b2) Second lock cycle using GPU-free `kylver_rune_surface_v1` memfd lock surface!
            let (srv_rune_lock, cli_rune_lock) = UnixStream::pair().expect("rune lock pair");
            display
                .handle()
                .insert_client(srv_rune_lock, Arc::new(ClientState::default()))
                .expect("insert rune lock client");
            let rlock_conn = Connection::from_socket(cli_rune_lock).expect("rlock conn");
            let mut rlock_queue = rlock_conn.new_event_queue::<TestLockerClient>();
            let rlock_qh = rlock_queue.handle();
            let _rlock_reg = rlock_conn.display().get_registry(&rlock_qh, ());
            let mut rlocker = TestLockerClient::default();
            pump_pair(
                &mut display,
                &mut state,
                &rlock_conn,
                &mut rlock_queue,
                &mut rlocker,
            );

            let rlock_mgr = rlocker.lock_manager.clone().expect("lock manager");
            let rlock_rune_mgr = rlocker
                .rune_manager
                .clone()
                .expect("kylver_rune_surface_manager_v1 global");
            let rlock_obj = rlock_mgr.lock(&rlock_qh, ());
            pump_pair(
                &mut display,
                &mut state,
                &rlock_conn,
                &mut rlock_queue,
                &mut rlocker,
            );
            assert_eq!(rlocker.locked_events, 0);
            assert!(state.mark_all_outputs_locked_frame_presented());
            pump_pair(
                &mut display,
                &mut state,
                &rlock_conn,
                &mut rlock_queue,
                &mut rlocker,
            );
            assert_eq!(rlocker.locked_events, 1);

            let rlock_comp = rlocker.compositor.clone().expect("comp");
            let rlock_out = rlocker.output.clone().expect("output");
            let rlock_surf = rlock_comp.create_surface(&rlock_qh, ());
            let rlock_role = rlock_obj.get_lock_surface(&rlock_surf, &rlock_out, &rlock_qh, ());
            let rlock_rune = rlock_rune_mgr.attach_surface(&rlock_surf, &rlock_qh, ());
            pump_pair(
                &mut display,
                &mut state,
                &rlock_conn,
                &mut rlock_queue,
                &mut rlocker,
            );
            let &(rcfg_serial, rcfg_w, rcfg_h) =
                rlocker.configures.last().expect("rune lock configure");
            assert_eq!((rcfg_w, rcfg_h), (out_w, out_h));

            let ring_layout =
                RingLayout::new(256, rune::text::ATLAS_SIZE, 256).expect("ring layout");
            let writer =
                ShmRingWriter::create("lock-rune-test", ring_layout).expect("ShmRingWriter");
            rlock_rune.attach_ring(writer.as_fd(), ring_layout.total_byte_size() as u32);

            let mut runtime = Runtime::new(
                (),
                |_m: &(), _cx: &mut Cx<()>| -> El {
                    col().w_full().h_full().fill(Color {
                        r: 0.02,
                        g: 0.08,
                        b: 0.92,
                        a: 1.0,
                    })
                },
                (rcfg_w as f32, rcfg_h as f32),
                Env::new(true, 1.0),
            );
            runtime.set_font_smoothing(FontSmoothing::Off);
            let _ = runtime.frame(0.0);
            let inst_bytes: &[u8] = bytemuck::cast_slice(runtime.instances.as_slice());
            let inst_count = writer
                .write_slot_instances(0, inst_bytes)
                .expect("write rune lock instances");
            rlock_rune.commit_frame(0, 1, inst_count, 0, 0, 0, 0, rcfg_w, rcfg_h, 0, 255, 0);
            rlock_role.ack_configure(rcfg_serial);
            rlock_surf.commit();
            pump_pair(
                &mut display,
                &mut state,
                &rlock_conn,
                &mut rlock_queue,
                &mut rlocker,
            );

            assert!(
                state.is_session_lock_secure(),
                "kylver_rune_surface_v1 lock surface must mark session lock secure"
            );

            scene
                .render_frame_into_view(
                    &mut state,
                    &mut panel_host,
                    &target_view,
                    Some(&target_tex),
                    wgpu::TextureFormat::Rgba8Unorm,
                    (out_w, out_h),
                    StageBRenderOptions {
                        include_cursor: false,
                        ..StageBRenderOptions::display()
                    },
                )
                .expect("render kylver_rune_surface_v1 lock frame");
            let rune_lock_px =
                readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
                    .expect("readback rune lock frame");
            let center_rune = pixel_at(&rune_lock_px, out_w, out_w / 2, out_h / 2);
            assert!(
                center_rune[2] > 200 && center_rune[0] < 40,
                "kylver_rune_surface_v1 lock surface must render exclusively bright BLUE, got {center_rune:?}"
            );

            // (e) Simulate locker crash without unlock_and_destroy -> LockedCrashed MUST censor
            //     immediately back to 100% opaque solid black (0% app pixels AND 0% stale locker pixels).
            drop(rlock_rune);
            drop(rlock_role);
            drop(rlock_obj);
            drop(rlock_surf);
            drop(rlock_queue);
            drop(rlock_conn);
            display
                .dispatch_clients(&mut state)
                .expect("dispatch rune locker crash");
            let _ = state.poll_session_lock();
            assert_eq!(
                state.core.session_lock_phase(),
                SessionLockPhase::LockedCrashed
            );

            scene
                .render_frame_into_view(
                    &mut state,
                    &mut panel_host,
                    &target_view,
                    Some(&target_tex),
                    wgpu::TextureFormat::Rgba8Unorm,
                    (out_w, out_h),
                    StageBRenderOptions {
                        include_cursor: false,
                        ..StageBRenderOptions::display()
                    },
                )
                .expect("render LockedCrashed frame");
            let crashed_px = readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
                .expect("readback LockedCrashed frame");
            assert!(
                crashed_px
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| *px == [0, 0, 0, 255]),
                "LockedCrashed frame must be 100% opaque solid black"
            );

            // Recover from LockedCrashed with a fresh locker and unlock cleanly.
            let (srv_rec, cli_rec) = UnixStream::pair().expect("recovery lock pair");
            display
                .handle()
                .insert_client(srv_rec, Arc::new(ClientState::default()))
                .expect("insert recovery locker");
            let rec_conn = Connection::from_socket(cli_rec).expect("rec conn");
            let mut rec_queue = rec_conn.new_event_queue::<TestLockerClient>();
            let rec_qh = rec_queue.handle();
            let _rec_reg = rec_conn.display().get_registry(&rec_qh, ());
            let mut rec_locker = TestLockerClient::default();
            pump_pair(
                &mut display,
                &mut state,
                &rec_conn,
                &mut rec_queue,
                &mut rec_locker,
            );
            let rec_mgr = rec_locker.lock_manager.clone().expect("rec lock mgr");
            let rec_lock = rec_mgr.lock(&rec_qh, ());
            pump_pair(
                &mut display,
                &mut state,
                &rec_conn,
                &mut rec_queue,
                &mut rec_locker,
            );
            assert_eq!(rec_locker.locked_events, 0);
            assert!(state.mark_all_outputs_locked_frame_presented());
            pump_pair(
                &mut display,
                &mut state,
                &rec_conn,
                &mut rec_queue,
                &mut rec_locker,
            );
            assert_eq!(rec_locker.locked_events, 1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);

            rec_lock.unlock_and_destroy();
            pump_pair(
                &mut display,
                &mut state,
                &rec_conn,
                &mut rec_queue,
                &mut rec_locker,
            );
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
        }

        #[test]
        fn session_lock_input_isolation_competing_client_crash_recovery_and_screencopy_lockdown() {
            let out_w = 640_u32;
            let out_h = 480_u32;
            let mut display: Display<KylverState> = Display::new().expect("Wayland display");
            let mut state = KylverState::new(
                display.handle(),
                "kylver-lock-security-test".to_owned(),
                Size::new(out_w as i32, out_h as i32),
                false,
                None,
                None,
                None,
            )
            .expect("KylverState");
            state.headless_mode = true;

            // 1. Connect regular desktop app client + bind seat, output, and screencopy.
            let (srv_app, cli_app) = UnixStream::pair().expect("app pair");
            display
                .handle()
                .insert_client(srv_app, Arc::new(ClientState::default()))
                .expect("insert app");
            let app_conn = Connection::from_socket(cli_app).expect("app conn");
            let mut app_queue = app_conn.new_event_queue::<TestAppClient>();
            let app_qh = app_queue.handle();
            let app_reg = app_conn.display().get_registry(&app_qh, ());
            let mut app = TestAppClient::default();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );

            let app_comp = app.compositor.clone().expect("app comp");
            let app_shm = app.shm.clone().expect("app shm");
            let app_wm = app.wm_base.clone().expect("app wm_base");
            let app_out = app.output.clone().expect("app output");
            let app_surf = app_comp.create_surface(&app_qh, ());
            let app_xdg = app_wm.get_xdg_surface(&app_surf, &app_qh, ());
            let _app_top = app_xdg.get_toplevel(&app_qh, ());
            app_surf.commit();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            let (_af, _ap, app_buf) =
                create_solid_shm_buffer(&app_shm, &app_qh, out_w, out_h, [200, 30, 30, 255]);
            app_surf.attach(Some(&app_buf), 0, 0);
            app_surf.commit();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            assert!(
                app.kb_enters >= 1,
                "app must receive initial keyboard focus"
            );

            // Start an active screen recording and a pending zwlr_screencopy frame BEFORE locking.
            let tmp = tempfile::tempdir().expect("tempdir");
            let rec_path = tmp.path().join("pre-lock-rec.mp4");
            state
                .execute_capture_action(CaptureAction::RecordStart {
                    target: CaptureTarget::FullScreen,
                    include_cursor: false,
                    audio: CaptureAudioMode::None,
                    fps: 30,
                    save_path: Some(rec_path.to_string_lossy().into_owned()),
                })
                .expect("start pre-lock recording");
            assert!(state.capture.is_recording());

            let (sc_name, sc_ver) = app.screencopy_global.expect("screencopy global");
            let app_backend = app_conn.backend();
            let sc_mgr_id = app_backend
                .send_request(
                    Message {
                        sender_id: app_reg.id(),
                        opcode: 0,
                        args: [
                            Argument::Uint(sc_name),
                            Argument::Str(Some(Box::new(
                                std::ffi::CString::new("zwlr_screencopy_manager_v1")
                                    .expect("cstring"),
                            ))),
                            Argument::Uint(sc_ver),
                            Argument::NewId(ClientObjectId::null()),
                        ]
                        .into_iter()
                        .collect(),
                    },
                    Some(Arc::new(NoopObjData)),
                    Some((ServerScMgr::interface(), sc_ver)),
                )
                .expect("bind screencopy manager");

            let pre_lock_sc_log = Arc::new(Mutex::new(ScFrameLog::default()));
            let _pre_lock_frame = app_backend
                .send_request(
                    Message {
                        sender_id: sc_mgr_id.clone(),
                        opcode: 0, // capture_output
                        args: [
                            Argument::NewId(ClientObjectId::null()),
                            Argument::Int(0),
                            Argument::Object(app_out.id()),
                        ]
                        .into_iter()
                        .collect(),
                    },
                    Some(Arc::new(ScFrameData(Arc::clone(&pre_lock_sc_log)))),
                    Some((ServerScFrame::interface(), sc_ver)),
                )
                .expect("pre-lock capture_output");
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            assert!(
                pre_lock_sc_log.lock().expect("lock").buffer_events >= 1,
                "pre-lock screencopy should advertise buffer while unlocked"
            );

            // 2. Connect Locker Client 1 and acquire the session lock.
            let (srv_l1, cli_l1) = UnixStream::pair().expect("locker 1 pair");
            display
                .handle()
                .insert_client(srv_l1, Arc::new(ClientState::default()))
                .expect("insert locker 1");
            let l1_conn = Connection::from_socket(cli_l1).expect("l1 conn");
            let mut l1_queue = l1_conn.new_event_queue::<TestLockerClient>();
            let l1_qh = l1_queue.handle();
            let _l1_reg = l1_conn.display().get_registry(&l1_qh, ());
            let mut l1 = TestLockerClient::default();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);

            let l1_mgr = l1.lock_manager.clone().expect("l1 lock manager");
            let l1_lock = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 0);
            assert!(state.mark_all_outputs_locked_frame_presented());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );

            assert_eq!(l1.locked_events, 1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
            // Active recording MUST be stopped and pending screencopy frame MUST have failed!
            assert!(
                !state.capture.is_recording(),
                "lock entry must stop active screen recording"
            );
            assert_eq!(
                pre_lock_sc_log.lock().expect("lock").failed_events,
                1,
                "pending pre-lock zwlr_screencopy frame must fail on lock entry"
            );
            assert!(
                app.kb_leaves >= 1,
                "underlying app must receive wl_keyboard::leave on lock"
            );

            // New screencopy request while locked MUST immediately emit Failed!
            let locked_sc_log = Arc::new(Mutex::new(ScFrameLog::default()));
            let _locked_frame = app_backend
                .send_request(
                    Message {
                        sender_id: sc_mgr_id.clone(),
                        opcode: 0,
                        args: [
                            Argument::NewId(ClientObjectId::null()),
                            Argument::Int(0),
                            Argument::Object(app_out.id()),
                        ]
                        .into_iter()
                        .collect(),
                    },
                    Some(Arc::new(ScFrameData(Arc::clone(&locked_sc_log)))),
                    Some((ServerScFrame::interface(), sc_ver)),
                )
                .expect("locked capture_output");
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            assert_eq!(locked_sc_log.lock().expect("lock").failed_events, 1);
            assert_eq!(locked_sc_log.lock().expect("lock").buffer_events, 0);

            // (d) Competing Locker Client 2 MUST receive Finished and NEVER Locked!
            let (srv_l2, cli_l2) = UnixStream::pair().expect("locker 2 pair");
            display
                .handle()
                .insert_client(srv_l2, Arc::new(ClientState::default()))
                .expect("insert locker 2");
            let l2_conn = Connection::from_socket(cli_l2).expect("l2 conn");
            let mut l2_queue = l2_conn.new_event_queue::<TestLockerClient>();
            let l2_qh = l2_queue.handle();
            let _l2_reg = l2_conn.display().get_registry(&l2_qh, ());
            let mut l2 = TestLockerClient::default();
            pump_pair(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
            let l2_mgr = l2.lock_manager.clone().expect("l2 lock manager");
            let _l2_lock = l2_mgr.lock(&l2_qh, ());
            pump_pair(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
            assert_eq!(
                l2.finished_events, 1,
                "competing second lock client must receive Finished"
            );
            assert_eq!(
                l2.locked_events, 0,
                "competing second lock client must never receive Locked"
            );

            // (c) Commit Locker Client 1's lock surface and verify strict keyboard + pointer isolation.
            let l1_comp = l1.compositor.clone().expect("l1 comp");
            let l1_shm = l1.shm.clone().expect("l1 shm");
            let l1_out = l1.output.clone().expect("l1 out");
            let l1_surf = l1_comp.create_surface(&l1_qh, ());
            let l1_role = l1_lock.get_lock_surface(&l1_surf, &l1_out, &l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            let &(l1_serial, l1_w, l1_h) = l1.configures.last().expect("l1 configure");
            let (_lf, _lp, l1_buf) =
                create_solid_shm_buffer(&l1_shm, &l1_qh, l1_w, l1_h, [10, 20, 30, 255]);
            l1_role.ack_configure(l1_serial);
            l1_surf.attach(Some(&l1_buf), 0, 0);
            l1_surf.commit();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert!(state.is_session_lock_secure());
            assert!(
                matches!(
                    state.surface_under_pointer(),
                    Some((FocusTarget::LockSurface(_), _))
                ),
                "pointer hit-test while locked must target LockSurface only"
            );

            app.keys_received.clear();
            app.ptr_buttons.clear();
            app.ptr_motions = 0;

            // Pointer motion & click go strictly to Locker 1, never to underlying app.
            state.apply_pointer_motion((120.0, 90.0).into(), 10);
            state.apply_pointer_button(0x110, ButtonState::Pressed, 11);
            state.apply_pointer_button(0x110, ButtonState::Released, 12);
            // Typing key 'a' (evdev 30 -> XKB keycode 38) goes strictly to Locker 1.
            state.handle_key_event(Keycode::new(38), KeyState::Pressed, 13);
            state.handle_key_event(Keycode::new(38), KeyState::Released, 14);
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );

            assert!(l1.ptr_enters >= 1 && !l1.ptr_buttons.is_empty());
            assert!(
                l1.keys_received.iter().any(|&(k, _)| k == 30),
                "locker must receive typed keys, got {:?}",
                l1.keys_received
            );
            assert!(
                app.keys_received.is_empty(),
                "underlying app must receive ZERO keys while locked"
            );
            assert!(
                app.ptr_buttons.is_empty() && app.ptr_motions == 0,
                "underlying app must receive ZERO pointer events while locked"
            );

            // Keybind suppression: injected workflow key chord must do nothing while locked.
            assert!(
                !state.trigger_key_chord(&KeyChord::new(
                    KeyModifiers {
                        mod_key: true,
                        shift: false,
                        ctrl: false,
                    },
                    "2",
                )),
                "workflow key chords must be suppressed while locked"
            );
            assert_eq!(state.core.active_workspace(), 1);

            // VT switch policy + reset_keyboard_modifiers verification:
            // Press LeftCtrl (evdev 29 -> 37) + LeftAlt (evdev 56 -> 64) + F2 (evdev 60 -> 68).
            state.handle_key_event(Keycode::new(37), KeyState::Pressed, 20);
            state.handle_key_event(Keycode::new(64), KeyState::Pressed, 21);
            state.handle_key_event(Keycode::new(68), KeyState::Pressed, 22);
            assert_eq!(
                state.take_pending_vt_switch(),
                Some(2),
                "Ctrl+Alt+F2 must trigger VT switch when allow_vt_switch_while_locked is true"
            );
            assert!(state.modifiers.ctrl && state.modifiers.alt);
            state.reset_keyboard_modifiers();
            assert!(
                state.keyboard.pressed_keys().is_empty(),
                "reset_keyboard_modifiers must release all pressed keys"
            );
            assert!(
                !state.modifiers.ctrl
                    && !state.modifiers.alt
                    && !state.modifiers.shift
                    && !state.modifiers.logo,
                "reset_keyboard_modifiers must zero depressed modifiers"
            );

            // Disabling allow_vt_switch_while_locked blocks Ctrl+Alt+F2.
            state.session_lock.policy.allow_vt_switch_while_locked = false;
            state.handle_key_event(Keycode::new(37), KeyState::Pressed, 30);
            state.handle_key_event(Keycode::new(64), KeyState::Pressed, 31);
            state.handle_key_event(Keycode::new(68), KeyState::Pressed, 32);
            assert_eq!(
                state.take_pending_vt_switch(),
                None,
                "VT switch must be blocked when allow_vt_switch_while_locked is false"
            );
            state.reset_keyboard_modifiers();

            // Opt-in media key (evdev KEY_VOLUMEUP = 115 -> XKB keycode 123) is intercepted.
            state.handle_key_event(Keycode::new(123), KeyState::Pressed, 40);
            state.handle_key_event(Keycode::new(123), KeyState::Released, 41);
            assert_eq!(
                state.session_lock.take_pending_media_keys(),
                vec![LockedMediaKey::AudioRaiseVolume]
            );

            // (e) Simulate Locker Client 1 crash (disconnect WITHOUT unlock_and_destroy).
            drop(l1_role);
            drop(l1_lock);
            drop(l1_surf);
            drop(l1_queue);
            drop(l1_conn);
            display
                .dispatch_clients(&mut state)
                .expect("dispatch crash");
            let _ = state.poll_session_lock();
            assert_eq!(
                state.core.session_lock_phase(),
                SessionLockPhase::LockedCrashed,
                "locker crash must transition to LockedCrashed, NEVER Unlocked"
            );
            assert!(state.core.is_locked());
            assert!(!state.is_session_lock_secure());
            assert!(state.keyboard.current_focus().is_none());
            assert!(state.surface_under_pointer().is_none());
            assert_eq!(
                state.execute_capture_action(CaptureAction::Status),
                Err("session is locked".to_owned())
            );

            // Screencopy while LockedCrashed MUST still fail immediately!
            let crashed_sc_log = Arc::new(Mutex::new(ScFrameLog::default()));
            let _crashed_frame = app_backend
                .send_request(
                    Message {
                        sender_id: sc_mgr_id,
                        opcode: 0,
                        args: [
                            Argument::NewId(ClientObjectId::null()),
                            Argument::Int(0),
                            Argument::Object(app_out.id()),
                        ]
                        .into_iter()
                        .collect(),
                    },
                    Some(Arc::new(ScFrameData(Arc::clone(&crashed_sc_log)))),
                    Some((ServerScFrame::interface(), sc_ver)),
                )
                .expect("crashed capture_output");
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            assert_eq!(crashed_sc_log.lock().expect("lock").failed_events, 1);

            // (f) Fresh Locker Client 3 recovers from LockedCrashed -> locks -> unlocks cleanly.
            let (srv_l3, cli_l3) = UnixStream::pair().expect("locker 3 pair");
            display
                .handle()
                .insert_client(srv_l3, Arc::new(ClientState::default()))
                .expect("insert locker 3");
            let l3_conn = Connection::from_socket(cli_l3).expect("l3 conn");
            let mut l3_queue = l3_conn.new_event_queue::<TestLockerClient>();
            let l3_qh = l3_queue.handle();
            let _l3_reg = l3_conn.display().get_registry(&l3_qh, ());
            let mut l3 = TestLockerClient::default();
            pump_pair(&mut display, &mut state, &l3_conn, &mut l3_queue, &mut l3);
            let l3_mgr = l3.lock_manager.clone().expect("l3 lock manager");
            let l3_lock = l3_mgr.lock(&l3_qh, ());
            pump_pair(&mut display, &mut state, &l3_conn, &mut l3_queue, &mut l3);
            assert_eq!(l3.locked_events, 0);
            assert!(state.mark_all_outputs_locked_frame_presented());
            pump_pair(&mut display, &mut state, &l3_conn, &mut l3_queue, &mut l3);
            assert_eq!(l3.locked_events, 1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);

            l3_lock.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l3_conn, &mut l3_queue, &mut l3);
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
            assert!(
                matches!(
                    state.keyboard.current_focus(),
                    Some(FocusTarget::Wayland(_))
                ),
                "unlock after crash recovery must cleanly restore desktop focus"
            );
        }

        #[test]
        fn competing_client_pipelined_unlock_and_get_lock_surface_cannot_bypass_lock() {
            use smithay::input::SeatHandler;

            let mut display = Display::<KylverState>::new().expect("wayland display");
            let mut state = KylverState::new(
                display.handle(),
                "test-lock-adv".to_owned(),
                kylver_core::Size::new(1280, 720),
                false,
                None,
                None,
                None,
            )
            .expect("init KylverState");

            // Connect a background app client and simulate it holding a custom cursor surface
            // prior to lock entry.
            let (srv_app, cli_app) = UnixStream::pair().expect("app socket pair");
            display
                .handle()
                .insert_client(srv_app, Arc::new(ClientState::default()))
                .expect("insert app");
            let app_conn = Connection::from_socket(cli_app).expect("app conn");
            let mut app_queue = app_conn.new_event_queue::<TestAppClient>();
            let app_qh = app_queue.handle();
            let _app_reg = app_conn.display().get_registry(&app_qh, ());
            let mut app = TestAppClient::default();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            let app_comp = app.compositor.clone().expect("app wl_compositor");
            let app_wm = app.wm_base.clone().expect("app xdg_wm_base");
            let app_surf = app_comp.create_surface(&app_qh, ());
            let app_xdg = app_wm.get_xdg_surface(&app_surf, &app_qh, ());
            let _app_top = app_xdg.get_toplevel(&app_qh, ());
            app_surf.commit();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );

            // Set custom surface cursor from background app before lock.
            let app_server_surf = match state.keyboard.current_focus() {
                Some(FocusTarget::Wayland(surf)) => surf,
                other => panic!("expected Wayland app focus, got {other:?}"),
            };
            let seat = state.seat.clone();
            state.cursor_image(&seat, CursorImageStatus::Surface(app_server_surf.clone()));
            assert!(matches!(state.cursor_status, CursorImageStatus::Surface(_)));

            // 1. Connect Locker 1, acquire session lock, and commit a valid lock surface.
            let (srv_l1, cli_l1) = UnixStream::pair().expect("locker 1 pair");
            display
                .handle()
                .insert_client(srv_l1, Arc::new(ClientState::default()))
                .expect("insert locker 1");
            let l1_conn = Connection::from_socket(cli_l1).expect("l1 conn");
            let mut l1_queue = l1_conn.new_event_queue::<TestLockerClient>();
            let l1_qh = l1_queue.handle();
            let _l1_reg = l1_conn.display().get_registry(&l1_qh, ());
            let mut l1 = TestLockerClient::default();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);

            let l1_mgr = l1.lock_manager.clone().expect("l1 lock manager");
            let l1_lock = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 0);
            assert!(state.mark_all_outputs_locked_frame_presented());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);

            // Pre-lock app cursor MUST have been cleared back to default named cursor!
            assert_eq!(state.cursor_status, CursorImageStatus::default_named());
            // Background app attempting to set a custom cursor surface while locked MUST be ignored!
            state.cursor_image(&seat, CursorImageStatus::Surface(app_server_surf));
            assert_eq!(
                state.cursor_status,
                CursorImageStatus::default_named(),
                "non-locker client cursor surface must be rejected while locked"
            );

            let l1_client_id = state
                .session_lock
                .active_client_id()
                .expect("locker 1 must be active_client_id");

            let l1_comp = l1.compositor.clone().expect("l1 comp");
            let l1_shm = l1.shm.clone().expect("l1 shm");
            let l1_out = l1.output.clone().expect("l1 out");
            let l1_surf = l1_comp.create_surface(&l1_qh, ());
            let l1_role = l1_lock.get_lock_surface(&l1_surf, &l1_out, &l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            let &(l1_serial, l1_w, l1_h) = l1.configures.last().expect("l1 configure");
            let (_lf, _lp, l1_buf) =
                create_solid_shm_buffer(&l1_shm, &l1_qh, l1_w, l1_h, [15, 25, 35, 255]);
            l1_role.ack_configure(l1_serial);
            l1_surf.attach(Some(&l1_buf), 0, 0);
            l1_surf.commit();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert!(
                state.is_session_lock_secure(),
                "locker 1 must hold a secure lock before adversarial attacks"
            );

            // 2. Adversarial Client 2: pipelines `mgr.lock()` + `unlock_and_destroy()` in the
            //    same flush (the exact Smithay 0.7.0 missing-return 0-day exploit!).
            let (srv_c2, cli_c2) = UnixStream::pair().expect("rogue client 2 pair");
            display
                .handle()
                .insert_client(srv_c2, Arc::new(ClientState::default()))
                .expect("insert rogue client 2");
            let c2_conn = Connection::from_socket(cli_c2).expect("c2 conn");
            let mut c2_queue = c2_conn.new_event_queue::<TestLockerClient>();
            let c2_qh = c2_queue.handle();
            let _c2_reg = c2_conn.display().get_registry(&c2_qh, ());
            let mut c2 = TestLockerClient::default();
            pump_pair(&mut display, &mut state, &c2_conn, &mut c2_queue, &mut c2);

            let c2_mgr = c2.lock_manager.clone().expect("c2 lock manager");
            let rogue_lock = c2_mgr.lock(&c2_qh, ());
            rogue_lock.unlock_and_destroy();
            let _ = c2_conn.flush();
            display
                .dispatch_clients(&mut state)
                .expect("dispatch rogue unlock_and_destroy");
            display
                .flush_clients()
                .expect("flush rogue unlock_and_destroy");

            // Session MUST remain strictly Locked, secure, and owned exclusively by Locker 1!
            assert_eq!(
                state.core.session_lock_phase(),
                SessionLockPhase::Locked,
                "competing client pipelined lock()+unlock_and_destroy() must NEVER unlock session"
            );
            assert!(
                state.is_session_lock_secure(),
                "is_session_lock_secure() must remain true after competing InvalidUnlock attack"
            );
            assert_eq!(
                state.session_lock.active_client_id(),
                Some(l1_client_id.clone()),
                "Locker 1 must retain exclusive lock ownership"
            );

            // 3. Adversarial Client 3: pipelines `mgr.lock()` + `get_lock_surface()` in the same
            //    flush to try to hijack Locker 1's output or poison duplicate-output tracking.
            let (srv_c3, cli_c3) = UnixStream::pair().expect("rogue client 3 pair");
            display
                .handle()
                .insert_client(srv_c3, Arc::new(ClientState::default()))
                .expect("insert rogue client 3");
            let c3_conn = Connection::from_socket(cli_c3).expect("c3 conn");
            let mut c3_queue = c3_conn.new_event_queue::<TestLockerClient>();
            let c3_qh = c3_queue.handle();
            let _c3_reg = c3_conn.display().get_registry(&c3_qh, ());
            let mut c3 = TestLockerClient::default();
            pump_pair(&mut display, &mut state, &c3_conn, &mut c3_queue, &mut c3);

            let c3_mgr = c3.lock_manager.clone().expect("c3 lock manager");
            let c3_comp = c3.compositor.clone().expect("c3 comp");
            let c3_out = c3.output.clone().expect("c3 out");
            let rogue_lock2 = c3_mgr.lock(&c3_qh, ());
            let rogue_wl_surf = c3_comp.create_surface(&c3_qh, ());
            let _rogue_role = rogue_lock2.get_lock_surface(&rogue_wl_surf, &c3_out, &c3_qh, ());
            pump_pair(&mut display, &mut state, &c3_conn, &mut c3_queue, &mut c3);

            assert_eq!(
                c3.finished_events, 1,
                "competing client 3 must receive Finished"
            );
            assert_eq!(c3.locked_events, 0);
            assert!(
                c3.configures.is_empty(),
                "competing client 3 inert lock surface must never receive configure"
            );
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
            assert!(state.is_session_lock_secure());
            assert_eq!(state.session_lock.active_client_id(), Some(l1_client_id));

            // 4. Locker 1 destroys its lock surface and recreates a new one on the SAME output:
            //    dead surfaces must be pruned cleanly without false DuplicateOutput errors.
            l1_role.destroy();
            l1_surf.destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert!(
                !state.is_session_lock_secure(),
                "destroying active lock surface must drop lock security back to solid black"
            );

            let l1_surf2 = l1_comp.create_surface(&l1_qh, ());
            let l1_role2 = l1_lock.get_lock_surface(&l1_surf2, &l1_out, &l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            let &(l1_serial2, l1_w2, l1_h2) = l1
                .configures
                .last()
                .expect("recreated lock surface on same output must receive configure");
            let (_lf2, _lp2, l1_buf2) =
                create_solid_shm_buffer(&l1_shm, &l1_qh, l1_w2, l1_h2, [40, 50, 60, 255]);
            l1_role2.ack_configure(l1_serial2);
            l1_surf2.attach(Some(&l1_buf2), 0, 0);
            l1_surf2.commit();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert!(
                state.is_session_lock_secure(),
                "recreated lock surface on pruned output must restore secure lock"
            );

            // 5. Legitimate unlock from Locker 1 still succeeds cleanly.
            l1_lock.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
        }

        #[test]
        fn admin_unlock_from_logind_sends_finished_clears_lock_and_restores_focus() {
            let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
            let mut state = KylverState::new(
                display.handle(),
                "test-logind-admin-unlock".to_owned(),
                Size::new(640, 480),
                false,
                None,
                None,
                None,
            )
            .expect("init KylverState");

            // Unlocked session: admin unlock is an idempotent no-op.
            assert!(!state.admin_unlock_from_logind());
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

            // Connect a background app client so focus restoration can be verified.
            let (srv_app, cli_app) = UnixStream::pair().expect("app socket pair");
            display
                .handle()
                .insert_client(srv_app, Arc::new(ClientState::default()))
                .expect("insert app");
            let app_conn = Connection::from_socket(cli_app).expect("app conn");
            let mut app_queue = app_conn.new_event_queue::<TestAppClient>();
            let app_qh = app_queue.handle();
            let _app_reg = app_conn.display().get_registry(&app_qh, ());
            let mut app = TestAppClient::default();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            let app_comp = app.compositor.clone().expect("app wl_compositor");
            let app_wm = app.wm_base.clone().expect("app xdg_wm_base");
            let app_surf = app_comp.create_surface(&app_qh, ());
            let app_xdg = app_wm.get_xdg_surface(&app_surf, &app_qh, ());
            let _app_top = app_xdg.get_toplevel(&app_qh, ());
            app_surf.commit();
            pump_pair(
                &mut display,
                &mut state,
                &app_conn,
                &mut app_queue,
                &mut app,
            );
            assert!(matches!(
                state.keyboard.current_focus(),
                Some(FocusTarget::Wayland(_))
            ));

            // Connect locker, acquire confirmed lock, and commit a lock surface.
            let (srv_l1, cli_l1) = UnixStream::pair().expect("locker pair");
            display
                .handle()
                .insert_client(srv_l1, Arc::new(ClientState::default()))
                .expect("insert locker");
            let l1_conn = Connection::from_socket(cli_l1).expect("locker conn");
            let mut l1_queue = l1_conn.new_event_queue::<TestLockerClient>();
            let l1_qh = l1_queue.handle();
            let _l1_reg = l1_conn.display().get_registry(&l1_qh, ());
            let mut l1 = TestLockerClient::default();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);

            let l1_mgr = l1.lock_manager.clone().expect("lock manager");
            let l1_comp = l1.compositor.clone().expect("compositor");
            let l1_shm = l1.shm.clone().expect("wl_shm");
            let l1_out = l1.output.clone().expect("wl_output");
            let l1_lock = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 0);
            assert!(state.mark_all_outputs_locked_frame_presented());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 1);
            assert_eq!(l1.finished_events, 0);

            let l1_surf = l1_comp.create_surface(&l1_qh, ());
            let l1_role = l1_lock.get_lock_surface(&l1_surf, &l1_out, &l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            let &(serial, w, h) = l1.configures.last().expect("configure");
            let (_f, _p, buf) = create_solid_shm_buffer(&l1_shm, &l1_qh, w, h, [10, 20, 30, 255]);
            l1_role.ack_configure(serial);
            l1_surf.attach(Some(&buf), 0, 0);
            l1_surf.commit();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert!(state.is_session_lock_secure());
            assert!(matches!(
                state.keyboard.current_focus(),
                Some(FocusTarget::LockSurface(_))
            ));

            // Trusted logind admin unlock: sends `finished()` to locker, clears ActiveLockSession,
            // transitions to Unlocked, restores focus to desktop window, and marks needs_redraw.
            state.needs_redraw = false;
            assert!(state.admin_unlock_from_logind());
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
            assert!(state.session_lock.active.is_none());
            assert!(!state.is_session_lock_secure());
            assert!(state.needs_redraw);
            assert!(matches!(
                state.keyboard.current_focus(),
                Some(FocusTarget::Wayland(_))
            ));

            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(
                l1.finished_events, 1,
                "active ExtSessionLockV1 must receive finished() on admin logind unlock"
            );

            // Locker destroying its finished lock object must succeed cleanly without protocol
            // errors or transitioning into LockedCrashed.
            l1_role.destroy();
            l1_lock.destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert!(
                l1_conn.protocol_error().is_none(),
                "destroying a finished ExtSessionLockV1 after admin unlock must not post InvalidDestroy"
            );
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

            // Recovery from `SessionLockPhase::Locking` (before any locker acquires the lock):
            state.dispatch(Action::LockSession);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
            assert_eq!(state.keyboard.current_focus(), None);
            state.needs_redraw = false;
            assert!(state.admin_unlock_from_logind());
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
            assert!(state.needs_redraw);
            assert!(matches!(
                state.keyboard.current_focus(),
                Some(FocusTarget::Wayland(_))
            ));

            // Recovery from `SessionLockPhase::LockedCrashed` (after an active locker dies
            // without issuing `unlock_and_destroy`):
            let (srv_l2, cli_l2) = UnixStream::pair().expect("locker 2 pair");
            display
                .handle()
                .insert_client(srv_l2, Arc::new(ClientState::default()))
                .expect("insert locker 2");
            let l2_conn = Connection::from_socket(cli_l2).expect("locker 2 conn");
            let mut l2_queue = l2_conn.new_event_queue::<TestLockerClient>();
            let l2_qh = l2_queue.handle();
            let _l2_reg = l2_conn.display().get_registry(&l2_qh, ());
            let mut l2 = TestLockerClient::default();
            pump_pair(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
            let l2_mgr = l2.lock_manager.clone().expect("locker 2 lock manager");
            let _l2_lock = l2_mgr.lock(&l2_qh, ());
            pump_pair(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
            assert_eq!(l2.locked_events, 0);
            assert!(state.mark_all_outputs_locked_frame_presented());
            pump_pair(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);

            // Drop locker 2 without `unlock_and_destroy` -> transitions to LockedCrashed.
            drop(_l2_lock);
            drop(l2_mgr);
            drop(_l2_reg);
            drop(l2_queue);
            drop(l2_conn);
            let _ = display.dispatch_clients(&mut state);
            let _ = state.poll_session_lock();
            assert_eq!(
                state.core.session_lock_phase(),
                SessionLockPhase::LockedCrashed
            );
            assert_eq!(state.keyboard.current_focus(), None);

            state.needs_redraw = false;
            assert!(state.admin_unlock_from_logind());
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
            assert!(state.session_lock.active.is_none());
            assert!(state.needs_redraw);
            assert!(matches!(
                state.keyboard.current_focus(),
                Some(FocusTarget::Wayland(_))
            ));
        }

        #[test]
        fn locked_event_waits_for_all_active_outputs_and_handles_removal_dpms_and_early_teardown() {
            use kylver_protocol::ipc::OutputSummary;

            let mut display = Display::<KylverState>::new().expect("wayland display");
            let mut state = KylverState::new(
                display.handle(),
                "test-lock-deferred".to_owned(),
                Size::new(1280, 720),
                false,
                None,
                None,
                None,
            )
            .expect("init KylverState");
            let out1 = state.primary_output().expect("primary output").id;
            let out2 = state.add_output(OutputSummary {
                name: "DP-2".to_owned(),
                width: 1920,
                height: 1080,
                refresh_mhz: 60_000,
                scale_120: 120,
                x: 1280,
                y: 0,
                transform: 0,
                enabled: true,
                ..OutputSummary::default()
            });

            let connect_locker =
                |display: &mut Display<KylverState>,
                 state: &mut KylverState|
                 -> (Connection, EventQueue<TestLockerClient>, TestLockerClient) {
                    let (srv, cli) = UnixStream::pair().expect("locker socket pair");
                    display
                        .handle()
                        .insert_client(srv, Arc::new(ClientState::default()))
                        .expect("insert locker");
                    let conn = Connection::from_socket(cli).expect("locker conn");
                    let mut queue = conn.new_event_queue::<TestLockerClient>();
                    let qh = queue.handle();
                    let _reg = conn.display().get_registry(&qh, ());
                    let mut client = TestLockerClient::default();
                    pump_pair(display, state, &conn, &mut queue, &mut client);
                    (conn, queue, client)
                };

            // 1. Two active outputs: locked() MUST stay deferred until BOTH output 1 and output 2
            //    present a locked frame. Competing second locker while pending gets finished().
            let (l1_conn, mut l1_queue, mut l1) = connect_locker(&mut display, &mut state);
            let l1_qh = l1_queue.handle();
            let l1_mgr = l1.lock_manager.clone().expect("l1 lock manager");
            state.needs_redraw = false;
            let l1_lock = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);

            assert_eq!(
                l1.locked_events, 0,
                "locked() must NOT be sent before active outputs present"
            );
            assert_eq!(l1.finished_events, 0);
            assert!(state.needs_redraw, "lock() must mark outputs for redraw");
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
            assert!(state.session_lock.has_live_lock());
            assert!(!state.session_lock.has_confirmed_lock());
            assert!(state.session_lock.is_output_pending_locked(out1));
            assert!(state.session_lock.is_output_pending_locked(out2));

            // Competing locker while first lock is STILL pending presentation MUST get finished().
            let (l2_conn, mut l2_queue, mut l2) = connect_locker(&mut display, &mut state);
            let l2_qh = l2_queue.handle();
            let l2_mgr = l2.lock_manager.clone().expect("l2 lock manager");
            let _l2_lock = l2_mgr.lock(&l2_qh, ());
            pump_pair(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
            assert_eq!(
                l2.finished_events, 1,
                "competing locker while first lock is pending presentation must get finished()"
            );
            assert_eq!(l2.locked_events, 0);

            // Present on output 1 only -> STILL must NOT send locked()!
            assert!(!state.mark_output_locked_frame_presented(out1));
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(
                l1.locked_events, 0,
                "presenting output 1 alone must NOT send locked() while output 2 is pending"
            );
            assert!(!state.session_lock.is_output_pending_locked(out1));
            assert!(state.session_lock.is_output_pending_locked(out2));

            // Presenting output 1 a second time is a no-op while output 2 is still pending.
            assert!(!state.mark_output_locked_frame_presented(out1));
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 0);

            // Present on output 2 -> NOW locked() fires exactly ONCE!
            assert!(state.mark_output_locked_frame_presented(out2));
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(
                l1.locked_events, 1,
                "presenting output 2 must send locked() once both outputs presented"
            );
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
            assert!(state.session_lock.has_confirmed_lock());
            assert!(!state.session_lock.has_pending_locked_outputs());

            // Subsequent frame presents MUST NOT emit a duplicate locked() event.
            assert!(!state.mark_output_locked_frame_presented(out1));
            assert!(!state.mark_output_locked_frame_presented(out2));
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 1);

            l1_lock.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

            // 2. Powering off (DPMS-off) a pending output unblocks locked().
            let l1_lock2 = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 1);
            assert!(!state.mark_output_locked_frame_presented(out1));
            assert!(state.set_output_powered_for_lock(out2, false));
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(
                l1.locked_events, 2,
                "powering off remaining pending output must unblock locked()"
            );
            l1_lock2.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

            // Restore out2 powered on for next check.
            assert!(!state.set_output_powered_for_lock(out2, true));

            // 3b. Regression: DPMS-off -> disable (`reconfigure_output(enabled = false)`) ->
            //     re-enable (`reconfigure_output(enabled = true)`) must clear stale
            //     `powered_off_outputs` so the re-enabled output is awaited before `locked()`.
            assert!(!state.set_output_powered_for_lock(out2, false));
            assert!(state.session_lock.is_output_powered_off(out2));
            let mut out2_disabled = state.outputs.get(out2).expect("out2").info.clone();
            out2_disabled.enabled = false;
            state
                .reconfigure_output(out2, out2_disabled)
                .expect("disable out2");
            assert!(
                !state.session_lock.is_output_powered_off(out2),
                "disabling a DPMS-off output must clear stale powered_off_outputs entry"
            );
            let mut out2_reenabled = state.outputs.get(out2).expect("out2").info.clone();
            out2_reenabled.enabled = true;
            state
                .reconfigure_output(out2, out2_reenabled)
                .expect("re-enable out2");

            let l1_lock_reenable = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 2);
            assert!(state.session_lock.is_output_pending_locked(out1));
            assert!(
                state.session_lock.is_output_pending_locked(out2),
                "re-enabled output must be awaited before emitting locked()"
            );
            assert!(!state.mark_output_locked_frame_presented(out1));
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(
                l1.locked_events, 2,
                "presenting out1 alone must not emit locked() while re-enabled out2 is pending"
            );
            assert!(state.mark_output_locked_frame_presented(out2));
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 3);
            l1_lock_reenable.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

            // 3c. Removing a pending output unblocks locked().
            let l1_lock3 = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 3);
            assert!(!state.mark_output_locked_frame_presented(out1));
            assert!(state.remove_output(out2).is_some());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(
                l1.locked_events, 4,
                "removing remaining pending output must unblock locked()"
            );
            l1_lock3.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

            // 4. Zero active outputs (all outputs DPMS-off OR 0 outputs OR VT paused) sends
            //    locked() immediately without hanging.
            assert!(!state.set_output_powered_for_lock(out1, false));
            let l1_lock4 = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(
                l1.locked_events, 5,
                "lock() when all outputs are DPMS-off must send locked() immediately"
            );
            l1_lock4.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert!(!state.set_output_powered_for_lock(out1, true));

            // VT paused (inactive session): sends locked() immediately.
            assert!(!state.set_session_lock_presentation_paused(true));
            let l1_lock5 = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(
                l1.locked_events, 6,
                "lock() while VT presentation is paused must send locked() immediately"
            );
            l1_lock5.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert!(!state.set_session_lock_presentation_paused(false));

            // 5. Client calling `destroy()` before `locked()` was sent is protocol-valid (no
            //    InvalidDestroy), transitions safely to `LockedCrashed`, and subsequent frame
            //    presentation does not panic or emit `locked()`.
            let l1_lock6 = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 6);
            l1_lock6.destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert!(
                l1_conn.protocol_error().is_none(),
                "destroy() before locked() must NOT post InvalidDestroy"
            );
            assert_eq!(
                state.core.session_lock_phase(),
                SessionLockPhase::LockedCrashed
            );
            assert!(!state.mark_output_locked_frame_presented(out1));
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(l1.locked_events, 6);

            // 6. Client calling `unlock_and_destroy()` before `locked()` was sent posts
            //    `Error::InvalidUnlock` and keeps session locked (`LockedCrashed`).
            let (l3_conn, mut l3_queue, mut l3) = connect_locker(&mut display, &mut state);
            let l3_qh = l3_queue.handle();
            let l3_mgr = l3.lock_manager.clone().expect("l3 lock manager");
            let l3_lock = l3_mgr.lock(&l3_qh, ());
            l3_lock.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l3_conn, &mut l3_queue, &mut l3);
            assert!(
                l3_conn.protocol_error().is_some(),
                "unlock_and_destroy() before locked() must post InvalidUnlock protocol error"
            );
            assert_eq!(
                state.core.session_lock_phase(),
                SessionLockPhase::LockedCrashed,
                "invalid early unlock_and_destroy must never unlock the session"
            );
            assert!(!state.mark_output_locked_frame_presented(out1));

            // 7. Zero outputs registered at all -> locked() fires immediately.
            assert!(state.remove_output(out1).is_some());
            assert_eq!(state.outputs.len(), 0);
            let l1_lock7 = l1_mgr.lock(&l1_qh, ());
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(
                l1.locked_events, 7,
                "lock() with zero outputs must send locked() immediately"
            );
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
            l1_lock7.unlock_and_destroy();
            pump_pair(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
            assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
        }
    }
}
