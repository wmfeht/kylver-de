//! Gaming & media presentation protocols (`wp_presentation_time`, `wp_tearing_control_v1`,
//! `wp_content_type_v1`), DRM asynchronous page-flip helpers, and safe KMS connector content-type
//! control.
//!
//! This module is 100% safe Rust (zero `unsafe`).

mod async_flip;
mod content_type;
mod tearing;
mod timing;
mod visibility;

pub use async_flip::{DrmAsyncFlipCaps, DrmPrimaryPlaneAsyncProps};
pub use content_type::{DrmContentTypeController, DrmContentTypeEnumValues, surface_content_type};
use tearing::DetachReason;
pub use tearing::{
    TearingControlCachedState, TearingControlState, surface_presentation_hint,
    surface_wants_async_flip,
};
pub use timing::{
    CLOCK_MONOTONIC_ID, CLOCK_REALTIME_ID, LastVBlankSample, compute_presentation_refresh,
    current_clock_duration, drm_event_metadata_to_timestamp, mode_frame_interval,
    probe_drm_presentation_clock_id,
};

use std::{io, os::fd::BorrowedFd, time::Duration};

use kylver_core::OutputId;
use smithay::{
    output::Output,
    reexports::{
        drm::control::{
            AtomicCommitFlags, Device as ControlDevice, PageFlipFlags, crtc, framebuffer, plane,
        },
        wayland_protocols::wp::{
            presentation_time::server::wp_presentation_feedback,
            tearing_control::v1::server::{
                wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
                wp_tearing_control_v1::{self, WpTearingControlV1},
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, WEnum, Weak,
            backend::ClientId, protocol::wl_surface::WlSurface,
        },
    },
    wayland::presentation::{PresentationFeedbackCallback, Refresh},
};

use crate::state::KylverState;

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
            batch.take_lock_surfaces(state, Some(output_id), pointer_on_output);
            return batch;
        }

        for win in state.core.windows_back_to_front_on_output(output_id) {
            if let Some(window) = state.windows.get(&win.id) {
                batch.take_window(window);
            }
        }
        batch.take_override_redirects(state, Some(output_id));
        batch.take_output_shell(state, output_id);
        if pointer_on_output {
            batch.take_pointer_surfaces(state);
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
            batch.take_lock_surfaces(state, None, true);
            return batch;
        }
        for (&win_id, window) in &state.windows {
            if state.is_window_visible(win_id) {
                batch.take_window(window);
            }
        }
        batch.take_override_redirects(state, None);
        batch.take_visible_shell(state);
        batch.take_pointer_surfaces(state);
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

// ============================================================================
// wp_tearing_control_v1
// ============================================================================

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
                tearing::attach(manager, id, &surface, data_init);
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
                tearing::set_hint(data, hint);
            }
            wp_tearing_control_v1::Request::Destroy => {
                tearing::detach(resource, data, DetachReason::DestroyRequest);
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
        tearing::detach(resource, data, DetachReason::ResourceDestroyed);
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

    let req = props.atomic_request(primary_plane, fb, in_fence_fd)?;
    drm.atomic_commit(
        AtomicCommitFlags::NONBLOCK
            | AtomicCommitFlags::PAGE_FLIP_EVENT
            | AtomicCommitFlags::PAGE_FLIP_ASYNC,
        req,
    )
}

#[cfg(test)]
mod tests {
    mod drm;
    mod wayland;

    use smithay::reexports::drm::{
        Device as BasicDrmDevice,
        control::{
            AtomicCommitFlags, Device as ControlDevice, PageFlipFlags, PageFlipTarget,
            ResourceHandle, atomic::AtomicModeReq, crtc, framebuffer, property,
        },
    };
    use std::{
        cell::RefCell,
        fs::File,
        io,
        os::fd::{AsFd, BorrowedFd},
    };
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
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

    impl PresentationTestClient {
        fn window_globals(&self) -> (wl_compositor::WlCompositor, xdg_wm_base::XdgWmBase) {
            let compositor = self.compositor.clone().expect("wl_compositor bound");
            let wm_base = self.wm_base.clone().expect("xdg_wm_base bound");
            (compositor, wm_base)
        }

        fn presentation(&self) -> wp_presentation::WpPresentation {
            self.presentation.clone().expect("wp_presentation bound")
        }

        fn content_type_manager(&self) -> wp_content_type_manager_v1::WpContentTypeManagerV1 {
            self.content_type_mgr
                .clone()
                .expect("wp_content_type_manager_v1 bound")
        }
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

    wayland_client::delegate_noop!(PresentationTestClient: ignore wl_compositor::WlCompositor);
    wayland_client::delegate_noop!(PresentationTestClient: ignore wl_surface::WlSurface);
    wayland_client::delegate_noop!(PresentationTestClient: ignore wl_output::WlOutput);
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
    wayland_client::delegate_noop!(PresentationTestClient: ignore xdg_toplevel::XdgToplevel);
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
    wayland_client::delegate_noop!(PresentationTestClient: ignore wp_tearing_control_manager_v1::WpTearingControlManagerV1);
    wayland_client::delegate_noop!(PresentationTestClient: ignore client_tearing::WpTearingControlV1);
    wayland_client::delegate_noop!(PresentationTestClient: ignore wp_content_type_manager_v1::WpContentTypeManagerV1);
    wayland_client::delegate_noop!(PresentationTestClient: ignore client_content_type::WpContentTypeV1);
}
