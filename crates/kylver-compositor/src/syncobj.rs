//! Explicit synchronization (`wp_linux_drm_syncobj_manager_v1`) and Vulkan-driven
//! `zwp_linux_dmabuf_v1` format/feedback helpers.
//!
//! This module is 100% safe Rust (zero `unsafe`) and bridges Smithay's
//! [`smithay::wayland::drm_syncobj`] and [`smithay::wayland::dmabuf`] protocol implementations
//! with `kylver-gpu`'s Vulkan device capabilities ([`DrmFormatModifier`],
//! [`ScanoutFormatModifier`], and `VulkanHostContext::supports_explicit_sync()`).

use std::{
    collections::HashSet,
    fmt, io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::Path,
    sync::{Arc, Mutex},
};

use kylver_gpu::{DrmFormatModifier, ScanoutFormatModifier};
use smithay::{
    backend::{
        allocator::{Format, Fourcc, Modifier},
        drm::DrmDeviceFd,
    },
    reexports::{
        calloop::{
            self, EventSource, Interest, Mode, Poll, PostAction, Readiness, Token, TokenFactory,
            generic::Generic,
        },
        drm::control::{Device as ControlDevice, syncobj},
        rustix::{
            event::{PollFd, PollFlags, Timespec, poll as rustix_poll},
            fs::{Mode as FsMode, OFlags, open as rustix_open},
        },
        wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::DeviceFd,
    wayland::{
        compositor::with_states,
        dmabuf::{DmabufFeedback, DmabufFeedbackBuilder},
        drm_syncobj::{DrmSyncPoint, DrmSyncobjCachedState, supports_syncobj_eventfd},
    },
};
use tracing::warn;

/// Outcome of attempting to advertise `wp_linux_drm_syncobj_manager_v1` on a Wayland display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncobjInitStatus {
    /// `wp_linux_drm_syncobj_manager_v1` was advertised to Wayland clients.
    Advertised,
    /// Skipped because the active Vulkan device does not support explicit sync
    /// (`VK_KHR_external_semaphore_fd` + `VK_KHR_external_fence_fd`), e.g. on `llvmpipe`.
    SkippedUnsupportedVulkan,
    /// Skipped because no DRM render/primary node FD was provided (e.g. headless mode).
    SkippedNoDrmNode,
    /// Skipped because the DRM node does not support kernel `DRM_IOCTL_SYNCOBJ_EVENTFD`.
    SkippedUnsupportedKernelEventfd,
    /// `wp_linux_drm_syncobj_manager_v1` was already advertised; existing global kept intact.
    AlreadyAdvertised,
}

impl SyncobjInitStatus {
    /// Returns `true` if `wp_linux_drm_syncobj_manager_v1` is active on the display (either newly
    /// advertised or already advertised).
    #[must_use]
    pub const fn is_advertised(self) -> bool {
        matches!(self, Self::Advertised | Self::AlreadyAdvertised)
    }
}

/// Safely opens a Linux DRM primary or render node (for example `/dev/dri/renderD128`) as a
/// [`DrmDeviceFd`] suitable for [`crate::state::KylverState::init_drm_syncobj`].
///
/// # Errors
/// Returns an [`io::Error`] if `path` cannot be opened read-write with `O_CLOEXEC | O_NONBLOCK`.
pub fn open_drm_device_fd(path: &Path) -> io::Result<DrmDeviceFd> {
    let fd = rustix_open(
        path,
        OFlags::RDWR | OFlags::CLOEXEC | OFlags::NONBLOCK,
        FsMode::empty(),
    )
    .map_err(io::Error::from)?;
    Ok(DrmDeviceFd::new(DeviceFd::from(fd)))
}

/// Checks whether a candidate DRM node FD and Vulkan explicit-sync capability flag allow
/// advertising `wp_linux_drm_syncobj_manager_v1`.
#[must_use]
pub fn evaluate_syncobj_readiness(
    drm_node_fd: Option<&DrmDeviceFd>,
    supports_explicit_sync: bool,
    already_advertised: bool,
) -> SyncobjInitStatus {
    if already_advertised {
        return SyncobjInitStatus::AlreadyAdvertised;
    }
    if !supports_explicit_sync {
        return SyncobjInitStatus::SkippedUnsupportedVulkan;
    }
    let Some(fd) = drm_node_fd else {
        return SyncobjInitStatus::SkippedNoDrmNode;
    };
    if !supports_syncobj_eventfd(fd) {
        return SyncobjInitStatus::SkippedUnsupportedKernelEventfd;
    }
    SyncobjInitStatus::Advertised
}

/// Pure representation of a timeline point `(timeline_id, point)` used to validate
/// `linux-drm-syncobj-v1` commit invariants without requiring a kernel DRM device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SyncTimelinePoint {
    /// Identity of the `wp_linux_drm_syncobj_timeline_v1` object.
    pub timeline_id: u64,
    /// 64-bit timeline counter value (`(point_hi << 32) | point_lo`).
    pub point: u64,
}

impl SyncTimelinePoint {
    /// Constructs a [`SyncTimelinePoint`] from a timeline object identifier and split 32-bit
    /// Wayland wire coordinates `(point_hi, point_lo)`.
    #[must_use]
    pub const fn from_wire(timeline_id: u64, point_hi: u32, point_lo: u32) -> Self {
        Self {
            timeline_id,
            point: ((point_hi as u64) << 32) | (point_lo as u64),
        }
    }
}

/// Protocol validation errors defined by `wp_linux_drm_syncobj_surface_v1::Error` on
/// `wl_surface::commit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncobjCommitError {
    /// Acquire or release point was set on a commit without attaching a new `wl_buffer`.
    NoBuffer,
    /// Release point was set without a matching acquire point.
    NoAcquirePoint,
    /// Acquire point was set without a matching release point.
    NoReleasePoint,
    /// Acquire and release points reference the same timeline with `release.point <= acquire.point`.
    ConflictingPoints,
    /// Explicit sync points were attached to a non-DMA-BUF buffer (e.g. `wl_shm`).
    UnsupportedBuffer,
}

impl fmt::Display for SyncobjCommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBuffer => f.write_str("sync points set on commit without an attached buffer"),
            Self::NoAcquirePoint => f.write_str("release point set without an acquire point"),
            Self::NoReleasePoint => f.write_str("acquire point set without a release point"),
            Self::ConflictingPoints => {
                f.write_str("release timeline point must be strictly greater than acquire point")
            }
            Self::UnsupportedBuffer => {
                f.write_str("explicit sync points require a linux-dmabuf buffer")
            }
        }
    }
}

impl std::error::Error for SyncobjCommitError {}

/// Validates `wp_linux_drm_syncobj_surface_v1` commit invariants per the `linux-drm-syncobj-v1`
/// Wayland protocol specification.
///
/// # Errors
/// Returns a [`SyncobjCommitError`] matching the exact `wp_linux_drm_syncobj_surface_v1::Error`
/// code when any protocol invariant is violated.
pub const fn validate_syncobj_commit(
    has_new_buffer: bool,
    is_dmabuf_buffer: bool,
    acquire: Option<SyncTimelinePoint>,
    release: Option<SyncTimelinePoint>,
) -> Result<(), SyncobjCommitError> {
    match (acquire, release) {
        (None, None) => Ok(()),
        (Some(_), _) | (_, Some(_)) if !has_new_buffer => Err(SyncobjCommitError::NoBuffer),
        (Some(_), None) => Err(SyncobjCommitError::NoReleasePoint),
        (None, Some(_)) => Err(SyncobjCommitError::NoAcquirePoint),
        (Some(acq), Some(rel)) => {
            if acq.timeline_id == rel.timeline_id && rel.point <= acq.point {
                Err(SyncobjCommitError::ConflictingPoints)
            } else if !is_dmabuf_buffer {
                Err(SyncobjCommitError::UnsupportedBuffer)
            } else {
                Ok(())
            }
        }
    }
}

/// Committed explicit synchronization timeline points for a `wl_surface`.
#[derive(Debug, Default, Clone)]
pub struct SurfaceSyncPoints {
    /// Client acquire timeline point signaled when the committed buffer is ready for GPU sampling
    /// or direct scanout.
    pub acquire_point: Option<DrmSyncPoint>,
    /// Compositor release timeline point to signal once the GPU/KMS is finished reading the
    /// committed buffer.
    pub release_point: Option<DrmSyncPoint>,
}

/// Result of bridging a compositor release `SYNC_FD` back into a client's release timeline point.
#[derive(Debug)]
pub enum ReleaseSyncOutcome {
    /// The surface commit used implicit sync (no release timeline point was attached).
    NoReleasePoint,
    /// The release `SYNC_FD` was already signaled, so the client's release timeline point was
    /// signaled immediately without blocking.
    SignaledImmediately,
    /// The release `SYNC_FD` is still in flight on the GPU; poll or register the returned
    /// [`PendingReleaseSync`] on a `calloop` event loop to signal the client's release timeline
    /// point asynchronously when the fence completes.
    Pending(PendingReleaseSync),
}

impl SurfaceSyncPoints {
    /// Returns `true` if both explicit acquire and release sync points are present.
    #[must_use]
    pub const fn is_explicit(&self) -> bool {
        self.acquire_point.is_some() && self.release_point.is_some()
    }

    /// Returns `true` if neither acquire nor release sync point is attached (implicit sync).
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.acquire_point.is_none() && self.release_point.is_none()
    }

    /// Exports the committed acquire timeline point as a binary Linux `SYNC_FD` suitable for
    /// `kylver_gpu::ExplicitSyncPool::import_acquire_sync_fd` or DRM KMS `IN_FENCE_FD`.
    ///
    /// Returns `Ok(None)` when the surface uses implicit synchronization.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if the underlying DRM syncobj timeline export ioctl fails.
    pub fn export_acquire_sync_file(&self) -> io::Result<Option<OwnedFd>> {
        match self.acquire_point.as_ref() {
            Some(point) => point.export_sync_file().map(Some),
            None => Ok(None),
        }
    }

    /// Signals the committed release timeline point immediately on the DRM device (used after
    /// `ExplicitSyncPool::reclaim_completed()` confirms the GPU submission finished, or when
    /// releasing an unrendered buffer).
    ///
    /// Returns `Ok(true)` if a release point was signaled, or `Ok(false)` for implicit sync.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if signaling the DRM syncobj timeline point fails.
    pub fn signal_release(&self) -> io::Result<bool> {
        match self.release_point.as_ref() {
            Some(point) => {
                point.signal()?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Bridges a compositor release `SYNC_FD` into the client's committed release timeline point
    /// without blocking.
    ///
    /// If `sync_fd` is already signaled, the client's release point is signaled immediately.
    /// Otherwise a [`PendingReleaseSync`] is returned so the backend can either register it on
    /// `calloop` or poll it non-blockingly via [`PendingReleaseSyncQueue`].
    ///
    /// # Errors
    /// Returns an [`io::Error`] if polling `sync_fd` or signaling the release timeline point fails.
    pub fn import_release_sync_file(&self, sync_fd: OwnedFd) -> io::Result<ReleaseSyncOutcome> {
        let Some(release_point) = self.release_point.clone() else {
            return Ok(ReleaseSyncOutcome::NoReleasePoint);
        };

        if poll_fd_ready(sync_fd.as_fd(), Some(0))? {
            release_point.signal()?;
            return Ok(ReleaseSyncOutcome::SignaledImmediately);
        }

        Ok(ReleaseSyncOutcome::Pending(PendingReleaseSync::new(
            release_point,
            sync_fd,
        )))
    }
}

/// Non-blocking watcher that signals a client's [`DrmSyncPoint`] release timeline point as soon as
/// an in-flight compositor `SYNC_FD` becomes readable (`POLLIN`).
///
/// Implements [`calloop::EventSource`] for zero-latency event-driven signaling, and also exposes
/// [`Self::poll_and_signal`] for frame-start polling in non-calloop backends.
#[derive(Debug)]
pub struct PendingReleaseSync {
    release_point: DrmSyncPoint,
    sync_fd: Arc<OwnedFd>,
    source: Generic<Arc<OwnedFd>>,
    signaled: bool,
}

impl PendingReleaseSync {
    /// Creates a new [`PendingReleaseSync`] watching `sync_fd` for `release_point`.
    #[must_use]
    pub fn new(release_point: DrmSyncPoint, sync_fd: OwnedFd) -> Self {
        let sync_fd = Arc::new(sync_fd);
        Self {
            release_point,
            source: Generic::new(Arc::clone(&sync_fd), Interest::READ, Mode::Level),
            sync_fd,
            signaled: false,
        }
    }

    /// Returns `true` once `release_point` has been signaled.
    #[must_use]
    pub const fn is_signaled(&self) -> bool {
        self.signaled
    }

    /// Performs a non-blocking poll on the underlying `SYNC_FD`, signaling `release_point` if the
    /// GPU fence has completed.
    ///
    /// Returns `Ok(true)` if `release_point` is now signaled (either previously or on this call),
    /// or `Ok(false)` if the fence is still pending.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if `poll(2)` or `DrmSyncPoint::signal()` fails.
    pub fn poll_and_signal(&mut self) -> io::Result<bool> {
        if self.signaled {
            return Ok(true);
        }
        if poll_fd_ready(self.sync_fd.as_fd(), Some(0))? {
            self.release_point.signal()?;
            self.signaled = true;
            return Ok(true);
        }
        Ok(false)
    }

    /// Waits up to `timeout_ms` milliseconds for the `SYNC_FD` to become ready and signals
    /// `release_point` if it completes within the timeout.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if `poll(2)` or `DrmSyncPoint::signal()` fails.
    pub fn wait_and_signal(&mut self, timeout_ms: u32) -> io::Result<bool> {
        if self.signaled {
            return Ok(true);
        }
        if poll_fd_ready(self.sync_fd.as_fd(), Some(timeout_ms))? {
            self.release_point.signal()?;
            self.signaled = true;
            return Ok(true);
        }
        Ok(false)
    }

    /// Immediately signals `release_point` regardless of `SYNC_FD` readiness (for teardown or
    /// `GPU_LOST` recovery so waiting clients never deadlock).
    ///
    /// # Errors
    /// Returns an [`io::Error`] if `DrmSyncPoint::signal()` fails.
    pub fn signal_now(&mut self) -> io::Result<()> {
        if !self.signaled {
            self.release_point.signal()?;
            self.signaled = true;
        }
        Ok(())
    }
}

impl EventSource for PendingReleaseSync {
    type Event = ();
    type Metadata = ();
    type Ret = io::Result<()>;
    type Error = io::Error;

    fn process_events<C>(
        &mut self,
        readiness: Readiness,
        token: Token,
        mut callback: C,
    ) -> Result<PostAction, Self::Error>
    where
        C: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        self.source
            .process_events(readiness, token, |_, _| Ok(PostAction::Remove))?;
        self.signal_now()?;
        callback((), &mut ())?;
        Ok(PostAction::Remove)
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.source.register(poll, token_factory)?;
        Ok(())
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        self.source.reregister(poll, token_factory)?;
        Ok(())
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.source.unregister(poll)?;
        Ok(())
    }
}

/// Non-blocking queue of in-flight [`PendingReleaseSync`] watchers polled at frame start.
#[derive(Debug, Default)]
pub struct PendingReleaseSyncQueue {
    pending: Vec<PendingReleaseSync>,
}

impl PendingReleaseSyncQueue {
    /// Creates an empty [`PendingReleaseSyncQueue`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    /// Enqueues a [`PendingReleaseSync`] watcher.
    pub fn push(&mut self, pending: PendingReleaseSync) {
        if !pending.is_signaled() {
            self.pending.push(pending);
        }
    }

    /// Non-blockingly polls all queued watchers, signaling any completed release timeline points
    /// and removing them from the queue. Returns the number of release points retired.
    pub fn poll_completed(&mut self) -> usize {
        let mut retired = 0_usize;
        let mut idx = 0_usize;
        while idx < self.pending.len() {
            match self.pending[idx].poll_and_signal() {
                Ok(true) => {
                    let _ = self.pending.swap_remove(idx);
                    retired += 1;
                }
                Ok(false) => {
                    idx += 1;
                }
                Err(err) => {
                    warn!(error = %err, "failed to poll/signal pending explicit-sync release fence");
                    let _ = self.pending.swap_remove(idx);
                }
            }
        }
        retired
    }

    /// Immediately signals all remaining release points and clears the queue (used on compositor
    /// shutdown or `GPU_LOST` recovery).
    pub fn signal_all_and_clear(&mut self) {
        for mut item in self.pending.drain(..) {
            if let Err(err) = item.signal_now() {
                warn!(error = %err, "failed to force-signal explicit-sync release point");
            }
        }
    }

    /// Returns the number of in-flight release fences awaiting GPU completion.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Returns `true` if no release fences are pending.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// Exports a timeline syncobj point `(timeline, point)` on `device` into a binary Linux `SYNC_FD`
/// via safe `drm::control::Device` ioctls (`DRM_IOCTL_SYNCOBJ_TRANSFER` +
/// `DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD`), always cleaning up the temporary binary syncobj handle.
///
/// # Errors
/// Returns an [`io::Error`] if creating the temporary syncobj, transferring the timeline point, or
/// exporting the sync file FD fails.
pub fn export_syncobj_timeline_to_sync_file(
    device: &DrmDeviceFd,
    timeline: syncobj::Handle,
    point: u64,
) -> io::Result<OwnedFd> {
    let temp = device.create_syncobj(false)?;
    let transfer_res = device.syncobj_timeline_transfer(timeline, temp, point, 0);
    let export_res = match transfer_res {
        Ok(()) => device.syncobj_to_fd(temp, true),
        Err(err) => Err(err),
    };
    let _ = device.destroy_syncobj(temp);
    export_res
}

/// Imports a binary Linux `SYNC_FD` into a client's DRM syncobj timeline at `(timeline, point)`
/// via safe `drm::control::Device` ioctls (`DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE` +
/// `DRM_IOCTL_SYNCOBJ_TRANSFER`), always cleaning up the temporary binary syncobj handle.
///
/// # Errors
/// Returns an [`io::Error`] if importing `sync_fd` or transferring it into the destination timeline
/// point fails.
pub fn import_sync_file_to_syncobj_timeline(
    device: &DrmDeviceFd,
    timeline: syncobj::Handle,
    point: u64,
    sync_fd: BorrowedFd<'_>,
) -> io::Result<()> {
    let temp = device.fd_to_syncobj(sync_fd, true)?;
    let transfer_res = device.syncobj_timeline_transfer(temp, timeline, 0, point);
    let _ = device.destroy_syncobj(temp);
    transfer_res
}

/// Snapshots the committed [`DrmSyncobjCachedState`] of `surface` into per-surface user data so
/// Stage B renderers can inspect [`SurfaceSyncPoints`] even after Smithay's
/// `on_commit_buffer_handler` runs.
///
/// When `take_from_cached` is `true` (used when `on_commit_buffer_handler` is disabled), the points
/// are moved out of the committed [`DrmSyncobjCachedState`] so they never bleed into subsequent
/// implicit commits.
pub fn snapshot_surface_sync_points(
    surface: &WlSurface,
    take_from_cached: bool,
) -> SurfaceSyncPoints {
    with_states(surface, |states| {
        let points = {
            let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
            let current = cached.current();
            if take_from_cached {
                SurfaceSyncPoints {
                    acquire_point: current.acquire_point.take(),
                    release_point: current.release_point.take(),
                }
            } else {
                SurfaceSyncPoints {
                    acquire_point: current.acquire_point.clone(),
                    release_point: current.release_point.clone(),
                }
            }
        };

        states
            .data_map
            .insert_if_missing_threadsafe(|| Mutex::new(SurfaceSyncPoints::default()));
        if let Some(slot) = states.data_map.get::<Mutex<SurfaceSyncPoints>>() {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = points.clone();
        }
        points
    })
}

/// Clears any snapshotted explicit sync points stored on `surface` (for example when a client
/// attaches a `NULL` buffer).
pub fn clear_surface_sync_points(surface: &WlSurface) {
    with_states(surface, |states| {
        {
            let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
            let current = cached.current();
            current.acquire_point = None;
            current.release_point = None;
        }
        if let Some(slot) = states.data_map.get::<Mutex<SurfaceSyncPoints>>() {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = SurfaceSyncPoints::default();
        }
    });
}

/// Returns the committed [`SurfaceSyncPoints`] for `surface`, or an empty [`SurfaceSyncPoints`]
/// when the surface uses implicit synchronization or `wp_linux_drm_syncobj_manager_v1` is not
/// advertised.
#[must_use]
pub fn surface_sync_points(surface: &WlSurface) -> SurfaceSyncPoints {
    with_states(surface, |states| {
        {
            let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
            let current = cached.current();
            if current.acquire_point.is_some() || current.release_point.is_some() {
                return SurfaceSyncPoints {
                    acquire_point: current.acquire_point.clone(),
                    release_point: current.release_point.clone(),
                };
            }
        }
        if let Some(slot) = states.data_map.get::<Mutex<SurfaceSyncPoints>>() {
            return slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
        }
        SurfaceSyncPoints::default()
    })
}

/// Takes and clears the committed [`SurfaceSyncPoints`] from `surface`, transferring ownership of
/// the acquire and release timeline points to the caller.
#[must_use]
pub fn take_surface_sync_points(surface: &WlSurface) -> SurfaceSyncPoints {
    with_states(surface, |states| {
        let from_cached = {
            let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
            let current = cached.current();
            SurfaceSyncPoints {
                acquire_point: current.acquire_point.take(),
                release_point: current.release_point.take(),
            }
        };
        let from_snapshot = states
            .data_map
            .get::<Mutex<SurfaceSyncPoints>>()
            .map(|slot| {
                let mut guard = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                std::mem::take(&mut *guard)
            })
            .unwrap_or_default();

        if !from_cached.is_empty() {
            from_cached
        } else {
            from_snapshot
        }
    })
}

/// Converts Vulkan-probed [`DrmFormatModifier`] entries (`VulkanHostContext::drm_format_modifiers`)
/// into deduplicated Smithay [`Format`] pairs suitable for `zwp_linux_dmabuf_v1` advertisement.
///
/// Only entries with `sampleable == true` and a valid DRM [`Fourcc`] are included, preserving
/// first-seen order.
#[must_use]
pub fn vulkan_dmabuf_formats(modifiers: &[DrmFormatModifier]) -> Vec<Format> {
    let mut seen = HashSet::with_capacity(modifiers.len());
    let mut formats = Vec::with_capacity(modifiers.len());

    for entry in modifiers {
        if !entry.sampleable {
            continue;
        }
        let Ok(code) = Fourcc::try_from(entry.fourcc) else {
            continue;
        };
        let format = Format {
            code,
            modifier: Modifier::from(entry.modifier),
        };
        if seen.insert(format) {
            formats.push(format);
        }
    }

    formats
}

/// Filters KMS primary-plane [`ScanoutFormatModifier`] pairs to those that are also present in
/// `sampleable_formats`, deduplicated in first-seen order.
///
/// Intersecting with Vulkan sampleable formats guarantees every scanout-tranche buffer can also
/// fall back to Vulkan GPU compositing in a single frame whenever a shell overlay appears.
#[must_use]
pub fn vulkan_scanout_tranche_formats(
    scanout_formats: &[ScanoutFormatModifier],
    sampleable_formats: &[Format],
) -> Vec<Format> {
    let allowed: HashSet<Format> = sampleable_formats.iter().copied().collect();
    let mut seen = HashSet::with_capacity(scanout_formats.len());
    let mut result = Vec::with_capacity(scanout_formats.len());

    for entry in scanout_formats {
        let Ok(code) = Fourcc::try_from(entry.fourcc) else {
            continue;
        };
        let format = Format {
            code,
            modifier: Modifier::from(entry.modifier),
        };
        if allowed.contains(&format) && seen.insert(format) {
            result.push(format);
        }
    }

    result
}

/// Builds the Smithay [`Format`] list and optional v4 [`DmabufFeedback`] from Vulkan-probed format
/// modifiers, optional KMS primary-plane scanout formats, and optional DRM render/primary node
/// `dev_t` (`rdev`).
///
/// When both `main_device_rdev` and non-empty `scanout_formats` (intersected with Vulkan sampleable
/// formats) are supplied, the returned [`DmabufFeedback`] includes a highest-priority
/// [`TrancheFlags::Scanout`] tranche followed by the default Vulkan sampleable tranche.
#[must_use]
pub fn build_vulkan_dmabuf_feedback(
    modifiers: &[DrmFormatModifier],
    scanout_formats: Option<&[ScanoutFormatModifier]>,
    main_device_rdev: Option<u64>,
) -> (Vec<Format>, Option<DmabufFeedback>) {
    let formats = vulkan_dmabuf_formats(modifiers);
    if formats.is_empty() {
        return (formats, None);
    }

    let feedback = main_device_rdev.and_then(|rdev| {
        let mut builder = DmabufFeedbackBuilder::new(rdev, formats.iter().copied());
        if let Some(scanout) = scanout_formats {
            let scanout_tranche = vulkan_scanout_tranche_formats(scanout, &formats);
            if !scanout_tranche.is_empty() {
                builder = builder.add_preference_tranche(
                    rdev,
                    Some(TrancheFlags::Scanout),
                    scanout_tranche,
                );
            }
        }
        match builder.build() {
            Ok(fb) => Some(fb),
            Err(err) => {
                warn!(error = %err, "failed to build Vulkan zwp_linux_dmabuf_v1 feedback table");
                None
            }
        }
    });

    (formats, feedback)
}

/// Polls a file descriptor for readability (`POLLIN` / error / hangup) with an optional millisecond
/// timeout (`Some(0)` for non-blocking, `None` for infinite).
fn poll_fd_ready(fd: BorrowedFd<'_>, timeout_ms: Option<u32>) -> io::Result<bool> {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let ts = timeout_ms.map(|ms| Timespec {
        tv_sec: i64::from(ms / 1_000),
        tv_nsec: i64::from(ms % 1_000) * 1_000_000,
    });
    let ready = rustix_poll(&mut fds, ts.as_ref()).map_err(io::Error::from)?;
    if ready == 0 {
        return Ok(false);
    }
    let revents = fds[0].revents();
    Ok(revents.intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncobj_commit_validation_enforces_all_protocol_rules() {
        let acq = SyncTimelinePoint::from_wire(1, 0, 5);
        let rel_ok = SyncTimelinePoint::from_wire(1, 0, 6);
        let rel_same = SyncTimelinePoint::from_wire(1, 0, 5);
        let rel_earlier = SyncTimelinePoint::from_wire(1, 0, 4);
        let rel_other_timeline = SyncTimelinePoint::from_wire(2, 0, 1);

        // Implicit sync (neither point set) is valid with or without a buffer.
        assert_eq!(validate_syncobj_commit(false, false, None, None), Ok(()));
        assert_eq!(validate_syncobj_commit(true, false, None, None), Ok(()));

        // Any sync point without a new buffer raises NoBuffer.
        assert_eq!(
            validate_syncobj_commit(false, true, Some(acq), Some(rel_ok)),
            Err(SyncobjCommitError::NoBuffer)
        );
        assert_eq!(
            validate_syncobj_commit(false, true, Some(acq), None),
            Err(SyncobjCommitError::NoBuffer)
        );
        assert_eq!(
            validate_syncobj_commit(false, true, None, Some(rel_ok)),
            Err(SyncobjCommitError::NoBuffer)
        );

        // Missing counterpart point raises NoReleasePoint / NoAcquirePoint.
        assert_eq!(
            validate_syncobj_commit(true, true, Some(acq), None),
            Err(SyncobjCommitError::NoReleasePoint)
        );
        assert_eq!(
            validate_syncobj_commit(true, true, None, Some(rel_ok)),
            Err(SyncobjCommitError::NoAcquirePoint)
        );

        // Same timeline requires release > acquire strictly.
        assert_eq!(
            validate_syncobj_commit(true, true, Some(acq), Some(rel_same)),
            Err(SyncobjCommitError::ConflictingPoints)
        );
        assert_eq!(
            validate_syncobj_commit(true, true, Some(acq), Some(rel_earlier)),
            Err(SyncobjCommitError::ConflictingPoints)
        );

        // Non-dmabuf buffer with sync points raises UnsupportedBuffer.
        assert_eq!(
            validate_syncobj_commit(true, false, Some(acq), Some(rel_ok)),
            Err(SyncobjCommitError::UnsupportedBuffer)
        );

        // Valid same-timeline (release > acquire) and distinct-timeline commits succeed.
        assert_eq!(
            validate_syncobj_commit(true, true, Some(acq), Some(rel_ok)),
            Ok(())
        );
        assert_eq!(
            validate_syncobj_commit(true, true, Some(acq), Some(rel_other_timeline)),
            Ok(())
        );
    }

    #[test]
    fn sync_timeline_point_assembles_64_bit_wire_value() {
        let p = SyncTimelinePoint::from_wire(7, 0x0000_0002, 0xDEAD_BEEF);
        assert_eq!(p.timeline_id, 7);
        assert_eq!(p.point, 0x0000_0002_DEAD_BEEF);
    }

    #[test]
    fn poll_fd_ready_detects_signaled_and_unsignaled_pipes() {
        use smithay::reexports::rustix::io::write as rustix_write;
        use smithay::reexports::rustix::pipe::pipe;

        let (read_fd, write_fd) = pipe().expect("create pipe");
        assert!(
            !poll_fd_ready(read_fd.as_fd(), Some(0)).expect("poll empty pipe"),
            "empty pipe must not report ready"
        );
        let written = rustix_write(&write_fd, &[1_u8]).expect("write pipe byte");
        assert_eq!(written, 1);
        assert!(
            poll_fd_ready(read_fd.as_fd(), Some(0)).expect("poll readable pipe"),
            "pipe with data must report ready immediately"
        );
    }
}
