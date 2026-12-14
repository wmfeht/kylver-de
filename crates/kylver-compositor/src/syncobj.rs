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
    sync::Mutex,
    time::{Duration, Instant},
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
            io::Errno,
        },
        wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::DeviceFd,
    wayland::{
        compositor::{SurfaceData, TraversalAction, with_states, with_surface_tree_downward},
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

type ReleaseSignalFn = Box<dyn FnOnce() -> io::Result<()> + Send + 'static>;

/// Release-point signaling target stored inline for [`DrmSyncPoint`] (zero heap allocations)
/// or boxed for custom test/callback callers.
enum ReleaseSignaler {
    /// Direct DRM syncobj timeline point signaled via ioctl with zero heap allocation.
    DrmPoint(DrmSyncPoint),
    /// Custom callback invoked once when the release fence completes or on fail-safe drop.
    Callback(ReleaseSignalFn),
}

impl ReleaseSignaler {
    fn signal(self) -> io::Result<()> {
        match self {
            Self::DrmPoint(point) => point.signal(),
            Self::Callback(cb) => cb(),
        }
    }
}

/// Non-blocking watcher that signals a client's [`DrmSyncPoint`] release timeline point as soon as
/// an in-flight compositor `SYNC_FD` becomes readable (`POLLIN`).
///
/// Implements [`calloop::EventSource`] for zero-latency event-driven signaling, and also exposes
/// [`Self::poll_and_signal`] for frame-start polling in non-calloop backends.
///
/// Dropping a [`PendingReleaseSync`] before its `SYNC_FD` becomes ready automatically invokes the
/// release signaler as a fail-safe so waiting Wayland clients never deadlock on shutdown, unwind,
/// or removal from an event loop.
pub struct PendingReleaseSync {
    signaler: Option<ReleaseSignaler>,
    source: Option<Generic<OwnedFd>>,
    signaled: bool,
}

impl fmt::Debug for PendingReleaseSync {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingReleaseSync")
            .field("signaled", &self.signaled)
            .field("has_signaler", &self.signaler.is_some())
            .finish_non_exhaustive()
    }
}

impl PendingReleaseSync {
    /// Creates a new [`PendingReleaseSync`] watching `sync_fd` for `release_point` with zero heap
    /// allocations.
    #[must_use]
    pub fn new(release_point: DrmSyncPoint, sync_fd: OwnedFd) -> Self {
        Self {
            signaler: Some(ReleaseSignaler::DrmPoint(release_point)),
            source: Some(Generic::new(sync_fd, Interest::READ, Mode::Level)),
            signaled: false,
        }
    }

    /// Creates a new [`PendingReleaseSync`] watching `sync_fd` and invoking `on_signal` once when
    /// the fence becomes ready (or on [`Drop`] / [`Self::signal_now`] as a deadlock fail-safe).
    #[must_use]
    pub fn with_callback<F>(sync_fd: OwnedFd, on_signal: F) -> Self
    where
        F: FnOnce() -> io::Result<()> + Send + 'static,
    {
        Self {
            signaler: Some(ReleaseSignaler::Callback(Box::new(on_signal))),
            source: Some(Generic::new(sync_fd, Interest::READ, Mode::Level)),
            signaled: false,
        }
    }

    /// Returns `true` once the release point has been signaled.
    #[must_use]
    pub const fn is_signaled(&self) -> bool {
        self.signaled
    }

    /// Performs a non-blocking poll on the underlying `SYNC_FD`, signaling the release point if the
    /// GPU fence has completed.
    ///
    /// Returns `Ok(true)` if the release point is now signaled (either previously or on this call),
    /// or `Ok(false)` if the fence is still pending.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if `poll(2)` or signaling the release point fails.
    pub fn poll_and_signal(&mut self) -> io::Result<bool> {
        if self.signaled {
            return Ok(true);
        }
        let Some(source) = self.source.as_ref() else {
            return Ok(true);
        };
        if poll_fd_ready(source.get_ref().as_fd(), Some(0))? {
            self.signal_now()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Waits up to `timeout_ms` milliseconds for the `SYNC_FD` to become ready and signals the
    /// release point if it completes within the timeout.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if `poll(2)` or signaling the release point fails.
    pub fn wait_and_signal(&mut self, timeout_ms: u32) -> io::Result<bool> {
        if self.signaled {
            return Ok(true);
        }
        let Some(source) = self.source.as_ref() else {
            return Ok(true);
        };
        if poll_fd_ready(source.get_ref().as_fd(), Some(timeout_ms))? {
            self.signal_now()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Immediately signals the release point regardless of `SYNC_FD` readiness (for teardown or
    /// `GPU_LOST` recovery so waiting clients never deadlock).
    ///
    /// # Errors
    /// Returns an [`io::Error`] if signaling the release point fails.
    pub fn signal_now(&mut self) -> io::Result<()> {
        if !self.signaled {
            self.signaled = true;
            if let Some(signaler) = self.signaler.take() {
                signaler.signal()?;
            }
        }
        Ok(())
    }

    /// Converts an unsignaled [`PendingReleaseSync`] into a flat [`QueuedReleaseSync`] entry
    /// without heap allocation, disarming `self`'s fail-safe [`Drop`].
    fn into_queued(mut self) -> Option<QueuedReleaseSync> {
        if self.signaled {
            return None;
        }
        self.signaled = true;
        let signaler = self.signaler.take()?;
        let sync_fd = self.source.take()?.unwrap();
        Some(QueuedReleaseSync {
            sync_fd,
            signaler: Some(signaler),
        })
    }
}

impl Drop for PendingReleaseSync {
    fn drop(&mut self) {
        if !self.signaled
            && let Err(err) = self.signal_now()
        {
            warn!(
                error = %err,
                "failed to signal explicit-sync release point on PendingReleaseSync drop"
            );
        }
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
        let Some(source) = self.source.as_mut() else {
            return Ok(PostAction::Remove);
        };
        let mut triggered = false;
        let action = source.process_events(readiness, token, |r, _| {
            if r.readable || r.error {
                triggered = true;
                Ok(PostAction::Remove)
            } else {
                Ok(PostAction::Continue)
            }
        })?;
        if triggered {
            self.signal_now()?;
            callback((), &mut ())?;
            return Ok(PostAction::Remove);
        }
        Ok(action)
    }

    fn register(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        if let Some(source) = self.source.as_mut() {
            source.register(poll, token_factory)?;
        }
        Ok(())
    }

    fn reregister(
        &mut self,
        poll: &mut Poll,
        token_factory: &mut TokenFactory,
    ) -> calloop::Result<()> {
        if let Some(source) = self.source.as_mut() {
            source.reregister(poll, token_factory)?;
        }
        Ok(())
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        if let Some(source) = self.source.as_mut() {
            source.unregister(poll)?;
        }
        Ok(())
    }
}

/// Flat queue entry stored inline inside [`PendingReleaseSyncQueue`] without `calloop::Generic`,
/// `Arc`, or `Box` overhead on the DRM explicit-sync hot path.
struct QueuedReleaseSync {
    sync_fd: OwnedFd,
    signaler: Option<ReleaseSignaler>,
}

impl fmt::Debug for QueuedReleaseSync {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueuedReleaseSync")
            .field("has_signaler", &self.signaler.is_some())
            .finish_non_exhaustive()
    }
}

impl QueuedReleaseSync {
    fn poll_and_signal(&mut self) -> io::Result<bool> {
        if self.signaler.is_none() {
            return Ok(true);
        }
        if poll_fd_ready(self.sync_fd.as_fd(), Some(0))? {
            self.signal_now()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn signal_now(&mut self) -> io::Result<()> {
        if let Some(signaler) = self.signaler.take() {
            signaler.signal()?;
        }
        Ok(())
    }
}

impl Drop for QueuedReleaseSync {
    fn drop(&mut self) {
        if let Some(signaler) = self.signaler.take()
            && let Err(err) = signaler.signal()
        {
            warn!(
                error = %err,
                "failed to signal explicit-sync release point on PendingReleaseSyncQueue drop"
            );
        }
    }
}

/// Non-blocking queue of in-flight explicit-sync release entries polled at frame start.
///
/// Stores flat `(DrmSyncPoint, OwnedFd)` entries directly inside a reusable [`Vec`] so steady-state
/// composited frames incur zero per-frame heap allocations. Dropping the queue fail-safe signals
/// any remaining un-signaled release points so clients never deadlock.
#[derive(Debug, Default)]
pub struct PendingReleaseSyncQueue {
    pending: Vec<QueuedReleaseSync>,
}

impl PendingReleaseSyncQueue {
    /// Creates an empty [`PendingReleaseSyncQueue`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: Vec::new(),
        }
    }

    /// Enqueues a [`PendingReleaseSync`] watcher by moving its `SYNC_FD` and signaler into a flat
    /// queue entry (no-op if already signaled).
    pub fn push(&mut self, pending: PendingReleaseSync) {
        if let Some(entry) = pending.into_queued() {
            self.pending.push(entry);
        }
    }

    /// Directly enqueues a flat `(release_point, sync_fd)` entry with zero per-frame heap
    /// allocations (once the backing [`Vec`] reaches steady-state capacity).
    pub fn push_sync_point(&mut self, release_point: DrmSyncPoint, sync_fd: OwnedFd) {
        self.pending.push(QueuedReleaseSync {
            sync_fd,
            signaler: Some(ReleaseSignaler::DrmPoint(release_point)),
        });
    }

    /// Bridges a compositor release `SYNC_FD` into `release_point` without blocking or allocating.
    ///
    /// If `sync_fd` is already signaled, `release_point` is signaled immediately and `Ok(true)` is
    /// returned. Otherwise `(release_point, sync_fd)` is pushed directly onto this queue as a flat
    /// entry and `Ok(false)` is returned.
    ///
    /// # Errors
    /// Returns an [`io::Error`] if polling `sync_fd` or immediately signaling `release_point`
    /// fails.
    pub fn enqueue_release_sync_file(
        &mut self,
        release_point: DrmSyncPoint,
        sync_fd: OwnedFd,
    ) -> io::Result<bool> {
        if poll_fd_ready(sync_fd.as_fd(), Some(0))? {
            release_point.signal()?;
            return Ok(true);
        }
        self.push_sync_point(release_point, sync_fd);
        Ok(false)
    }

    /// Non-blockingly polls all queued watchers, signaling any completed release timeline points
    /// and removing them from the queue. Returns the number of release points retired.
    pub fn poll_completed(&mut self) -> usize {
        if self.pending.is_empty() {
            return 0;
        }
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

/// Per-surface `data_map` entry storing the most recent committed [`SurfaceSyncPoints`] and
/// tracking whether this slot owns responsibility for signaling `release_point` if overwritten,
/// cleared, or dropped before a Stage B renderer calls [`take_surface_sync_points`].
#[derive(Debug, Default)]
struct StoredSurfaceSyncPoints {
    points: SurfaceSyncPoints,
    owns_release: bool,
}

impl StoredSurfaceSyncPoints {
    fn signal_owned_release(&mut self) {
        if self.owns_release {
            self.owns_release = false;
            if let Some(release_point) = self.points.release_point.take()
                && let Err(err) = release_point.signal()
            {
                warn!(
                    error = %err,
                    "failed to signal superseded/dropped explicit-sync release point"
                );
            }
        }
    }

    fn replace(&mut self, points: SurfaceSyncPoints, owns_release: bool) {
        self.signal_owned_release();
        self.points = points;
        self.owns_release = owns_release;
    }

    fn take(&mut self) -> (SurfaceSyncPoints, bool) {
        let was_owned = self.owns_release;
        self.owns_release = false;
        (std::mem::take(&mut self.points), was_owned)
    }
}

impl Drop for StoredSurfaceSyncPoints {
    fn drop(&mut self) {
        self.signal_owned_release();
    }
}

/// Snapshots the committed [`DrmSyncobjCachedState`] of `surface` into per-surface user data so
/// Stage B renderers can inspect [`SurfaceSyncPoints`] even after Smithay's
/// `on_commit_buffer_handler` runs.
///
/// When `take_from_cached` is `true` (used when `on_commit_buffer_handler` is disabled), the points
/// are moved out of the committed [`DrmSyncobjCachedState`] so they never bleed into subsequent
/// implicit commits, and ownership of signaling any un-taken `release_point` is tracked so
/// overwriting, clearing, or dropping the surface never deadlocks the client.
///
/// When `take_from_cached` is `false` (Stage B DRM/nested backends with
/// `track_renderer_buffers == true`, where Smithay's `on_commit_buffer_handler` is active),
/// Smithay's renderer buffer wrapper remains the sole release signaler unless explicitly taken.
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

        let owns_release = take_from_cached && points.release_point.is_some();
        states
            .data_map
            .insert_if_missing_threadsafe(|| Mutex::new(StoredSurfaceSyncPoints::default()));
        if let Some(slot) = states.data_map.get::<Mutex<StoredSurfaceSyncPoints>>() {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.replace(points.clone(), owns_release);
        }
        points
    })
}

/// Clears any snapshotted explicit sync points stored on `surface` (for example when a client
/// attaches a `NULL` buffer), signaling any un-taken owned release timeline point so the client
/// never deadlocks.
pub fn clear_surface_sync_points(surface: &WlSurface) {
    with_states(surface, |states| {
        {
            let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
            let current = cached.current();
            current.acquire_point = None;
            if let Some(release_point) = current.release_point.take()
                && let Err(err) = release_point.signal()
            {
                warn!(
                    error = %err,
                    "failed to signal cached explicit-sync release point on buffer removal"
                );
            }
        }
        if let Some(slot) = states.data_map.get::<Mutex<StoredSurfaceSyncPoints>>() {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.replace(SurfaceSyncPoints::default(), false);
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
        if let Some(slot) = states.data_map.get::<Mutex<StoredSurfaceSyncPoints>>() {
            return slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .points
                .clone();
        }
        SurfaceSyncPoints::default()
    })
}

/// Returns `true` when `surface` or any descendant subsurface in its tree has a committed
/// `linux-drm-syncobj-v1` explicit-sync acquire timeline point that has **not yet signaled** (or
/// cannot be proven signaled).
///
/// Surfaces using implicit synchronization (no acquire timeline point) return `false`.
#[must_use]
pub fn surface_has_unsignaled_acquire_point(surface: &WlSurface) -> bool {
    let unsignaled = std::cell::Cell::new(false);
    with_surface_tree_downward(
        surface,
        (),
        |_, _, ()| {
            if unsignaled.get() {
                TraversalAction::SkipChildren
            } else {
                TraversalAction::DoChildren(())
            }
        },
        |_, states, ()| {
            if unsignaled.get() {
                return;
            }
            let acquire_point = {
                let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
                cached.current().acquire_point.clone()
            }
            .or_else(|| {
                states
                    .data_map
                    .get::<Mutex<StoredSurfaceSyncPoints>>()
                    .and_then(|slot| {
                        slot.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .points
                            .acquire_point
                            .clone()
                    })
            });

            if let Some(acquire) = acquire_point {
                let is_signaled = match acquire.export_sync_file() {
                    Ok(fd) => poll_fd_ready(fd.as_fd(), Some(0)).unwrap_or(false),
                    Err(_) => false,
                };
                if !is_signaled {
                    unsignaled.set(true);
                }
            }
        },
        |_, _, ()| true,
    );
    unsignaled.get()
}

/// Takes only the committed explicit-sync release timeline point from an already-locked
/// [`SurfaceData`] while **preserving** the committed `acquire_point` inside the surface's
/// snapshotted sync-point slot.
///
/// Used when signaling release points for stashed windows on DRM so the hybrid stash freeze guard
/// can still accurately detect an unsignaled explicit-sync acquire fence before calling
/// `FreezeUnit`.
#[must_use]
pub fn take_release_point_preserving_acquire_from_states(
    states: &SurfaceData,
) -> Option<DrmSyncPoint> {
    let from_cached = {
        let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
        let current = cached.current();
        SurfaceSyncPoints {
            acquire_point: current.acquire_point.take(),
            release_point: current.release_point.take(),
        }
    };

    states
        .data_map
        .insert_if_missing_threadsafe(|| Mutex::new(StoredSurfaceSyncPoints::default()));
    let slot = states.data_map.get::<Mutex<StoredSurfaceSyncPoints>>()?;
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let (from_snapshot, snapshot_owned) = guard.take();

    let preserved_acquire = from_cached.acquire_point.or(from_snapshot.acquire_point);
    guard.points = SurfaceSyncPoints {
        acquire_point: preserved_acquire,
        release_point: None,
    };
    guard.owns_release = false;

    if from_cached.release_point.is_some() {
        if snapshot_owned
            && let Some(superseded) = from_snapshot.release_point
            && let Err(err) = superseded.signal()
        {
            warn!(
                error = %err,
                "failed to signal superseded explicit-sync release point while preserving acquire"
            );
        }
        from_cached.release_point
    } else {
        from_snapshot.release_point
    }
}

/// Takes and clears the committed [`SurfaceSyncPoints`] directly from an already-locked
/// [`SurfaceData`] reference, transferring ownership of the acquire and release timeline points to
/// the caller without re-acquiring Smithay's per-surface mutex.
///
/// Use this inside Smithay surface-tree traversal callbacks (such as
/// [`smithay::wayland::compositor::with_surface_tree_downward`]) that already hold the surface
/// lock, where calling [`take_surface_sync_points`] (`with_states`) would self-deadlock.
///
/// If a newer cached point set supersedes an older owned snapshot, the superseded snapshot's
/// release point is signaled automatically before returning the newer points.
#[must_use]
pub fn take_surface_sync_points_from_states(states: &SurfaceData) -> SurfaceSyncPoints {
    let from_cached = {
        let mut cached = states.cached_state.get::<DrmSyncobjCachedState>();
        let current = cached.current();
        SurfaceSyncPoints {
            acquire_point: current.acquire_point.take(),
            release_point: current.release_point.take(),
        }
    };
    let (from_snapshot, snapshot_owned) = states
        .data_map
        .get::<Mutex<StoredSurfaceSyncPoints>>()
        .map(|slot| {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        })
        .unwrap_or_default();

    if !from_cached.is_empty() {
        if snapshot_owned
            && let Some(superseded) = from_snapshot.release_point
            && let Err(err) = superseded.signal()
        {
            warn!(
                error = %err,
                "failed to signal superseded snapshot explicit-sync release point"
            );
        }
        from_cached
    } else {
        from_snapshot
    }
}

/// Takes and clears the committed [`SurfaceSyncPoints`] from `surface`, transferring ownership of
/// the acquire and release timeline points to the caller.
///
/// If a newer cached point set supersedes an older owned snapshot, the superseded snapshot's
/// release point is signaled automatically before returning the newer points.
#[must_use]
pub fn take_surface_sync_points(surface: &WlSurface) -> SurfaceSyncPoints {
    with_states(surface, take_surface_sync_points_from_states)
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
/// timeout (`Some(0)` for non-blocking, `None` for infinite), retrying on `EINTR` with remaining
/// timeout and returning `EBADF` if `POLLNVAL` is reported.
fn poll_fd_ready(fd: BorrowedFd<'_>, timeout_ms: Option<u32>) -> io::Result<bool> {
    let deadline = timeout_ms
        .filter(|&ms| ms > 0)
        .map(|ms| Instant::now() + Duration::from_millis(u64::from(ms)));

    loop {
        let remaining_ts = match timeout_ms {
            None => None,
            Some(0) => Some(Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            }),
            Some(_) => {
                let rem = deadline
                    .map(|end| end.saturating_duration_since(Instant::now()))
                    .unwrap_or(Duration::ZERO);
                Some(Timespec {
                    tv_sec: i64::try_from(rem.as_secs()).unwrap_or(i64::MAX),
                    tv_nsec: i64::from(rem.subsec_nanos()),
                })
            }
        };

        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        match rustix_poll(&mut fds, remaining_ts.as_ref()) {
            Ok(0) => return Ok(false),
            Ok(_) => {
                let revents = fds[0].revents();
                if revents.contains(PollFlags::NVAL) {
                    return Err(io::Error::from(Errno::BADF));
                }
                return Ok(revents.intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP));
            }
            Err(Errno::INTR) => {
                if let Some(end) = deadline
                    && Instant::now() >= end
                {
                    return Ok(false);
                }
            }
            Err(err) => return Err(io::Error::from(err)),
        }
    }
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

    #[test]
    fn pending_release_sync_queue_flat_entries_poll_partially_and_drop_safely() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        use smithay::reexports::rustix::io::write as rustix_write;
        use smithay::reexports::rustix::pipe::pipe;

        // Empty queue returns 0 immediately without error.
        let mut queue = PendingReleaseSyncQueue::new();
        assert!(queue.is_empty());
        assert_eq!(queue.poll_completed(), 0);

        // Already-signaled PendingReleaseSync is ignored by push() and never double-signaled.
        {
            let (read_fd, _write_fd) = pipe().expect("create pipe");
            let count = Arc::new(AtomicUsize::new(0));
            let count_cb = Arc::clone(&count);
            let mut already = PendingReleaseSync::with_callback(read_fd, move || {
                count_cb.fetch_add(1, Ordering::SeqCst);
                Ok(())
            });
            already.signal_now().expect("manual signal");
            assert_eq!(count.load(Ordering::SeqCst), 1);
            queue.push(already);
            assert!(queue.is_empty());
            assert_eq!(count.load(Ordering::SeqCst), 1);
        }

        // Partial completion retires only signaled entries, keeps unsignaled ones, and reuses Vec
        // capacity across steady-state frames without reallocating.
        let (read_a, write_a) = pipe().expect("pipe A");
        let (read_b, write_b) = pipe().expect("pipe B");
        let (read_c, _write_c) = pipe().expect("pipe C");
        let sig_a = Arc::new(AtomicUsize::new(0));
        let sig_b = Arc::new(AtomicUsize::new(0));
        let sig_c = Arc::new(AtomicUsize::new(0));
        let sig_a_cb = Arc::clone(&sig_a);
        let sig_b_cb = Arc::clone(&sig_b);
        let sig_c_cb = Arc::clone(&sig_c);

        queue.push(PendingReleaseSync::with_callback(read_a, move || {
            sig_a_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        queue.push(PendingReleaseSync::with_callback(read_b, move || {
            sig_b_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        queue.push(PendingReleaseSync::with_callback(read_c, move || {
            sig_c_cb.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        assert_eq!(queue.len(), 3);
        let steady_capacity = queue.pending.capacity();

        // Non-blocking poll on unsignaled pipes retires nothing.
        assert_eq!(queue.poll_completed(), 0);
        assert_eq!(sig_a.load(Ordering::SeqCst), 0);
        assert_eq!(sig_b.load(Ordering::SeqCst), 0);
        assert_eq!(sig_c.load(Ordering::SeqCst), 0);

        // Signal B first (middle entry) to verify swap_remove retains A and C cleanly.
        assert_eq!(rustix_write(&write_b, &[1_u8]).expect("signal B"), 1);
        assert_eq!(queue.poll_completed(), 1);
        assert_eq!(queue.len(), 2);
        assert_eq!(sig_a.load(Ordering::SeqCst), 0);
        assert_eq!(sig_b.load(Ordering::SeqCst), 1);
        assert_eq!(sig_c.load(Ordering::SeqCst), 0);

        // Signal A next.
        assert_eq!(rustix_write(&write_a, &[1_u8]).expect("signal A"), 1);
        assert_eq!(queue.poll_completed(), 1);
        assert_eq!(queue.len(), 1);
        assert_eq!(sig_a.load(Ordering::SeqCst), 1);
        assert_eq!(sig_c.load(Ordering::SeqCst), 0);

        // Capacity is retained for reuse without reallocation on subsequent frames.
        assert_eq!(queue.pending.capacity(), steady_capacity);

        // Dropping the queue without signal_all_and_clear() fail-safe signals C exactly once.
        drop(queue);
        assert_eq!(sig_a.load(Ordering::SeqCst), 1);
        assert_eq!(sig_b.load(Ordering::SeqCst), 1);
        assert_eq!(
            sig_c.load(Ordering::SeqCst),
            1,
            "dropping PendingReleaseSyncQueue must fail-safe signal remaining entries once"
        );
    }

    #[test]
    fn pending_release_sync_queue_error_in_signaler_removes_entry_without_double_signal() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        use smithay::reexports::rustix::io::write as rustix_write;
        use smithay::reexports::rustix::pipe::pipe;

        let (read_fd, write_fd) = pipe().expect("create pipe");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cb = Arc::clone(&calls);

        let mut queue = PendingReleaseSyncQueue::new();
        queue.push(PendingReleaseSync::with_callback(read_fd, move || {
            calls_cb.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("simulated ioctl error"))
        }));

        assert_eq!(rustix_write(&write_fd, &[1_u8]).expect("signal pipe"), 1);
        // Error during signaler removes the entry, returns 0 retired, and does NOT double-signal
        // when the removed QueuedReleaseSync is dropped.
        assert_eq!(queue.poll_completed(), 0);
        assert!(queue.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
