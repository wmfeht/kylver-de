// SPDX-License-Identifier: MIT

use std::{
    ffi::c_int,
    io,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};

use super::PoolError;

pub const DMA_BUF_SYNC_READ: u32 = 1 << 0;
pub const DMA_BUF_SYNC_WRITE: u32 = 1 << 1;

pub const DMA_BUF_IOCTL_EXPORT_SYNC_FILE: libc::Ioctl = 0xc008_6202;
pub const DMA_BUF_IOCTL_IMPORT_SYNC_FILE: libc::Ioctl = 0x4008_6203;

pub const DRM_IOCTL_SYNCOBJ_CREATE: libc::Ioctl = 0xc008_64bf;
pub const DRM_IOCTL_SYNCOBJ_DESTROY: libc::Ioctl = 0xc008_64c0;
pub const DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD: libc::Ioctl = 0xc010_64c1;
pub const DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE: libc::Ioctl = 0xc010_64c2;
pub const DRM_IOCTL_SYNCOBJ_TRANSFER: libc::Ioctl = 0xc020_64cc;
pub const DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL: libc::Ioctl = 0xc018_64cd;
pub const DRM_IOCTL_SYNCOBJ_EVENTFD: libc::Ioctl = 0xc018_64cf;

pub const DRM_SYNCOBJ_CREATE_SIGNALED: u32 = 1 << 0;
pub const DRM_SYNCOBJ_HANDLE_TO_FD_FLAGS_EXPORT_SYNC_FILE: u32 = 1 << 0;
pub const DRM_SYNCOBJ_WAIT_FLAGS_WAIT_AVAILABLE: u32 = 1 << 2;

#[repr(C)]
pub(super) struct DmaBufSyncFile {
    flags: u32,
    fd: c_int,
}

#[repr(C)]
pub(super) struct DrmSyncobjCreate {
    handle: u32,
    flags: u32,
}

#[repr(C)]
pub(super) struct DrmSyncobjDestroy {
    handle: u32,
    pad: u32,
}

#[repr(C)]
pub(super) struct DrmSyncobjHandle {
    handle: u32,
    flags: u32,
    fd: c_int,
    pad: u32,
}

#[repr(C)]
pub(super) struct DrmSyncobjTransfer {
    src_handle: u32,
    dst_handle: u32,
    src_point: u64,
    dst_point: u64,
    flags: u32,
    pad: u32,
}

#[repr(C)]
pub(super) struct DrmSyncobjTimelineArray {
    handles: u64,
    points: u64,
    count_handles: u32,
    flags: u32,
}

#[repr(C)]
pub(super) struct DrmSyncobjEventfd {
    handle: u32,
    flags: u32,
    point: u64,
    fd: c_int,
    pad: u32,
}

#[derive(Debug)]
pub enum DmabufSyncFileExport {
    SyncFile(OwnedFd),
    Signaled,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineCursor {
    last_point: u64,
}

impl TimelineCursor {
    #[must_use]
    pub const fn new(initial_point: u64) -> Self {
        Self {
            last_point: initial_point,
        }
    }

    #[must_use]
    pub const fn current(&self) -> u64 {
        self.last_point
    }

    pub fn next_point(&mut self) -> Result<u64, PoolError> {
        let next = self
            .last_point
            .checked_add(1)
            .ok_or(PoolError::TimelinePointOverflow)?;
        self.last_point = next;
        Ok(next)
    }

    pub fn advance_to(&mut self, point: u64) -> Result<(), PoolError> {
        if point <= self.last_point {
            return Err(PoolError::NonMonotonicTimelinePoint {
                previous: self.last_point,
                requested: point,
            });
        }
        self.last_point = point;
        Ok(())
    }
}

#[must_use]
pub fn is_sync_ioctl_unsupported(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::ENOTTY | libc::ENOSYS))
}

pub trait SyncOps {
    fn export_dmabuf_sync_file(
        &self,
        dmabuf_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<Option<OwnedFd>>;

    fn import_dmabuf_sync_file(
        &self,
        dmabuf_fd: BorrowedFd<'_>,
        sync_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<()>;

    fn syncobj_create(&self, drm_fd: BorrowedFd<'_>, flags: u32) -> io::Result<u32>;

    fn syncobj_destroy(&self, drm_fd: BorrowedFd<'_>, handle: u32) -> io::Result<()>;

    fn syncobj_handle_to_fd(
        &self,
        drm_fd: BorrowedFd<'_>,
        handle: u32,
        flags: u32,
    ) -> io::Result<OwnedFd>;

    fn syncobj_fd_to_handle(
        &self,
        drm_fd: BorrowedFd<'_>,
        sync_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<u32>;

    fn syncobj_transfer(
        &self,
        drm_fd: BorrowedFd<'_>,
        src_handle: u32,
        src_point: u64,
        dst_handle: u32,
        dst_point: u64,
        flags: u32,
    ) -> io::Result<()>;

    fn syncobj_timeline_signal(
        &self,
        drm_fd: BorrowedFd<'_>,
        handle: u32,
        point: u64,
    ) -> io::Result<()>;

    fn syncobj_eventfd(
        &self,
        drm_fd: BorrowedFd<'_>,
        handle: u32,
        point: u64,
        event_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<()>;
}

struct LinuxSyncOps;

impl SyncOps for LinuxSyncOps {
    fn export_dmabuf_sync_file(
        &self,
        dmabuf_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<Option<OwnedFd>> {
        sys_export_dmabuf_sync_file(dmabuf_fd, flags)
    }

    fn import_dmabuf_sync_file(
        &self,
        dmabuf_fd: BorrowedFd<'_>,
        sync_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<()> {
        sys_import_dmabuf_sync_file(dmabuf_fd, sync_fd, flags)
    }

    fn syncobj_create(&self, drm_fd: BorrowedFd<'_>, flags: u32) -> io::Result<u32> {
        sys_syncobj_create(drm_fd, flags)
    }

    fn syncobj_destroy(&self, drm_fd: BorrowedFd<'_>, handle: u32) -> io::Result<()> {
        sys_syncobj_destroy(drm_fd, handle)
    }

    fn syncobj_handle_to_fd(
        &self,
        drm_fd: BorrowedFd<'_>,
        handle: u32,
        flags: u32,
    ) -> io::Result<OwnedFd> {
        sys_syncobj_handle_to_fd(drm_fd, handle, flags)
    }

    fn syncobj_fd_to_handle(
        &self,
        drm_fd: BorrowedFd<'_>,
        sync_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<u32> {
        sys_syncobj_fd_to_handle(drm_fd, sync_fd, flags)
    }

    fn syncobj_transfer(
        &self,
        drm_fd: BorrowedFd<'_>,
        src_handle: u32,
        src_point: u64,
        dst_handle: u32,
        dst_point: u64,
        flags: u32,
    ) -> io::Result<()> {
        sys_syncobj_transfer(drm_fd, src_handle, src_point, dst_handle, dst_point, flags)
    }

    fn syncobj_timeline_signal(
        &self,
        drm_fd: BorrowedFd<'_>,
        handle: u32,
        point: u64,
    ) -> io::Result<()> {
        sys_syncobj_timeline_signal(drm_fd, handle, point)
    }

    fn syncobj_eventfd(
        &self,
        drm_fd: BorrowedFd<'_>,
        handle: u32,
        point: u64,
        event_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<()> {
        sys_syncobj_eventfd(drm_fd, handle, point, event_fd, flags)
    }
}

pub(super) fn retry_eintr(mut call: impl FnMut() -> c_int) -> io::Result<()> {
    loop {
        if call() >= 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINTR) {
            return Err(err);
        }
    }
}

#[expect(
    unsafe_code,
    reason = "wrapping a freshly returned sync descriptor from dma-buf or DRM ioctls requires unsafe OwnedFd::from_raw_fd"
)]
pub(super) fn classify_exported_fd(raw_fd: c_int, ioctl_name: &str) -> io::Result<Option<OwnedFd>> {
    if raw_fd == -1 {
        return Ok(None);
    }
    if raw_fd < -1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{ioctl_name} returned invalid fd {raw_fd}"),
        ));
    }
    // SAFETY: `raw_fd` is a non-negative, freshly created caller-owned fd returned by the kernel.
    Ok(Some(unsafe { OwnedFd::from_raw_fd(raw_fd) }))
}

#[expect(
    unsafe_code,
    reason = "DMA_BUF_IOCTL_EXPORT_SYNC_FILE requires unsafe libc::ioctl"
)]
fn sys_export_dmabuf_sync_file(
    dmabuf_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<Option<OwnedFd>> {
    let mut req = DmaBufSyncFile { flags, fd: -1 };
    // SAFETY: `dmabuf_fd` is a valid borrowed descriptor and `req` matches `struct dma_buf_export_sync_file`.
    retry_eintr(|| unsafe {
        libc::ioctl(
            dmabuf_fd.as_raw_fd(),
            DMA_BUF_IOCTL_EXPORT_SYNC_FILE,
            &mut req,
        )
    })?;
    classify_exported_fd(req.fd, "DMA_BUF_IOCTL_EXPORT_SYNC_FILE")
}

#[expect(
    unsafe_code,
    reason = "DMA_BUF_IOCTL_IMPORT_SYNC_FILE requires unsafe libc::ioctl"
)]
fn sys_import_dmabuf_sync_file(
    dmabuf_fd: BorrowedFd<'_>,
    sync_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<()> {
    let req = DmaBufSyncFile {
        flags,
        fd: sync_fd.as_raw_fd(),
    };
    // SAFETY: `dmabuf_fd` and `sync_fd` are valid borrowed descriptors; `IMPORT_SYNC_FILE` reads `req` without taking ownership of `sync_fd`.
    retry_eintr(|| unsafe {
        libc::ioctl(dmabuf_fd.as_raw_fd(), DMA_BUF_IOCTL_IMPORT_SYNC_FILE, &req)
    })
}

#[expect(
    unsafe_code,
    reason = "DRM_IOCTL_SYNCOBJ_CREATE requires unsafe libc::ioctl"
)]
fn sys_syncobj_create(drm_fd: BorrowedFd<'_>, flags: u32) -> io::Result<u32> {
    let mut req = DrmSyncobjCreate { handle: 0, flags };
    // SAFETY: `drm_fd` is a valid borrowed descriptor and `req` matches `struct drm_syncobj_create`.
    retry_eintr(|| unsafe { libc::ioctl(drm_fd.as_raw_fd(), DRM_IOCTL_SYNCOBJ_CREATE, &mut req) })?;
    Ok(req.handle)
}

#[expect(
    unsafe_code,
    reason = "DRM_IOCTL_SYNCOBJ_DESTROY requires unsafe libc::ioctl"
)]
fn sys_syncobj_destroy(drm_fd: BorrowedFd<'_>, handle: u32) -> io::Result<()> {
    let mut req = DrmSyncobjDestroy { handle, pad: 0 };
    // SAFETY: `drm_fd` is a valid borrowed descriptor and `req` matches `struct drm_syncobj_destroy`.
    retry_eintr(|| unsafe { libc::ioctl(drm_fd.as_raw_fd(), DRM_IOCTL_SYNCOBJ_DESTROY, &mut req) })
}

#[expect(
    unsafe_code,
    reason = "DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD requires unsafe libc::ioctl"
)]
fn sys_syncobj_handle_to_fd(
    drm_fd: BorrowedFd<'_>,
    handle: u32,
    flags: u32,
) -> io::Result<OwnedFd> {
    let mut req = DrmSyncobjHandle {
        handle,
        flags,
        fd: -1,
        pad: 0,
    };
    // SAFETY: `drm_fd` is a valid borrowed descriptor and `req` matches `struct drm_syncobj_handle`.
    retry_eintr(|| unsafe {
        libc::ioctl(drm_fd.as_raw_fd(), DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD, &mut req)
    })?;
    classify_exported_fd(req.fd, "DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD")?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD returned -1",
        )
    })
}

#[expect(
    unsafe_code,
    reason = "DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE requires unsafe libc::ioctl"
)]
fn sys_syncobj_fd_to_handle(
    drm_fd: BorrowedFd<'_>,
    sync_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<u32> {
    let mut req = DrmSyncobjHandle {
        handle: 0,
        flags,
        fd: sync_fd.as_raw_fd(),
        pad: 0,
    };
    // SAFETY: `drm_fd` and `sync_fd` are valid borrowed descriptors; `FD_TO_HANDLE` reads `req.fd` without taking ownership.
    retry_eintr(|| unsafe {
        libc::ioctl(drm_fd.as_raw_fd(), DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE, &mut req)
    })?;
    Ok(req.handle)
}

#[expect(
    unsafe_code,
    reason = "DRM_IOCTL_SYNCOBJ_TRANSFER requires unsafe libc::ioctl"
)]
fn sys_syncobj_transfer(
    drm_fd: BorrowedFd<'_>,
    src_handle: u32,
    src_point: u64,
    dst_handle: u32,
    dst_point: u64,
    flags: u32,
) -> io::Result<()> {
    let mut req = DrmSyncobjTransfer {
        src_handle,
        dst_handle,
        src_point,
        dst_point,
        flags,
        pad: 0,
    };
    // SAFETY: `drm_fd` is a valid borrowed descriptor and `req` matches `struct drm_syncobj_transfer`.
    retry_eintr(|| unsafe { libc::ioctl(drm_fd.as_raw_fd(), DRM_IOCTL_SYNCOBJ_TRANSFER, &mut req) })
}

#[expect(
    unsafe_code,
    reason = "DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL requires unsafe libc::ioctl"
)]
fn sys_syncobj_timeline_signal(drm_fd: BorrowedFd<'_>, handle: u32, point: u64) -> io::Result<()> {
    let handles = [handle];
    let points = [point];
    let mut req = DrmSyncobjTimelineArray {
        handles: handles.as_ptr() as u64,
        points: points.as_ptr() as u64,
        count_handles: 1,
        flags: 0,
    };
    // SAFETY: `drm_fd` is valid and `handles`/`points` remain pinned on stack for the duration of the ioctl.
    retry_eintr(|| unsafe {
        libc::ioctl(
            drm_fd.as_raw_fd(),
            DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL,
            &mut req,
        )
    })
}

#[expect(
    unsafe_code,
    reason = "DRM_IOCTL_SYNCOBJ_EVENTFD requires unsafe libc::ioctl"
)]
fn sys_syncobj_eventfd(
    drm_fd: BorrowedFd<'_>,
    handle: u32,
    point: u64,
    event_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<()> {
    let mut req = DrmSyncobjEventfd {
        handle,
        flags,
        point,
        fd: event_fd.as_raw_fd(),
        pad: 0,
    };
    // SAFETY: `drm_fd` and `event_fd` are valid borrowed descriptors; `EVENTFD` does not take ownership of `event_fd`.
    retry_eintr(|| unsafe { libc::ioctl(drm_fd.as_raw_fd(), DRM_IOCTL_SYNCOBJ_EVENTFD, &mut req) })
}

pub fn export_dmabuf_sync_file_with_ops(
    ops: &impl SyncOps,
    dmabuf_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<DmabufSyncFileExport> {
    match ops.export_dmabuf_sync_file(dmabuf_fd, flags) {
        Ok(Some(fd)) => Ok(DmabufSyncFileExport::SyncFile(fd)),
        Ok(None) => Ok(DmabufSyncFileExport::Signaled),
        Err(err) if is_sync_ioctl_unsupported(&err) => Ok(DmabufSyncFileExport::Unsupported),
        Err(err) => Err(err),
    }
}

pub fn import_dmabuf_sync_file_with_ops(
    ops: &impl SyncOps,
    dmabuf_fd: BorrowedFd<'_>,
    sync_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<bool> {
    degrade_unit_ioctl(ops.import_dmabuf_sync_file(dmabuf_fd, sync_fd, flags))
}

pub fn syncobj_create_with_ops(
    ops: &impl SyncOps,
    drm_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<Option<u32>> {
    degrade_value_ioctl(ops.syncobj_create(drm_fd, flags))
}

pub fn syncobj_destroy_with_ops(
    ops: &impl SyncOps,
    drm_fd: BorrowedFd<'_>,
    handle: u32,
) -> io::Result<bool> {
    degrade_unit_ioctl(ops.syncobj_destroy(drm_fd, handle))
}

pub fn syncobj_handle_to_fd_with_ops(
    ops: &impl SyncOps,
    drm_fd: BorrowedFd<'_>,
    handle: u32,
    flags: u32,
) -> io::Result<Option<OwnedFd>> {
    degrade_value_ioctl(ops.syncobj_handle_to_fd(drm_fd, handle, flags))
}

pub fn syncobj_fd_to_handle_with_ops(
    ops: &impl SyncOps,
    drm_fd: BorrowedFd<'_>,
    sync_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<Option<u32>> {
    degrade_value_ioctl(ops.syncobj_fd_to_handle(drm_fd, sync_fd, flags))
}

pub fn syncobj_transfer_with_ops(
    ops: &impl SyncOps,
    drm_fd: BorrowedFd<'_>,
    src_handle: u32,
    src_point: u64,
    dst_handle: u32,
    dst_point: u64,
    flags: u32,
) -> io::Result<bool> {
    degrade_unit_ioctl(
        ops.syncobj_transfer(drm_fd, src_handle, src_point, dst_handle, dst_point, flags),
    )
}

pub fn syncobj_timeline_signal_with_ops(
    ops: &impl SyncOps,
    drm_fd: BorrowedFd<'_>,
    handle: u32,
    point: u64,
) -> io::Result<bool> {
    degrade_unit_ioctl(ops.syncobj_timeline_signal(drm_fd, handle, point))
}

pub fn syncobj_eventfd_with_ops(
    ops: &impl SyncOps,
    drm_fd: BorrowedFd<'_>,
    handle: u32,
    point: u64,
    event_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<bool> {
    degrade_unit_ioctl(ops.syncobj_eventfd(drm_fd, handle, point, event_fd, flags))
}

fn degrade_unit_ioctl(res: io::Result<()>) -> io::Result<bool> {
    match res {
        Ok(()) => Ok(true),
        Err(err) if is_sync_ioctl_unsupported(&err) => Ok(false),
        Err(err) => Err(err),
    }
}

fn degrade_value_ioctl<T>(res: io::Result<T>) -> io::Result<Option<T>> {
    match res {
        Ok(value) => Ok(Some(value)),
        Err(err) if is_sync_ioctl_unsupported(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

pub fn export_dmabuf_sync_file(
    dmabuf_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<DmabufSyncFileExport> {
    export_dmabuf_sync_file_with_ops(&LinuxSyncOps, dmabuf_fd, flags)
}

pub fn import_dmabuf_sync_file(
    dmabuf_fd: BorrowedFd<'_>,
    sync_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<bool> {
    import_dmabuf_sync_file_with_ops(&LinuxSyncOps, dmabuf_fd, sync_fd, flags)
}

pub fn syncobj_create(drm_fd: BorrowedFd<'_>, flags: u32) -> io::Result<Option<u32>> {
    syncobj_create_with_ops(&LinuxSyncOps, drm_fd, flags)
}

pub fn syncobj_destroy(drm_fd: BorrowedFd<'_>, handle: u32) -> io::Result<bool> {
    syncobj_destroy_with_ops(&LinuxSyncOps, drm_fd, handle)
}

pub fn syncobj_handle_to_fd(
    drm_fd: BorrowedFd<'_>,
    handle: u32,
    flags: u32,
) -> io::Result<Option<OwnedFd>> {
    syncobj_handle_to_fd_with_ops(&LinuxSyncOps, drm_fd, handle, flags)
}

pub fn syncobj_fd_to_handle(
    drm_fd: BorrowedFd<'_>,
    sync_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<Option<u32>> {
    syncobj_fd_to_handle_with_ops(&LinuxSyncOps, drm_fd, sync_fd, flags)
}

pub fn syncobj_transfer(
    drm_fd: BorrowedFd<'_>,
    src_handle: u32,
    src_point: u64,
    dst_handle: u32,
    dst_point: u64,
    flags: u32,
) -> io::Result<bool> {
    syncobj_transfer_with_ops(
        &LinuxSyncOps,
        drm_fd,
        src_handle,
        src_point,
        dst_handle,
        dst_point,
        flags,
    )
}

pub fn syncobj_timeline_signal(
    drm_fd: BorrowedFd<'_>,
    handle: u32,
    point: u64,
) -> io::Result<bool> {
    syncobj_timeline_signal_with_ops(&LinuxSyncOps, drm_fd, handle, point)
}

pub fn syncobj_eventfd(
    drm_fd: BorrowedFd<'_>,
    handle: u32,
    point: u64,
    event_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<bool> {
    syncobj_eventfd_with_ops(&LinuxSyncOps, drm_fd, handle, point, event_fd, flags)
}
