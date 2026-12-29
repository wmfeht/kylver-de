// SPDX-License-Identifier: MIT

mod dmabuf;
mod dmabuf_feedback;
mod dmabuf_sync_file;
mod surface;
pub use dmabuf::{
    build_vulkan_dmabuf_feedback, default_feedback_fourccs, dmabuf_formats_to_pairs,
    scanout_formats_to_pairs, vulkan_dmabuf_formats, vulkan_scanout_tranche_formats,
};
pub use dmabuf_feedback::{
    SecondaryFeedbackContext, apply_surface_dmabuf_feedback,
    apply_surface_dmabuf_feedback_to_states, apply_surface_feedback_plan, build_feedback_from_plan,
    dmabuf_format_allowed_for_import, is_output_captured_for_feedback,
    plan_secondary_scanout_feedback, revoke_surface_dmabuf_feedback,
};
pub use dmabuf_sync_file::{
    DMA_BUF_IOCTL_EXPORT_SYNC_FILE, DMA_BUF_IOCTL_IMPORT_SYNC_FILE, DMA_BUF_SYNC_READ,
    DMA_BUF_SYNC_WRITE, DmabufSyncFileExport, export_dmabuf_planes_sync_file,
    export_dmabuf_sync_file, import_dmabuf_planes_sync_file, import_dmabuf_sync_file,
    merge_sync_files,
};
pub use surface::{
    DirectScanoutRelease, clear_surface_sync_points, snapshot_surface_sync_points,
    surface_commit_is_explicit, surface_commit_is_explicit_from_states,
    surface_has_unsignaled_acquire_point, surface_sync_points,
    take_release_point_preserving_acquire_from_states, take_surface_sync_points,
    take_surface_sync_points_from_states,
};
mod release;
pub use release::{PendingReleaseSync, PendingReleaseSyncQueue};

use std::{
    fmt, io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::Path,
    time::{Duration, Instant},
};

use smithay::{
    backend::drm::DrmDeviceFd,
    reexports::{
        drm::control::{Device as ControlDevice, syncobj},
        rustix::{
            event::{PollFd, PollFlags, Timespec, poll as rustix_poll},
            fs::{Mode as FsMode, OFlags, open as rustix_open},
            io::Errno,
        },
    },
    utils::DeviceFd,
    wayland::drm_syncobj::{DrmSyncPoint, supports_syncobj_eventfd},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncobjInitStatus {
    Advertised,
    SkippedUnsupportedVulkan,
    SkippedNoDrmNode,
    SkippedUnsupportedKernelEventfd,
    AlreadyAdvertised,
}

impl SyncobjInitStatus {
    #[must_use]
    pub const fn is_advertised(self) -> bool {
        matches!(self, Self::Advertised | Self::AlreadyAdvertised)
    }
}

pub fn open_drm_device_fd(path: &Path) -> io::Result<DrmDeviceFd> {
    let fd = rustix_open(
        path,
        OFlags::RDWR | OFlags::CLOEXEC | OFlags::NONBLOCK,
        FsMode::empty(),
    )
    .map_err(io::Error::from)?;
    Ok(DrmDeviceFd::new(DeviceFd::from(fd)))
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SyncTimelinePoint {
    pub timeline_id: u64,
    pub point: u64,
}

impl SyncTimelinePoint {
    #[must_use]
    pub const fn from_wire(timeline_id: u64, point_hi: u32, point_lo: u32) -> Self {
        Self {
            timeline_id,
            point: ((point_hi as u64) << 32) | (point_lo as u64),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncobjCommitError {
    NoBuffer,
    NoAcquirePoint,
    NoReleasePoint,
    ConflictingPoints,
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

#[derive(Debug, Default, Clone)]
pub struct SurfaceSyncPoints {
    pub acquire_point: Option<DrmSyncPoint>,
    pub release_point: Option<DrmSyncPoint>,
}

#[derive(Debug)]
pub enum ReleaseSyncOutcome {
    NoReleasePoint,
    SignaledImmediately,
    Pending(PendingReleaseSync),
}

impl SurfaceSyncPoints {
    #[must_use]
    pub const fn is_explicit(&self) -> bool {
        self.acquire_point.is_some() && self.release_point.is_some()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.acquire_point.is_none() && self.release_point.is_none()
    }

    pub fn export_acquire_sync_file(&self) -> io::Result<Option<OwnedFd>> {
        match self.acquire_point.as_ref() {
            Some(point) => point.export_sync_file().map(Some),
            None => Ok(None),
        }
    }

    pub fn signal_release(&self) -> io::Result<bool> {
        match self.release_point.as_ref() {
            Some(point) => {
                point.signal()?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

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

fn fence_ready(events: PollFlags) -> io::Result<bool> {
    if events.contains(PollFlags::NVAL) {
        return Err(io::Error::from(Errno::BADF));
    }
    Ok(events.intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP))
}

fn remaining_timeout(timeout_ms: Option<u32>, deadline: Option<Instant>) -> Option<Timespec> {
    match timeout_ms {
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
    }
}

pub(crate) fn poll_fd_ready(fd: BorrowedFd<'_>, timeout_ms: Option<u32>) -> io::Result<bool> {
    let deadline = timeout_ms
        .filter(|&ms| ms > 0)
        .map(|ms| Instant::now() + Duration::from_millis(u64::from(ms)));

    loop {
        let remaining_ts = remaining_timeout(timeout_ms, deadline);

        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        match rustix_poll(&mut fds, remaining_ts.as_ref()) {
            Ok(0) => return Ok(false),
            Ok(_) => return fence_ready(fds[0].revents()),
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
}
