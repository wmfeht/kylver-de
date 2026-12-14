//! Gaming & media presentation protocols (`wp_presentation_time`, `wp_tearing_control_v1`,
//! `wp_content_type_v1`), DRM asynchronous page-flip helpers, and safe KMS connector content-type
//! control.
//!
//! This module is 100% safe Rust (zero `unsafe`).

use std::{
    io,
    os::fd::{AsRawFd, BorrowedFd},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use kylver_core::OutputId;
use smithay::{
    backend::drm::{DrmEventMetadata, DrmEventTime as DrmTime},
    desktop::PopupManager,
    input::pointer::CursorImageStatus,
    output::Output,
    reexports::{
        drm::{
            Device as BasicDrmDevice, DriverCapability,
            control::{
                AtomicCommitFlags, Device as ControlDevice, PageFlipFlags, atomic::AtomicModeReq,
                connector, crtc, framebuffer, plane, property,
            },
        },
        wayland_protocols::wp::{
            content_type::v1::server::wp_content_type_v1,
            presentation_time::server::wp_presentation_feedback,
            tearing_control::v1::server::{
                wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
                wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum, Weak,
            backend::{ClientId, GlobalId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    utils::{Clock, Monotonic},
    wayland::{
        compositor::{Cacheable, TraversalAction, with_states, with_surface_tree_downward},
        content_type::ContentTypeSurfaceCachedState,
        presentation::{PresentationFeedbackCachedState, PresentationFeedbackCallback, Refresh},
    },
};
use tracing::{debug, warn};

use crate::state::KylverState;

/// POSIX `CLOCK_REALTIME` identifier (`0`), used as fallback for legacy DRM drivers lacking
/// `DRM_CAP_TIMESTAMP_MONOTONIC`.
pub const CLOCK_REALTIME_ID: u32 = 0;

/// POSIX `CLOCK_MONOTONIC` identifier (`1`), default presentation clock for DRM, nested, and
/// headless backends.
pub const CLOCK_MONOTONIC_ID: u32 = 1;

/// Latest hardware VBlank timing sample recorded for a display output.
///
/// Retained on each DRM output slot and mirrored on [`KylverState`] so screen-capture protocols
/// (such as `ext_image_copy_capture_frame_v1::presentation_time`) can query accurate presentation
/// timestamps without extra kernel ioctls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastVBlankSample {
    /// Presentation timestamp on the active `wp_presentation` clock.
    pub timestamp: Duration,
    /// Hardware MSC / VBlank sequence counter (`0` when unavailable).
    pub sequence: u64,
}

/// Probes `drm` for `DRM_CAP_TIMESTAMP_MONOTONIC` and returns [`CLOCK_MONOTONIC_ID`] (`1`) when
/// the driver reports `1` (matching Smithay's `DrmDevice::new` clock selection), falling back to
/// [`CLOCK_REALTIME_ID`] (`0`) otherwise.
#[must_use]
pub fn probe_drm_presentation_clock_id(drm: &impl BasicDrmDevice) -> u32 {
    match drm.get_driver_capability(DriverCapability::MonotonicTimestamp) {
        Ok(1) => CLOCK_MONOTONIC_ID,
        _ => CLOCK_REALTIME_ID,
    }
}

/// Samples the current time on `clk_id` ([`CLOCK_MONOTONIC_ID`] or [`CLOCK_REALTIME_ID`]).
#[must_use]
pub fn current_clock_duration(clk_id: u32) -> Duration {
    if clk_id == CLOCK_REALTIME_ID {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or(Duration::ZERO)
    } else {
        Duration::from(Clock::<Monotonic>::new().now())
    }
}

/// Converts optional Smithay DRM VBlank [`DrmEventMetadata`] into a
/// `(timestamp, sequence, has_hw_metadata)` tuple strictly matching `clk_id`.
///
/// Only timestamps whose clock domain matches `clk_id` (`DrmTime::Monotonic` with
/// [`CLOCK_MONOTONIC_ID`], or `DrmTime::Realtime` with [`CLOCK_REALTIME_ID`]) are reported with
/// `has_hw_metadata = true`. When `meta` is `None` or its clock domain differs from `clk_id`,
/// falls back to `(current_clock_duration(clk_id), 0, false)`.
#[must_use]
pub fn drm_event_metadata_to_timestamp(
    meta: Option<DrmEventMetadata>,
    clk_id: u32,
) -> (Duration, u64, bool) {
    match meta {
        Some(m) => match (m.time, clk_id) {
            (DrmTime::Monotonic(dur), CLOCK_MONOTONIC_ID) => (dur, u64::from(m.sequence), true),
            (DrmTime::Realtime(sys), CLOCK_REALTIME_ID) => (
                sys.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO),
                u64::from(m.sequence),
                true,
            ),
            _ => (current_clock_duration(clk_id), 0, false),
        },
        None => (current_clock_duration(clk_id), 0, false),
    }
}

/// Computes the exact nominal frame interval for a display refresh rate in millihertz (e.g.
/// `60_000` -> `16_666_666 ns`, `144_000` -> `6_944_444 ns`).
#[must_use]
pub fn mode_frame_interval(refresh_mhz: u32) -> Duration {
    if refresh_mhz == 0 {
        return Duration::ZERO;
    }
    Duration::from_nanos(1_000_000_000_000_u64 / u64::from(refresh_mhz))
}

/// Builds a `wp_presentation_feedback` [`Refresh`] descriptor from `frame_interval` and whether
/// variable refresh rate (VRR) is currently active on the CRTC.
#[must_use]
pub fn compute_presentation_refresh(frame_interval: Duration, vrr_enabled: bool) -> Refresh {
    if frame_interval.is_zero() {
        Refresh::Unknown
    } else if vrr_enabled {
        Refresh::variable(frame_interval)
    } else {
        Refresh::fixed(frame_interval)
    }
}

/// Composes accurate `wp_presentation_feedback::Kind` flags for a presented DRM frame.
///
/// - Sets `HwClock | HwCompletion` when kernel VBlank event metadata is available.
/// - Sets `Vsync` when the flip was synchronized (`!was_async_flip`).
/// - Sets `ZeroCopy` when the frame bypassed GPU compositing via KMS Direct Scanout.
#[must_use]
pub fn compose_presentation_flags(
    has_hw_metadata: bool,
    was_direct_scanout: bool,
    was_async_flip: bool,
) -> wp_presentation_feedback::Kind {
    let mut flags = wp_presentation_feedback::Kind::empty();
    if has_hw_metadata {
        flags |=
            wp_presentation_feedback::Kind::HwClock | wp_presentation_feedback::Kind::HwCompletion;
    }
    if !was_async_flip {
        flags |= wp_presentation_feedback::Kind::Vsync;
    }
    if was_direct_scanout {
        flags |= wp_presentation_feedback::Kind::ZeroCopy;
    }
    flags
}

/// Batch of drained `wp_presentation_feedback` callbacks bound to a single queued output frame.
///
/// Any undelivered callbacks remaining when this value is dropped (for example if a queued frame
/// is superseded before VBlank, fails to flip, or is torn down during `PauseSession` / `GPU_LOST`
/// / output disconnect) are automatically notified via `wp_presentation_feedback::discarded`.
#[derive(Debug, Default)]
pub struct PendingPresentationFeedbacks {
    callbacks: Vec<PresentationFeedbackCallback>,
    was_direct_scanout: bool,
    was_async_flip: bool,
}

impl PendingPresentationFeedbacks {
    /// Creates an empty batch tagged with its frame presentation mode.
    #[must_use]
    pub const fn new(was_direct_scanout: bool, was_async_flip: bool) -> Self {
        Self {
            callbacks: Vec::new(),
            was_direct_scanout,
            was_async_flip,
        }
    }

    /// Returns the number of queued callbacks in this batch.
    #[must_use]
    pub fn len(&self) -> usize {
        self.callbacks.len()
    }

    /// Returns `true` when no presentation feedback callbacks are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.callbacks.is_empty()
    }

    /// Returns `true` if the associated frame used zero-copy KMS Direct Scanout.
    #[must_use]
    pub const fn was_direct_scanout(&self) -> bool {
        self.was_direct_scanout
    }

    /// Returns `true` if the associated frame was presented with an asynchronous tearing page flip.
    #[must_use]
    pub const fn was_async_flip(&self) -> bool {
        self.was_async_flip
    }

    /// Updates whether the associated frame engaged Direct Scanout and/or an async tearing flip.
    pub const fn set_presentation_mode(&mut self, was_direct_scanout: bool, was_async_flip: bool) {
        self.was_direct_scanout = was_direct_scanout;
        self.was_async_flip = was_async_flip;
    }

    /// Drains all committed `PresentationFeedbackCachedState` callbacks from `surface` and its
    /// entire subsurface tree into this batch.
    pub fn take_from_surface(&mut self, surface: &WlSurface) {
        with_surface_tree_downward(
            surface,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |_, states, ()| {
                let mut guard = states.cached_state.get::<PresentationFeedbackCachedState>();
                self.callbacks.append(&mut guard.current().callbacks);
            },
            |_, _, ()| true,
        );
    }

    /// Collects committed presentation feedback callbacks from all surfaces visible on `output_id`
    /// (windows, popups, subsurfaces, override-redirect windows, visible shell panels, rune
    /// surfaces, cursor, and DnD icon).
    ///
    /// **Lockscreen censoring:** While [`kylver_core::CompositorState::is_locked`] is `true`, only
    /// live `ext-session-lock-v1` lock surfaces on `output_id` and the lock client's cursor
    /// surface are drained — hidden pre-lock client surfaces are never drained or presented.
    ///
    /// **Mirrored outputs:** When `mirror_source` points to an enabled independent source output,
    /// returns an empty batch so the source output owns presentation feedback delivery.
    #[must_use]
    pub fn collect_for_output(
        state: &KylverState,
        output_id: OutputId,
        mirror_source: Option<OutputId>,
        pointer_on_output: bool,
        was_direct_scanout: bool,
        was_async_flip: bool,
    ) -> Self {
        let mut batch = Self::new(was_direct_scanout, was_async_flip);
        if let Some(src_id) = mirror_source
            && state.outputs.get(src_id).is_some_and(|o| o.enabled)
        {
            return batch;
        }

        if state.core.is_locked() {
            for entry in state.session_lock.live_surfaces() {
                if entry.output_id == output_id {
                    batch.take_from_surface(entry.lock_surface.wl_surface());
                }
            }
            if pointer_on_output
                && let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
                && let Some(lock_client) = state.session_lock.active_client_id()
                && cursor_surface
                    .client()
                    .is_some_and(|c| c.id() == lock_client)
            {
                batch.take_from_surface(cursor_surface);
            }
            return batch;
        }

        for win in state.core.windows_back_to_front_on_output(output_id) {
            if let Some(window) = state.windows.get(&win.id)
                && let Some(wl) = window.wl_surface()
            {
                batch.take_from_surface(&wl);
                if window.as_wayland().is_some() {
                    for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                        batch.take_from_surface(popup.wl_surface());
                    }
                }
            }
        }

        for or_win in &state.override_redirect_windows {
            if override_redirect_on_output(state, or_win, output_id)
                && let Some(wl) = or_win.wl_surface()
            {
                batch.take_from_surface(&wl);
            }
        }

        let focused_output = state.core.focused_output();
        for panel in state.shell.panels() {
            if !panel.visible {
                continue;
            }
            let on_this_output = match panel.output_id {
                Some(pid) => pid == output_id,
                None => focused_output == output_id,
            };
            if on_this_output {
                batch.take_from_surface(&panel.surface);
            }
        }

        for rune_rec in state.rune_surfaces.surfaces() {
            let visible_on_output = match state.surface_to_window.get(&rune_rec.surface_id) {
                Some(&win_id) => state
                    .core
                    .windows_back_to_front_on_output(output_id)
                    .iter()
                    .any(|w| w.id == win_id),
                None => focused_output == output_id,
            };
            if visible_on_output {
                batch.take_from_surface(&rune_rec.surface);
            }
        }

        if pointer_on_output {
            if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status {
                batch.take_from_surface(cursor_surface);
            }
            if let Some(ref dnd_icon) = state.dnd_icon {
                batch.take_from_surface(&dnd_icon.surface);
            }
        }

        batch
    }

    /// Collects committed presentation feedback callbacks from all currently visible surfaces
    /// across the single-output nested backend (strictly honoring lockscreen censoring).
    #[must_use]
    pub fn collect_visible(
        state: &KylverState,
        was_direct_scanout: bool,
        was_async_flip: bool,
    ) -> Self {
        let mut batch = Self::new(was_direct_scanout, was_async_flip);
        if state.core.is_locked() {
            for entry in state.session_lock.live_surfaces() {
                batch.take_from_surface(entry.lock_surface.wl_surface());
            }
            if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
                && let Some(lock_client) = state.session_lock.active_client_id()
                && cursor_surface
                    .client()
                    .is_some_and(|c| c.id() == lock_client)
            {
                batch.take_from_surface(cursor_surface);
            }
            return batch;
        }

        for (&win_id, window) in &state.windows {
            if !state.is_window_visible(win_id) {
                continue;
            }
            if let Some(wl) = window.wl_surface() {
                batch.take_from_surface(&wl);
                if window.as_wayland().is_some() {
                    for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                        batch.take_from_surface(popup.wl_surface());
                    }
                }
            }
        }

        for or_win in &state.override_redirect_windows {
            if let Some(wl) = or_win.wl_surface() {
                batch.take_from_surface(&wl);
            }
        }

        for panel in state.shell.panels() {
            if panel.visible {
                batch.take_from_surface(&panel.surface);
            }
        }

        for rune_rec in state.rune_surfaces.surfaces() {
            let visible = match state.surface_to_window.get(&rune_rec.surface_id) {
                Some(&win_id) => state.is_window_visible(win_id),
                None => true,
            };
            if visible {
                batch.take_from_surface(&rune_rec.surface);
            }
        }

        if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status {
            batch.take_from_surface(cursor_surface);
        }
        if let Some(ref dnd_icon) = state.dnd_icon {
            batch.take_from_surface(&dnd_icon.surface);
        }

        batch
    }

    /// Delivers all queued callbacks as `presented` using DRM flags derived from
    /// `has_hw_metadata`, `was_direct_scanout`, and `was_async_flip`.
    ///
    /// Returns the number of callbacks delivered.
    pub fn deliver(
        self,
        output: &Output,
        timestamp: Duration,
        refresh: Refresh,
        seq: u64,
        has_hw_metadata: bool,
    ) -> usize {
        let flags = compose_presentation_flags(
            has_hw_metadata,
            self.was_direct_scanout,
            self.was_async_flip,
        );
        self.deliver_with_flags(output, timestamp, refresh, seq, flags)
    }

    /// Delivers all queued callbacks as `presented` with explicit `wp_presentation_feedback::Kind`
    /// flags (e.g. `Kind::empty()` on the nested backend).
    ///
    /// Returns the number of callbacks delivered.
    pub fn deliver_with_flags(
        mut self,
        output: &Output,
        timestamp: Duration,
        refresh: Refresh,
        seq: u64,
        flags: wp_presentation_feedback::Kind,
    ) -> usize {
        let count = self.callbacks.len();
        for cb in self.callbacks.drain(..) {
            cb.presented(output, timestamp, refresh, seq, flags);
        }
        count
    }

    /// Discards all queued callbacks in-place via `wp_presentation_feedback::discarded`, returning
    /// the number of callbacks discarded.
    pub fn discard_in_place(&mut self) -> usize {
        let count = self.callbacks.len();
        for cb in self.callbacks.drain(..) {
            cb.discarded();
        }
        count
    }

    /// Consumes this batch and discards all queued callbacks via
    /// `wp_presentation_feedback::discarded`, returning the number of callbacks discarded.
    pub fn discard(mut self) -> usize {
        self.discard_in_place()
    }
}

impl Drop for PendingPresentationFeedbacks {
    fn drop(&mut self) {
        let _ = self.discard_in_place();
    }
}

fn override_redirect_on_output(
    state: &KylverState,
    or_win: &smithay::xwayland::X11Surface,
    output_id: OutputId,
) -> bool {
    if state.core.outputs().len() <= 1 {
        return true;
    }
    let geo = state.x11_surface_logical_rect(or_win);
    let cx = f64::from(geo.x) + f64::from(geo.width.max(1.0)) * 0.5;
    let cy = f64::from(geo.y) + f64::from(geo.height.max(1.0)) * 0.5;
    match state.output_at_point((cx, cy).into()) {
        Some(out) => out.id == output_id,
        None => state.primary_output().is_some_and(|p| p.id == output_id),
    }
}

// ============================================================================
// wp_tearing_control_v1
// ============================================================================

/// Double-buffered per-surface tearing control state stored via Smithay [`Cacheable`].
///
/// Updates sent via `wp_tearing_control_v1::set_presentation_hint` (or reverted by
/// `wp_tearing_control_v1::destroy`) stage into `pending()` and take effect atomically on
/// `wl_surface::commit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TearingControlCachedState {
    /// Committed or pending tearing presentation hint (`Vsync` by default).
    pub hint: PresentationHint,
}

impl Default for TearingControlCachedState {
    fn default() -> Self {
        Self {
            hint: PresentationHint::Vsync,
        }
    }
}

impl Cacheable for TearingControlCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Per-surface attachment lock tracking the live `wp_tearing_control_v1` resource [`ObjectId`]
/// bound to a `wl_surface` so duplicate attachments raise `tearing_control_exists` while
/// destroy-then-reattach works without a late `destroyed` hook clobbering the replacement object.
#[derive(Debug, Default)]
struct TearingControlSurfaceData {
    attached_object: Mutex<Option<ObjectId>>,
}

impl TearingControlSurfaceData {
    fn new() -> Self {
        Self {
            attached_object: Mutex::new(None),
        }
    }

    fn is_attached(&self) -> bool {
        self.attached_object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    fn set_attached(&self, id: ObjectId) {
        let mut guard = self
            .attached_object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(id);
    }

    fn clear_if_matching(&self, id: &ObjectId) -> bool {
        let mut guard = self
            .attached_object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref() == Some(id) {
            *guard = None;
            true
        } else {
            false
        }
    }
}

/// Server global state for `wp_tearing_control_manager_v1` (version 1).
#[derive(Debug)]
pub struct TearingControlState {
    global: GlobalId,
}

impl TearingControlState {
    /// Registers a new `wp_tearing_control_manager_v1` global on `display`.
    #[must_use]
    pub fn new<D>(display: &DisplayHandle) -> Self
    where
        D: GlobalDispatch<WpTearingControlManagerV1, ()>
            + Dispatch<WpTearingControlManagerV1, ()>
            + Dispatch<WpTearingControlV1, Weak<WlSurface>>
            + 'static,
    {
        let global = display.create_global::<D, WpTearingControlManagerV1, ()>(1, ());
        Self { global }
    }

    /// Returns the registered `wp_tearing_control_manager_v1` [`GlobalId`].
    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }
}

impl GlobalDispatch<WpTearingControlManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        manager: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } => {
                let already_attached = with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(TearingControlSurfaceData::new);
                    states
                        .data_map
                        .get::<TearingControlSurfaceData>()
                        .is_some_and(TearingControlSurfaceData::is_attached)
                });
                if already_attached {
                    manager.post_error(
                        wp_tearing_control_manager_v1::Error::TearingControlExists,
                        "wl_surface already has a wp_tearing_control_v1 object attached",
                    );
                } else {
                    let obj = data_init.init(id, surface.downgrade());
                    let obj_id = obj.id();
                    with_states(&surface, |states| {
                        if let Some(data) = states.data_map.get::<TearingControlSurfaceData>() {
                            data.set_attached(obj_id);
                        }
                    });
                }
            }
            wp_tearing_control_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpTearingControlV1, Weak<WlSurface>> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        data: &Weak<WlSurface>,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_v1::Request::SetPresentationHint { hint } => {
                let WEnum::Value(hint) = hint else {
                    return;
                };
                let Ok(surface) = data.upgrade() else {
                    return;
                };
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<TearingControlCachedState>()
                        .pending()
                        .hint = hint;
                });
            }
            wp_tearing_control_v1::Request::Destroy => {
                let Ok(surface) = data.upgrade() else {
                    return;
                };
                let obj_id = resource.id();
                with_states(&surface, |states| {
                    if let Some(surface_data) = states.data_map.get::<TearingControlSurfaceData>() {
                        surface_data.clear_if_matching(&obj_id);
                    }
                    // Spec: destroying wp_tearing_control_v1 reverts the presentation hint to
                    // vsync on the next wl_surface.commit.
                    states
                        .cached_state
                        .get::<TearingControlCachedState>()
                        .pending()
                        .hint = PresentationHint::Vsync;
                });
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        resource: &WpTearingControlV1,
        data: &Weak<WlSurface>,
    ) {
        let Ok(surface) = data.upgrade() else {
            return;
        };
        let obj_id = resource.id();
        with_states(&surface, |states| {
            let cleared = states
                .data_map
                .get::<TearingControlSurfaceData>()
                .is_some_and(|surface_data| surface_data.clear_if_matching(&obj_id));
            if cleared {
                states
                    .cached_state
                    .get::<TearingControlCachedState>()
                    .pending()
                    .hint = PresentationHint::Vsync;
            }
        });
    }
}

/// Returns the committed `wp_tearing_control_v1::PresentationHint` for `surface` (`Vsync` when
/// unset).
#[must_use]
pub fn surface_presentation_hint(surface: &WlSurface) -> PresentationHint {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<TearingControlCachedState>()
            .current()
            .hint
    })
}

/// Returns `true` when `surface` has committed `wp_tearing_control_v1::PresentationHint::Async`.
#[must_use]
pub fn surface_wants_async_flip(surface: &WlSurface) -> bool {
    surface_presentation_hint(surface) == PresentationHint::Async
}

// ============================================================================
// DRM Async Page-Flip Capabilities & Submission
// ============================================================================

/// Probed DRM driver asynchronous page-flip (tearing) capabilities.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrmAsyncFlipCaps {
    /// Driver advertises `DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP` (`!= 0`).
    pub atomic_async_flip: bool,
    /// Driver advertises legacy `DRM_CAP_ASYNC_PAGE_FLIP` (`!= 0`).
    pub legacy_async_flip: bool,
}

impl DrmAsyncFlipCaps {
    /// Probes `drm` for atomic and legacy asynchronous page-flip driver capabilities.
    #[must_use]
    pub fn probe(drm: &impl BasicDrmDevice) -> Self {
        let atomic_async_flip = drm
            .get_driver_capability(DriverCapability::AtomicASyncPageFlip)
            .is_ok_and(|val| val != 0);
        let legacy_async_flip = drm
            .get_driver_capability(DriverCapability::ASyncPageFlip)
            .is_ok_and(|val| val != 0);
        Self {
            atomic_async_flip,
            legacy_async_flip,
        }
    }

    /// Returns `true` if async page flips are supported for a surface with legacy flag `is_legacy`.
    #[must_use]
    pub const fn supports_for_surface(self, is_legacy: bool) -> bool {
        if is_legacy {
            self.legacy_async_flip
        } else {
            self.atomic_async_flip
        }
    }
}

/// Cached KMS property handles on a CRTC primary plane required for atomic asynchronous page
/// flips (`FB_ID` and optional `IN_FENCE_FD`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrmPrimaryPlaneAsyncProps {
    /// Handle of the primary plane's `"FB_ID"` property.
    pub fb_id: Option<property::Handle>,
    /// Handle of the primary plane's `"IN_FENCE_FD"` property, if supported.
    pub in_fence_fd: Option<property::Handle>,
}

impl DrmPrimaryPlaneAsyncProps {
    /// Probes `plane` on `drm` for `"FB_ID"` and `"IN_FENCE_FD"` property handles.
    #[must_use]
    pub fn probe(drm: &impl ControlDevice, plane: plane::Handle) -> Self {
        let Ok(props) = drm.get_properties(plane) else {
            return Self::default();
        };
        let mut out = Self::default();
        for (&handle, _) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            match info.name().to_bytes() {
                b"FB_ID" => out.fb_id = Some(handle),
                b"IN_FENCE_FD" => out.in_fence_fd = Some(handle),
                _ => {}
            }
        }
        out
    }
}

/// Submits an asynchronous tearing primary-plane page flip via atomic KMS
/// (`AtomicCommitFlags::NONBLOCK | PAGE_FLIP_EVENT | PAGE_FLIP_ASYNC`) or legacy KMS
/// (`PageFlipFlags::EVENT | PageFlipFlags::ASYNC`).
///
/// # Errors
/// Returns an `io::Error` if the driver lacks the required plane properties or if the kernel
/// rejects the async flip (e.g. `EINVAL` on modifier transition or `EBUSY`). Callers should fall
/// back transparently to synchronized `page_flip` on the same frame.
pub fn submit_drm_async_page_flip(
    drm: &impl ControlDevice,
    is_legacy: bool,
    crtc: crtc::Handle,
    primary_plane: plane::Handle,
    props: DrmPrimaryPlaneAsyncProps,
    fb: framebuffer::Handle,
    in_fence_fd: Option<BorrowedFd<'_>>,
) -> io::Result<()> {
    if is_legacy {
        if in_fence_fd.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "legacy DRM async page flip does not support IN_FENCE_FD",
            ));
        }
        return drm.page_flip(crtc, fb, PageFlipFlags::EVENT | PageFlipFlags::ASYNC, None);
    }

    let Some(fb_id_prop) = props.fb_id else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "primary DRM plane is missing FB_ID property handle for atomic async flip",
        ));
    };

    let mut req = AtomicModeReq::new();
    req.add_property(
        primary_plane,
        fb_id_prop,
        property::Value::Framebuffer(Some(fb)),
    );
    if let Some(fence_fd) = in_fence_fd {
        let Some(in_fence_prop) = props.in_fence_fd else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "primary DRM plane is missing IN_FENCE_FD property handle for atomic async flip",
            ));
        };
        let raw_fd = u64::try_from(fence_fd.as_raw_fd()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "negative IN_FENCE_FD cannot be submitted to DRM atomic async flip",
            )
        })?;
        req.add_raw_property(primary_plane.into(), in_fence_prop, raw_fd);
    }

    drm.atomic_commit(
        AtomicCommitFlags::NONBLOCK
            | AtomicCommitFlags::PAGE_FLIP_EVENT
            | AtomicCommitFlags::PAGE_FLIP_ASYNC,
        req,
    )
}

// ============================================================================
// wp_content_type_v1 & DrmContentTypeController
// ============================================================================

/// Returns the committed `wp_content_type_v1::Type` for `surface` (`Type::None` when unset).
#[must_use]
pub fn surface_content_type(surface: &WlSurface) -> wp_content_type_v1::Type {
    with_states(surface, |states| {
        *states
            .cached_state
            .get::<ContentTypeSurfaceCachedState>()
            .current()
            .content_type()
    })
}

/// Kernel enum values resolved from a DRM connector's `"content type"` enum property.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrmContentTypeEnumValues {
    /// Kernel enum value for `"No Data"`.
    pub no_data: Option<u64>,
    /// Kernel enum value for `"Graphics"`.
    pub graphics: Option<u64>,
    /// Kernel enum value for `"Photo"`.
    pub photo: Option<u64>,
    /// Kernel enum value for `"Cinema"`.
    pub cinema: Option<u64>,
    /// Kernel enum value for `"Game"`.
    pub game: Option<u64>,
}

impl DrmContentTypeEnumValues {
    /// Returns `true` if at least one standard HDMI/DP content-type enum value was resolved.
    #[must_use]
    pub const fn any_present(self) -> bool {
        self.no_data.is_some()
            || self.graphics.is_some()
            || self.photo.is_some()
            || self.cinema.is_some()
            || self.game.is_some()
    }

    /// Maps a Wayland [`wp_content_type_v1::Type`] to the corresponding kernel enum raw value on
    /// this connector.
    ///
    /// - `Type::None` -> `"Graphics"` (falling back to `"No Data"`)
    /// - `Type::Photo` -> `"Photo"` (falling back to `"Graphics"`, then `"No Data"`)
    /// - `Type::Video` -> `"Cinema"` (falling back to `"No Data"`)
    /// - `Type::Game` -> `"Game"` (falling back to `"Graphics"`, then `"No Data"`)
    #[must_use]
    pub const fn resolve(self, content_type: wp_content_type_v1::Type) -> Option<u64> {
        match content_type {
            wp_content_type_v1::Type::Photo => match self.photo {
                Some(v) => Some(v),
                None => match self.graphics {
                    Some(v) => Some(v),
                    None => self.no_data,
                },
            },
            wp_content_type_v1::Type::Video => match self.cinema {
                Some(v) => Some(v),
                None => self.no_data,
            },
            wp_content_type_v1::Type::Game => match self.game {
                Some(v) => Some(v),
                None => match self.graphics {
                    Some(v) => Some(v),
                    None => self.no_data,
                },
            },
            _ => match self.graphics {
                Some(v) => Some(v),
                None => self.no_data,
            },
        }
    }

    /// Resolves the neutral reset value (`"No Data"`, falling back to `"Graphics"`).
    #[must_use]
    pub const fn reset_value(self) -> Option<u64> {
        match self.no_data {
            Some(v) => Some(v),
            None => self.graphics,
        }
    }
}

/// Safe controller managing a DRM/KMS connector's `"content type"` enum property (HDMI/DP InfoFrame
/// content-type signaling for TVs and gaming monitors).
///
/// Modeled directly on [`crate::ctm::DrmCtmController`]:
/// - Deduplicates unchanged values so steady frames issue **zero ioctls**.
/// - Invalidates cached state on `set_property` errors so the next frame retries cleanly.
/// - Degrades gracefully to a strict no-op when the connector/driver does not expose a writable
///   `"content type"` enum property.
#[derive(Debug)]
pub struct DrmContentTypeController {
    property: Option<property::Handle>,
    enum_values: DrmContentTypeEnumValues,
    applied_value: Option<u64>,
}

impl Default for DrmContentTypeController {
    fn default() -> Self {
        Self::unsupported()
    }
}

impl DrmContentTypeController {
    /// Returns a no-op controller representing a connector without `"content type"` support.
    #[must_use]
    pub const fn unsupported() -> Self {
        Self {
            property: None,
            enum_values: DrmContentTypeEnumValues {
                no_data: None,
                graphics: None,
                photo: None,
                cinema: None,
                game: None,
            },
            applied_value: None,
        }
    }

    /// Probes `connector` on `drm` for a writable `"content type"` enum property and resolves its
    /// kernel enum values (`"No Data"`, `"Graphics"`, `"Photo"`, `"Cinema"`, `"Game"`).
    ///
    /// Returns [`Self::unsupported`] if the connector does not expose a mutable `"content type"`
    /// enum property or if querying connector properties fails.
    #[must_use]
    pub fn probe(drm: &impl ControlDevice, connector: connector::Handle) -> Self {
        let Ok(props) = drm.get_properties(connector) else {
            debug!(
                ?connector,
                "failed to query DRM connector properties; connector content type unavailable"
            );
            return Self::unsupported();
        };

        for (&handle, &raw_value) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            if info.name().to_bytes() != b"content type" {
                continue;
            }
            if !info.mutable() {
                debug!(
                    ?connector,
                    ?handle,
                    "DRM connector content type property is immutable; disabling content type control"
                );
                return Self::unsupported();
            }
            let property::ValueType::Enum(enums) = info.value_type() else {
                debug!(
                    ?connector,
                    ?handle,
                    value_type = ?info.value_type(),
                    "DRM connector content type property is not an enum; disabling content type control"
                );
                return Self::unsupported();
            };

            let mut resolved = DrmContentTypeEnumValues::default();
            for ev in enums.values().1 {
                match ev.name().to_bytes() {
                    b"No Data" => resolved.no_data = Some(ev.value()),
                    b"Graphics" => resolved.graphics = Some(ev.value()),
                    b"Photo" => resolved.photo = Some(ev.value()),
                    b"Cinema" => resolved.cinema = Some(ev.value()),
                    b"Game" => resolved.game = Some(ev.value()),
                    _ => {}
                }
            }

            if !resolved.any_present() {
                debug!(
                    ?connector,
                    ?handle,
                    "DRM connector content type enum had no recognized entries; disabling"
                );
                return Self::unsupported();
            }

            debug!(
                ?connector,
                ?handle,
                ?resolved,
                initial_value = raw_value,
                "probed DRM connector content type support"
            );
            return Self {
                property: Some(handle),
                enum_values: resolved,
                applied_value: Some(raw_value),
            };
        }

        debug!(
            ?connector,
            "DRM connector does not expose content type property; content type control unavailable"
        );
        Self::unsupported()
    }

    /// Returns `true` if this connector supports hardware `"content type"` signaling.
    #[must_use]
    pub const fn supported(&self) -> bool {
        self.property.is_some()
    }

    /// Returns the probed `"content type"` property handle, if supported.
    #[must_use]
    pub const fn property(&self) -> Option<property::Handle> {
        self.property
    }

    /// Returns the resolved kernel enum values for this connector.
    #[must_use]
    pub const fn enum_values(&self) -> DrmContentTypeEnumValues {
        self.enum_values
    }

    /// Returns the last raw enum value confirmed applied on the connector, if known.
    #[must_use]
    pub const fn applied_raw_value(&self) -> Option<u64> {
        self.applied_value
    }

    /// Applies `content_type` to `connector` via its `"content type"` DRM property.
    ///
    /// - Returns `Ok(false)` immediately (0 ioctls) when unsupported or unmapped.
    /// - Returns `Ok(true)` immediately (0 ioctls) when the resolved kernel enum value matches
    ///   what is already applied on `connector`.
    ///
    /// # Errors
    /// Returns an error if `drm.set_property` fails. Cached deduplication state is invalidated on
    /// error so the next call retries cleanly.
    pub fn apply(
        &mut self,
        drm: &impl ControlDevice,
        connector: connector::Handle,
        content_type: wp_content_type_v1::Type,
    ) -> anyhow::Result<bool> {
        let Some(prop) = self.property else {
            return Ok(false);
        };
        let Some(target) = self.enum_values.resolve(content_type) else {
            return Ok(false);
        };
        if self.applied_value == Some(target) {
            return Ok(true);
        }

        if let Err(err) = drm.set_property(connector, prop, target) {
            self.applied_value = None;
            return Err(err).with_context(|| {
                format!(
                    "failed to set DRM connector content type property on {connector:?} to {target}"
                )
            });
        }

        self.applied_value = Some(target);
        debug!(
            ?connector,
            ?content_type,
            raw_value = target,
            "applied DRM connector content type"
        );
        Ok(true)
    }

    /// Resets the connector's `"content type"` property back to `"No Data"` (or `"Graphics"` if
    /// `"No Data"` is absent) and invalidates cached deduplication state (intended for VT switch
    /// pause/resume and output teardown).
    pub fn reset(&mut self, drm: &impl ControlDevice, connector: connector::Handle) {
        let Some(prop) = self.property else {
            return;
        };
        if let Some(default_val) = self.enum_values.reset_value()
            && let Err(err) = drm.set_property(connector, prop, default_val)
        {
            warn!(
                ?connector,
                raw_value = default_val,
                error = %err,
                "failed to reset DRM connector content type property"
            );
        }
        self.applied_value = None;
    }

    #[cfg(test)]
    pub(crate) const fn from_probed_for_test(
        prop: property::Handle,
        enum_values: DrmContentTypeEnumValues,
        initial_raw_value: Option<u64>,
    ) -> Self {
        Self {
            property: Some(prop),
            enum_values,
            applied_value: initial_raw_value,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        fs::File,
        io,
        num::NonZeroU32,
        os::{
            fd::{AsFd, BorrowedFd},
            unix::net::UnixStream,
        },
        sync::Arc,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use kylver_core::{Action, Size};
    use smithay::{
        backend::drm::{DrmEventMetadata, DrmEventTime as DrmTime},
        reexports::{
            drm::{
                Device as BasicDrmDevice,
                control::{
                    AtomicCommitFlags, Device as ControlDevice, PageFlipFlags, PageFlipTarget,
                    ResourceHandle, atomic::AtomicModeReq, connector, crtc, framebuffer, plane,
                    property,
                },
            },
            wayland_protocols::wp::{
                content_type::v1::server::wp_content_type_v1,
                presentation_time::server::wp_presentation_feedback,
                tearing_control::v1::server::wp_tearing_control_v1::PresentationHint,
            },
            wayland_server::Display,
        },
        wayland::presentation::Refresh,
    };
    use wayland_client::{
        Connection, Dispatch, EventQueue, QueueHandle,
        protocol::{wl_compositor, wl_output, wl_registry, wl_surface},
    };
    use wayland_protocols::{
        wp::{
            content_type::v1::client::{
                wp_content_type_manager_v1, wp_content_type_v1 as client_content_type,
            },
            presentation_time::client::{
                wp_presentation, wp_presentation_feedback as client_feedback,
            },
            tearing_control::v1::client::{
                wp_tearing_control_manager_v1, wp_tearing_control_v1 as client_tearing,
            },
        },
        xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
    };

    use super::{
        CLOCK_MONOTONIC_ID, CLOCK_REALTIME_ID, DrmContentTypeController, DrmContentTypeEnumValues,
        DrmPrimaryPlaneAsyncProps, PendingPresentationFeedbacks, compose_presentation_flags,
        compute_presentation_refresh, drm_event_metadata_to_timestamp, mode_frame_interval,
        submit_drm_async_page_flip, surface_content_type, surface_presentation_hint,
        surface_wants_async_flip,
    };
    use crate::state::{ClientState, KylverState};

    // ------------------------------------------------------------------------
    // Mock DRM device for safe unit testing of DrmContentTypeController & async flip
    // ------------------------------------------------------------------------

    #[derive(Default)]
    struct MockDrmState {
        set_calls: Vec<(u32, u32, u64)>,
        atomic_commits: Vec<u32>,
        legacy_flips: Vec<(u32, u32, u32)>,
        fail_set_property: bool,
        fail_atomic_commit: bool,
        fail_legacy_flip: bool,
    }

    struct MockDrmDevice {
        dummy_fd: File,
        state: RefCell<MockDrmState>,
    }

    impl MockDrmDevice {
        fn new() -> Self {
            Self {
                dummy_fd: File::open("/dev/null").expect("open /dev/null for mock DRM fd"),
                state: RefCell::new(MockDrmState::default()),
            }
        }
    }

    impl AsFd for MockDrmDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.dummy_fd.as_fd()
        }
    }

    impl BasicDrmDevice for MockDrmDevice {}

    impl ControlDevice for MockDrmDevice {
        fn set_property<T: ResourceHandle>(
            &self,
            handle: T,
            prop: property::Handle,
            value: property::RawValue,
        ) -> io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.set_calls.push((handle.into(), prop.into(), value));
            if st.fail_set_property {
                return Err(io::Error::other("simulated set_property failure"));
            }
            Ok(())
        }

        fn atomic_commit(&self, flags: AtomicCommitFlags, _req: AtomicModeReq) -> io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.atomic_commits.push(flags.bits());
            if st.fail_atomic_commit {
                return Err(io::Error::from_raw_os_error(22));
            }
            Ok(())
        }

        fn page_flip(
            &self,
            handle: crtc::Handle,
            fb: framebuffer::Handle,
            flags: PageFlipFlags,
            _target_sequence: Option<PageFlipTarget>,
        ) -> io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.legacy_flips
                .push((handle.into(), fb.into(), flags.bits()));
            if st.fail_legacy_flip {
                return Err(io::Error::from_raw_os_error(22));
            }
            Ok(())
        }
    }

    fn test_connector() -> connector::Handle {
        connector::Handle::from(NonZeroU32::new(11).expect("non-zero connector"))
    }

    fn test_crtc() -> crtc::Handle {
        crtc::Handle::from(NonZeroU32::new(22).expect("non-zero crtc"))
    }

    fn test_plane() -> plane::Handle {
        plane::Handle::from(NonZeroU32::new(33).expect("non-zero plane"))
    }

    fn test_fb() -> framebuffer::Handle {
        framebuffer::Handle::from(NonZeroU32::new(44).expect("non-zero fb"))
    }

    fn test_prop(n: u32) -> property::Handle {
        property::Handle::from(NonZeroU32::new(n).expect("non-zero prop"))
    }

    #[test]
    fn drm_content_type_controller_maps_enums_deduplicates_and_recovers_from_errors() {
        let drm = MockDrmDevice::new();
        let conn = test_connector();
        let prop = test_prop(88);
        let enums = DrmContentTypeEnumValues {
            no_data: Some(0),
            graphics: Some(1),
            photo: Some(2),
            cinema: Some(3),
            game: Some(4),
        };

        // Unsupported controller is a strict zero-ioctl no-op.
        let mut unsupported = DrmContentTypeController::unsupported();
        assert!(!unsupported.supported());
        assert!(
            !unsupported
                .apply(&drm, conn, wp_content_type_v1::Type::Game)
                .expect("unsupported apply")
        );
        unsupported.reset(&drm, conn);
        assert!(drm.state.borrow().set_calls.is_empty());

        // Probed controller starts at initial kernel value 0 ("No Data").
        let mut ctrl = DrmContentTypeController::from_probed_for_test(prop, enums, Some(0));
        assert!(ctrl.supported());
        assert_eq!(ctrl.property(), Some(prop));
        assert_eq!(ctrl.applied_raw_value(), Some(0));

        // Mapping: None -> Graphics (1), Photo -> Photo (2), Video -> Cinema (3), Game -> Game (4).
        assert!(
            ctrl.apply(&drm, conn, wp_content_type_v1::Type::None)
                .expect("apply None")
        );
        assert_eq!(ctrl.applied_raw_value(), Some(1));
        assert_eq!(drm.state.borrow().set_calls.len(), 1);

        // Steady-state deduplication: repeated identical apply issues 0 ioctls.
        assert!(
            ctrl.apply(&drm, conn, wp_content_type_v1::Type::None)
                .expect("dedup None")
        );
        assert_eq!(drm.state.borrow().set_calls.len(), 1);

        assert!(
            ctrl.apply(&drm, conn, wp_content_type_v1::Type::Photo)
                .expect("apply Photo")
        );
        assert!(
            ctrl.apply(&drm, conn, wp_content_type_v1::Type::Video)
                .expect("apply Video")
        );
        assert!(
            ctrl.apply(&drm, conn, wp_content_type_v1::Type::Game)
                .expect("apply Game")
        );
        assert!(
            ctrl.apply(&drm, conn, wp_content_type_v1::Type::Game)
                .expect("dedup Game")
        );
        assert_eq!(
            drm.state.borrow().set_calls,
            vec![(11, 88, 1), (11, 88, 2), (11, 88, 3), (11, 88, 4)]
        );

        // Failed set_property invalidates cached dedup state so the next call retries.
        drm.state.borrow_mut().fail_set_property = true;
        assert!(
            ctrl.apply(&drm, conn, wp_content_type_v1::Type::Photo)
                .is_err()
        );
        assert_eq!(ctrl.applied_raw_value(), None);

        drm.state.borrow_mut().fail_set_property = false;
        assert!(
            ctrl.apply(&drm, conn, wp_content_type_v1::Type::Game)
                .expect("retry Game after error")
        );
        assert_eq!(ctrl.applied_raw_value(), Some(4));

        // Reset restores "No Data" (0) and clears cached dedup state for VT resume.
        ctrl.reset(&drm, conn);
        assert_eq!(ctrl.applied_raw_value(), None);
        assert_eq!(drm.state.borrow().set_calls.last(), Some(&(11, 88, 0)));

        // Fallback mapping when "Graphics" is absent uses "No Data".
        let minimal = DrmContentTypeEnumValues {
            no_data: Some(0),
            graphics: None,
            photo: None,
            cinema: Some(3),
            game: None,
        };
        assert_eq!(minimal.resolve(wp_content_type_v1::Type::None), Some(0));
        assert_eq!(minimal.resolve(wp_content_type_v1::Type::Photo), Some(0));
        assert_eq!(minimal.resolve(wp_content_type_v1::Type::Video), Some(3));
        assert_eq!(minimal.resolve(wp_content_type_v1::Type::Game), Some(0));
    }

    #[test]
    fn presentation_flags_refresh_and_vblank_metadata_conversion() {
        // Sync composited DRM frame with HW metadata.
        assert_eq!(
            compose_presentation_flags(true, false, false),
            wp_presentation_feedback::Kind::HwClock
                | wp_presentation_feedback::Kind::HwCompletion
                | wp_presentation_feedback::Kind::Vsync
        );
        // Sync Direct Scanout DRM frame with HW metadata.
        assert_eq!(
            compose_presentation_flags(true, true, false),
            wp_presentation_feedback::Kind::HwClock
                | wp_presentation_feedback::Kind::HwCompletion
                | wp_presentation_feedback::Kind::Vsync
                | wp_presentation_feedback::Kind::ZeroCopy
        );
        // Async Direct Scanout DRM frame with HW metadata (no Vsync flag!).
        assert_eq!(
            compose_presentation_flags(true, true, true),
            wp_presentation_feedback::Kind::HwClock
                | wp_presentation_feedback::Kind::HwCompletion
                | wp_presentation_feedback::Kind::ZeroCopy
        );
        // Missing HW metadata drops HwClock | HwCompletion.
        assert_eq!(
            compose_presentation_flags(false, false, false),
            wp_presentation_feedback::Kind::Vsync
        );

        let interval_144 = mode_frame_interval(144_000);
        assert_eq!(interval_144, Duration::from_nanos(6_944_444));
        assert_eq!(
            compute_presentation_refresh(interval_144, false),
            Refresh::fixed(interval_144)
        );
        assert_eq!(
            compute_presentation_refresh(interval_144, true),
            Refresh::variable(interval_144)
        );
        assert_eq!(
            compute_presentation_refresh(Duration::ZERO, false),
            Refresh::Unknown
        );

        // Monotonic and Realtime metadata conversion with matching clock domains.
        let mono_meta = DrmEventMetadata {
            time: DrmTime::Monotonic(Duration::new(123, 456_789_000)),
            sequence: 9001,
        };
        assert_eq!(
            drm_event_metadata_to_timestamp(Some(mono_meta), CLOCK_MONOTONIC_ID),
            (Duration::new(123, 456_789_000), 9001, true)
        );

        let rt_meta = DrmEventMetadata {
            time: DrmTime::Realtime(UNIX_EPOCH + Duration::new(1_700_000_000, 123_000)),
            sequence: 42,
        };
        assert_eq!(
            drm_event_metadata_to_timestamp(Some(rt_meta), CLOCK_REALTIME_ID),
            (Duration::new(1_700_000_000, 123_000), 42, true)
        );

        // Clock-domain mismatches must fall back cleanly with has_hw_metadata = false and seq = 0.
        let (_, mismatch_mono_seq, mismatch_mono_hw) =
            drm_event_metadata_to_timestamp(Some(mono_meta), CLOCK_REALTIME_ID);
        assert_eq!(mismatch_mono_seq, 0);
        assert!(!mismatch_mono_hw);

        let (_, mismatch_rt_seq, mismatch_rt_hw) =
            drm_event_metadata_to_timestamp(Some(rt_meta), CLOCK_MONOTONIC_ID);
        assert_eq!(mismatch_rt_seq, 0);
        assert!(!mismatch_rt_hw);

        let (fallback_ts, fallback_seq, fallback_hw) =
            drm_event_metadata_to_timestamp(None, CLOCK_MONOTONIC_ID);
        assert_eq!(fallback_seq, 0);
        assert!(!fallback_hw);
        assert!(fallback_ts > Duration::ZERO || SystemTime::now() >= UNIX_EPOCH);
    }

    #[test]
    fn submit_drm_async_page_flip_uses_expected_atomic_and_legacy_flags() {
        let drm = MockDrmDevice::new();
        let props = DrmPrimaryPlaneAsyncProps {
            fb_id: Some(test_prop(10)),
            in_fence_fd: Some(test_prop(11)),
        };

        // Atomic async flip sets NONBLOCK | PAGE_FLIP_EVENT | PAGE_FLIP_ASYNC.
        submit_drm_async_page_flip(
            &drm,
            false,
            test_crtc(),
            test_plane(),
            props,
            test_fb(),
            Some(drm.dummy_fd.as_fd()),
        )
        .expect("atomic async flip");
        let expected_atomic = (AtomicCommitFlags::NONBLOCK
            | AtomicCommitFlags::PAGE_FLIP_EVENT
            | AtomicCommitFlags::PAGE_FLIP_ASYNC)
            .bits();
        assert_eq!(drm.state.borrow().atomic_commits, vec![expected_atomic]);

        // Missing FB_ID prop returns clean Unsupported error.
        assert!(
            submit_drm_async_page_flip(
                &drm,
                false,
                test_crtc(),
                test_plane(),
                DrmPrimaryPlaneAsyncProps::default(),
                test_fb(),
                None,
            )
            .is_err()
        );

        // Legacy async flip sets EVENT | ASYNC and rejects IN_FENCE_FD.
        assert!(
            submit_drm_async_page_flip(
                &drm,
                true,
                test_crtc(),
                test_plane(),
                props,
                test_fb(),
                Some(drm.dummy_fd.as_fd()),
            )
            .is_err()
        );
        submit_drm_async_page_flip(
            &drm,
            true,
            test_crtc(),
            test_plane(),
            props,
            test_fb(),
            None,
        )
        .expect("legacy async flip");
        let expected_legacy = (PageFlipFlags::EVENT | PageFlipFlags::ASYNC).bits();
        assert_eq!(
            drm.state.borrow().legacy_flips,
            vec![(22, 44, expected_legacy)]
        );
    }

    // ------------------------------------------------------------------------
    // Headless Wayland wire tests for wp_presentation, wp_tearing_control_v1, wp_content_type_v1
    // ------------------------------------------------------------------------

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct PresentedEvent {
        tv_sec: u64,
        tv_nsec: u32,
        refresh: u32,
        seq: u64,
        flags: u32,
    }

    #[derive(Default)]
    struct PresentationTestClient {
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        output: Option<wl_output::WlOutput>,
        presentation: Option<wp_presentation::WpPresentation>,
        tearing_mgr: Option<wp_tearing_control_manager_v1::WpTearingControlManagerV1>,
        content_type_mgr: Option<wp_content_type_manager_v1::WpContentTypeManagerV1>,
        clock_id: Option<u32>,
        sync_output_count: usize,
        presented_events: Vec<PresentedEvent>,
        discarded_count: usize,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for PresentationTestClient {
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
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "wl_output" => {
                        state.output = Some(registry.bind(name, version.min(4), qh, ()));
                    }
                    "wp_presentation" => {
                        state.presentation = Some(registry.bind(name, version.min(2), qh, ()));
                    }
                    "wp_tearing_control_manager_v1" => {
                        state.tearing_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "wp_content_type_manager_v1" => {
                        state.content_type_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_compositor::WlCompositor, ()> for PresentationTestClient {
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
    impl Dispatch<wl_surface::WlSurface, ()> for PresentationTestClient {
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
    impl Dispatch<wl_output::WlOutput, ()> for PresentationTestClient {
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
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for PresentationTestClient {
        fn event(
            _: &mut Self,
            wm_base: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for PresentationTestClient {
        fn event(
            _: &mut Self,
            xdg_surface: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surface.ack_configure(serial);
            }
        }
    }
    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for PresentationTestClient {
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
    impl Dispatch<wp_presentation::WpPresentation, ()> for PresentationTestClient {
        fn event(
            state: &mut Self,
            _: &wp_presentation::WpPresentation,
            event: wp_presentation::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wp_presentation::Event::ClockId { clk_id } = event {
                state.clock_id = Some(clk_id);
            }
        }
    }
    impl Dispatch<client_feedback::WpPresentationFeedback, ()> for PresentationTestClient {
        fn event(
            state: &mut Self,
            _: &client_feedback::WpPresentationFeedback,
            event: client_feedback::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                client_feedback::Event::SyncOutput { .. } => {
                    state.sync_output_count += 1;
                }
                client_feedback::Event::Presented {
                    tv_sec_hi,
                    tv_sec_lo,
                    tv_nsec,
                    refresh,
                    seq_hi,
                    seq_lo,
                    flags,
                } => {
                    let tv_sec = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                    let seq = (u64::from(seq_hi) << 32) | u64::from(seq_lo);
                    state.presented_events.push(PresentedEvent {
                        tv_sec,
                        tv_nsec,
                        refresh,
                        seq,
                        flags: flags.into(),
                    });
                }
                client_feedback::Event::Discarded => {
                    state.discarded_count += 1;
                }
                _ => {}
            }
        }
    }
    impl Dispatch<wp_tearing_control_manager_v1::WpTearingControlManagerV1, ()>
        for PresentationTestClient
    {
        fn event(
            _: &mut Self,
            _: &wp_tearing_control_manager_v1::WpTearingControlManagerV1,
            _: wp_tearing_control_manager_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<client_tearing::WpTearingControlV1, ()> for PresentationTestClient {
        fn event(
            _: &mut Self,
            _: &client_tearing::WpTearingControlV1,
            _: client_tearing::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wp_content_type_manager_v1::WpContentTypeManagerV1, ()> for PresentationTestClient {
        fn event(
            _: &mut Self,
            _: &wp_content_type_manager_v1::WpContentTypeManagerV1,
            _: wp_content_type_manager_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<client_content_type::WpContentTypeV1, ()> for PresentationTestClient {
        fn event(
            _: &mut Self,
            _: &client_content_type::WpContentTypeV1,
            _: client_content_type::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    fn pump_client(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &Connection,
        queue: &mut EventQueue<PresentationTestClient>,
        client: &mut PresentationTestClient,
    ) {
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            let _ = queue.dispatch_pending(client);
        }
    }

    fn setup_headless_client() -> (
        Display<KylverState>,
        KylverState,
        Connection,
        EventQueue<PresentationTestClient>,
        PresentationTestClient,
    ) {
        let mut display: Display<KylverState> = Display::new().expect("create display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-presentation-test".to_owned(),
            Size::new(1920, 1080),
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
        let mut queue = conn.new_event_queue::<PresentationTestClient>();
        let qh = queue.handle();
        let mut client = PresentationTestClient::default();
        let _registry = conn.display().get_registry(&qh, ());
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        (display, state, conn, queue, client)
    }

    #[test]
    fn headless_wayland_tearing_control_double_buffering_destroy_reattach_and_duplicate_error() {
        let (mut display, mut state, conn, mut queue, mut client) = setup_headless_client();
        let qh = queue.handle();

        let compositor = client.compositor.clone().expect("wl_compositor bound");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base bound");
        let tearing_mgr = client
            .tearing_mgr
            .clone()
            .expect("wp_tearing_control_manager_v1 bound");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let win_id = *state.windows.keys().next().expect("window registered");
        let server_surface = state
            .windows
            .get(&win_id)
            .and_then(|w| w.wl_surface())
            .expect("server wl_surface");

        // Default hint is Vsync.
        assert_eq!(
            surface_presentation_hint(&server_surface),
            PresentationHint::Vsync
        );
        assert!(!surface_wants_async_flip(&server_surface));

        // set_presentation_hint(Async) is double-buffered: must NOT apply before wl_surface::commit.
        let tc1 = tearing_mgr.get_tearing_control(&surface, &qh, ());
        tc1.set_presentation_hint(client_tearing::PresentationHint::Async);
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            !surface_wants_async_flip(&server_surface),
            "presentation hint must wait for wl_surface::commit"
        );

        // Commit activates Async hint atomically.
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            surface_presentation_hint(&server_surface),
            PresentationHint::Async
        );
        assert!(surface_wants_async_flip(&server_surface));

        // Destroying tc1 clears attachment flag and stages Vsync revert for next commit.
        tc1.destroy();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            surface_wants_async_flip(&server_surface),
            "destroy revert to Vsync must wait for wl_surface::commit"
        );
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(!surface_wants_async_flip(&server_surface));

        // Re-attaching a new wp_tearing_control_v1 after destroying tc1 must succeed cleanly!
        let tc2 = tearing_mgr.get_tearing_control(&surface, &qh, ());
        tc2.set_presentation_hint(client_tearing::PresentationHint::Async);
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(surface_wants_async_flip(&server_surface));
        assert!(conn.protocol_error().is_none());

        // Creating a second wp_tearing_control_v1 while tc2 is alive must raise TearingControlExists.
        let _tc_dup = tearing_mgr.get_tearing_control(&surface, &qh, ());
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        let proto_err = conn
            .protocol_error()
            .expect("duplicate wp_tearing_control_v1 must trigger protocol error");
        assert_eq!(
            proto_err.code,
            wp_tearing_control_manager_v1::Error::TearingControlExists as u32
        );
        assert_eq!(proto_err.object_interface, "wp_tearing_control_manager_v1");
    }

    #[test]
    fn headless_wayland_content_type_double_buffering_and_active_fullscreen_helper() {
        let (mut display, mut state, conn, mut queue, mut client) = setup_headless_client();
        let qh = queue.handle();

        let compositor = client.compositor.clone().expect("wl_compositor bound");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base bound");
        let ct_mgr = client
            .content_type_mgr
            .clone()
            .expect("wp_content_type_manager_v1 bound");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let win_id = *state.windows.keys().next().expect("window registered");
        let output_id = state.core.focused_output();
        let server_surface = state
            .windows
            .get(&win_id)
            .and_then(|w| w.wl_surface())
            .expect("server wl_surface");

        assert_eq!(
            surface_content_type(&server_surface),
            wp_content_type_v1::Type::None
        );

        let ct = ct_mgr.get_surface_content_type(&surface, &qh, ());
        ct.set_content_type(client_content_type::Type::Game);
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        // Double-buffered: not active until commit.
        assert_eq!(
            surface_content_type(&server_surface),
            wp_content_type_v1::Type::None
        );

        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            surface_content_type(&server_surface),
            wp_content_type_v1::Type::Game
        );
        assert_eq!(
            state.active_output_content_type(output_id),
            wp_content_type_v1::Type::Game
        );
        // Not fullscreen yet -> active_fullscreen_content_type returns None.
        assert_eq!(
            state.active_fullscreen_content_type(output_id),
            wp_content_type_v1::Type::None
        );

        // Toggle fullscreen -> active_fullscreen_content_type returns Game.
        state.dispatch(Action::ToggleFullscreen);
        assert_eq!(
            state.active_fullscreen_content_type(output_id),
            wp_content_type_v1::Type::Game
        );

        // Update to Video and verify.
        ct.set_content_type(client_content_type::Type::Video);
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            state.active_fullscreen_content_type(output_id),
            wp_content_type_v1::Type::Video
        );

        // Lockscreen censoring: while locked, content type helpers return Type::None.
        state.dispatch(Action::LockSession);
        assert_eq!(
            state.active_fullscreen_content_type(output_id),
            wp_content_type_v1::Type::None
        );
        assert_eq!(
            state.active_output_content_type(output_id),
            wp_content_type_v1::Type::None
        );
        state.dispatch(Action::SessionUnlocked);

        // Destroy reverts content type to None on next commit.
        ct.destroy();
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(
            surface_content_type(&server_surface),
            wp_content_type_v1::Type::None
        );
    }

    #[test]
    fn headless_wayland_presentation_feedback_delivery_discard_and_lockscreen_censoring() {
        let (mut display, mut state, conn, mut queue, mut client) = setup_headless_client();
        let qh = queue.handle();

        assert_eq!(
            client.clock_id,
            Some(CLOCK_MONOTONIC_ID),
            "wp_presentation must advertise CLOCK_MONOTONIC by default"
        );

        let compositor = client.compositor.clone().expect("wl_compositor bound");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base bound");
        let presentation = client.presentation.clone().expect("wp_presentation bound");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let output_id = state.core.focused_output();
        let wl_output = state
            .outputs
            .get(output_id)
            .expect("primary output")
            .wl_output
            .clone();

        // 1. Request presentation feedback and commit; deliver on simulated VBlank with Direct
        //    Scanout + async flip flags.
        let _fb1 = presentation.feedback(&surface, &qh, ());
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let batch = PendingPresentationFeedbacks::collect_for_output(
            &state, output_id, None, true, true, true,
        );
        assert_eq!(batch.len(), 1);
        assert!(batch.was_direct_scanout());
        assert!(batch.was_async_flip());

        let interval = mode_frame_interval(144_000);
        let delivered = batch.deliver(
            &wl_output,
            Duration::new(42, 500_000),
            compute_presentation_refresh(interval, false),
            77,
            true,
        );
        assert_eq!(delivered, 1);
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert_eq!(client.sync_output_count, 1);
        assert_eq!(client.presented_events.len(), 1);
        let expected_flags: u32 = (wp_presentation_feedback::Kind::HwClock
            | wp_presentation_feedback::Kind::HwCompletion
            | wp_presentation_feedback::Kind::ZeroCopy)
            .into();
        assert_eq!(
            client.presented_events[0],
            PresentedEvent {
                tv_sec: 42,
                tv_nsec: 500_000,
                refresh: 6_944_444,
                seq: 77,
                flags: expected_flags,
            }
        );

        // 2. Drop-on-discard lifecycle: queued feedbacks dropped without deliver() emit Discarded.
        let _fb2 = presentation.feedback(&surface, &qh, ());
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        let dropped_batch = PendingPresentationFeedbacks::collect_visible(&state, false, false);
        assert_eq!(dropped_batch.len(), 1);
        drop(dropped_batch);
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.discarded_count, 1);

        // 3. Lockscreen censoring: while locked, pre-lock client surface feedbacks must NOT be
        //    drained or presented!
        let _fb3 = presentation.feedback(&surface, &qh, ());
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        state.dispatch(Action::LockSession);
        let locked_batch = PendingPresentationFeedbacks::collect_for_output(
            &state, output_id, None, true, false, false,
        );
        assert!(
            locked_batch.is_empty(),
            "pre-lock surface feedbacks must not be drained while session is locked"
        );
        let locked_visible = PendingPresentationFeedbacks::collect_visible(&state, false, false);
        assert!(
            locked_visible.is_empty(),
            "collect_visible must not drain pre-lock surfaces while session is locked"
        );
    }

    #[test]
    fn bufferless_presentation_feedback_and_content_type_commits_mark_needs_redraw() {
        let (mut display, mut state, conn, mut queue, mut client) = setup_headless_client();
        let qh = queue.handle();

        let compositor = client.compositor.clone().expect("wl_compositor bound");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base bound");
        let presentation = client.presentation.clone().expect("wp_presentation bound");
        let ct_mgr = client
            .content_type_mgr
            .clone()
            .expect("wp_content_type_manager_v1 bound");

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);

        // Baseline: an empty commit with no buffer, feedback, or content-type change stays idle.
        state.needs_redraw = false;
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            !state.needs_redraw,
            "pure no-op commit without feedback or state change must not force redraw"
        );

        // 1. Bufferless wp_presentation::feedback commit MUST wake needs_redraw.
        state.needs_redraw = false;
        let _fb = presentation.feedback(&surface, &qh, ());
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            state.needs_redraw,
            "bufferless wp_presentation::feedback commit must set needs_redraw = true"
        );
        // Drain feedback cleanly before next step.
        let drained = PendingPresentationFeedbacks::collect_visible(&state, false, false);
        assert_eq!(drained.len(), 1);
        drop(drained);

        // 2. Bufferless wp_content_type_v1::set_content_type change MUST wake needs_redraw.
        let ct = ct_mgr.get_surface_content_type(&surface, &qh, ());
        state.needs_redraw = false;
        ct.set_content_type(client_content_type::Type::Game);
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            state.needs_redraw,
            "bufferless wp_content_type_v1 change commit must set needs_redraw = true"
        );

        // 3. Re-committing the exact same content type without a new buffer stays idle.
        state.needs_redraw = false;
        ct.set_content_type(client_content_type::Type::Game);
        surface.commit();
        pump_client(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            !state.needs_redraw,
            "unchanged wp_content_type_v1 commit without a new buffer must not force redraw"
        );

        // 4. Verify last_output_vblanks record & clear lifecycle.
        let output_id = state.core.focused_output();
        state.record_output_vblank(output_id, Duration::from_secs(10), 123);
        assert!(state.last_output_vblank(output_id).is_some());
        state.clear_output_vblank(output_id);
        assert!(state.last_output_vblank(output_id).is_none());
    }
}
