// SPDX-License-Identifier: MIT

use std::{
    ffi::c_int,
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicBool, Ordering},
};

use tracing::warn;

pub const DMA_BUF_SYNC_READ: u32 = 1 << 0;
pub const DMA_BUF_SYNC_WRITE: u32 = 1 << 1;

pub const DMA_BUF_IOCTL_EXPORT_SYNC_FILE: libc::Ioctl = 0xc008_6202;
pub const DMA_BUF_IOCTL_IMPORT_SYNC_FILE: libc::Ioctl = 0x4008_6203;
const SYNC_IOC_MERGE: libc::Ioctl = 0xc030_3e03;

static WARNED_EXPORT_UNSUPPORTED: AtomicBool = AtomicBool::new(false);
static WARNED_IMPORT_UNSUPPORTED: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct DmaBufSyncFile {
    flags: u32,
    fd: c_int,
}

#[repr(C)]
struct SyncMergeData {
    name: [u8; 32],
    fd2: c_int,
    fence: c_int,
    flags: u32,
    pad: u32,
}

#[derive(Debug)]
pub enum DmabufSyncFileExport {
    SyncFile(OwnedFd),
    Signaled,
    Unsupported,
}

#[must_use]
pub(crate) fn is_sync_file_ioctl_unsupported(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::ENOTTY | libc::ENOSYS))
}

fn warn_export_unsupported_once(err: &io::Error) {
    if !WARNED_EXPORT_UNSUPPORTED.swap(true, Ordering::Relaxed) {
        warn!(
            error = %err,
            "DMA_BUF_IOCTL_EXPORT_SYNC_FILE unsupported on this kernel; falling back without implicit sync_file export"
        );
    }
}

fn warn_import_unsupported_once(err: &io::Error) {
    if !WARNED_IMPORT_UNSUPPORTED.swap(true, Ordering::Relaxed) {
        warn!(
            error = %err,
            "DMA_BUF_IOCTL_IMPORT_SYNC_FILE unsupported on this kernel; holding wl_buffer.release until fence signals"
        );
    }
}

trait SyncFileOps {
    fn fd_identity(&self, fd: BorrowedFd<'_>) -> Option<(u64, u64)>;
    fn export(&self, dmabuf_fd: BorrowedFd<'_>, flags: u32) -> io::Result<Option<OwnedFd>>;
    fn import(
        &self,
        dmabuf_fd: BorrowedFd<'_>,
        sync_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<()>;
    fn merge(&self, a: BorrowedFd<'_>, b: BorrowedFd<'_>) -> io::Result<OwnedFd>;
}

struct LinuxSyncFileOps;

impl SyncFileOps for LinuxSyncFileOps {
    fn fd_identity(&self, fd: BorrowedFd<'_>) -> Option<(u64, u64)> {
        sys_fd_identity(fd)
    }

    fn export(&self, dmabuf_fd: BorrowedFd<'_>, flags: u32) -> io::Result<Option<OwnedFd>> {
        sys_export_dmabuf_sync_file(dmabuf_fd, flags)
    }

    fn import(
        &self,
        dmabuf_fd: BorrowedFd<'_>,
        sync_fd: BorrowedFd<'_>,
        flags: u32,
    ) -> io::Result<()> {
        sys_import_dmabuf_sync_file(dmabuf_fd, sync_fd, flags)
    }

    fn merge(&self, a: BorrowedFd<'_>, b: BorrowedFd<'_>) -> io::Result<OwnedFd> {
        sys_merge_sync_files(a, b)
    }
}

#[expect(
    unsafe_code,
    reason = "querying dma-buf inode identity to deduplicate multi-plane BOs requires unsafe libc::fstat"
)]
fn sys_fd_identity(fd: BorrowedFd<'_>) -> Option<(u64, u64)> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is a valid borrowed descriptor and `stat` is a writable stack allocation.
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `libc::fstat` returned 0, so `stat` is fully initialized.
    let stat = unsafe { stat.assume_init() };
    Some((stat.st_dev, stat.st_ino))
}

fn retry_eintr(mut call: impl FnMut() -> c_int) -> io::Result<()> {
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
    reason = "DMA_BUF_IOCTL_EXPORT_SYNC_FILE requires unsafe libc::ioctl and OwnedFd::from_raw_fd for the returned sync_file fd"
)]
fn sys_export_dmabuf_sync_file(
    dmabuf_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<Option<OwnedFd>> {
    let mut req = DmaBufSyncFile { flags, fd: -1 };
    // SAFETY: `dmabuf_fd` is a valid borrowed descriptor and `req` matches the kernel ABI for
    // `struct dma_buf_export_sync_file` on stack for the duration of the ioctl.
    retry_eintr(|| unsafe {
        libc::ioctl(
            dmabuf_fd.as_raw_fd(),
            DMA_BUF_IOCTL_EXPORT_SYNC_FILE,
            &mut req,
        )
    })?;
    classify_exported_fd(req.fd)
}

#[expect(
    unsafe_code,
    reason = "wrapping a freshly returned sync_file descriptor from DMA_BUF_IOCTL_EXPORT_SYNC_FILE requires unsafe OwnedFd::from_raw_fd"
)]
fn classify_exported_fd(raw_fd: c_int) -> io::Result<Option<OwnedFd>> {
    if raw_fd == -1 {
        return Ok(None);
    }
    if raw_fd < -1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("DMA_BUF_IOCTL_EXPORT_SYNC_FILE returned invalid fd {raw_fd}"),
        ));
    }
    // SAFETY: `raw_fd` is a non-negative, freshly created caller-owned fd returned by the kernel.
    Ok(Some(unsafe { OwnedFd::from_raw_fd(raw_fd) }))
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
    // SAFETY: `dmabuf_fd` and `sync_fd` are valid borrowed descriptors; `IMPORT_SYNC_FILE` only
    // reads `req` without taking ownership of `sync_fd`.
    retry_eintr(|| unsafe {
        libc::ioctl(dmabuf_fd.as_raw_fd(), DMA_BUF_IOCTL_IMPORT_SYNC_FILE, &req)
    })
}

#[expect(
    unsafe_code,
    reason = "SYNC_IOC_MERGE requires unsafe libc::ioctl and OwnedFd::from_raw_fd for the merged sync_file fd"
)]
fn sys_merge_sync_files(a: BorrowedFd<'_>, b: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    let mut name = [0_u8; 32];
    let label = b"kylver-dmabuf-sync";
    name[..label.len()].copy_from_slice(label);
    let mut req = SyncMergeData {
        name,
        fd2: b.as_raw_fd(),
        fence: -1,
        flags: 0,
        pad: 0,
    };
    // SAFETY: `a` and `b` are valid borrowed descriptors and `req` matches the kernel ABI for
    // `struct sync_merge_data` on stack for the duration of the ioctl.
    retry_eintr(|| unsafe { libc::ioctl(a.as_raw_fd(), SYNC_IOC_MERGE, &mut req) })?;
    if req.fence < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("SYNC_IOC_MERGE returned invalid fd {}", req.fence),
        ));
    }
    // SAFETY: `req.fence` is a non-negative, freshly created caller-owned fd returned by the kernel.
    Ok(unsafe { OwnedFd::from_raw_fd(req.fence) })
}

fn dedup_plane_fds<'a>(
    ops: &impl SyncFileOps,
    plane_fds: &[BorrowedFd<'a>],
) -> Vec<BorrowedFd<'a>> {
    let mut seen_ids = Vec::with_capacity(plane_fds.len());
    let mut unique = Vec::with_capacity(plane_fds.len());
    for &fd in plane_fds {
        if let Some(id) = ops.fd_identity(fd) {
            if seen_ids.contains(&id) {
                continue;
            }
            seen_ids.push(id);
        }
        unique.push(fd);
    }
    unique
}

fn export_planes_with_ops(
    ops: &impl SyncFileOps,
    plane_fds: &[BorrowedFd<'_>],
    flags: u32,
) -> io::Result<DmabufSyncFileExport> {
    let unique_fds = dedup_plane_fds(ops, plane_fds);
    let mut merged: Option<OwnedFd> = None;

    for fd in unique_fds {
        let exported = match ops.export(fd, flags) {
            Ok(opt) => opt,
            Err(err) if is_sync_file_ioctl_unsupported(&err) => {
                warn_export_unsupported_once(&err);
                return Ok(merged.map_or(
                    DmabufSyncFileExport::Unsupported,
                    DmabufSyncFileExport::SyncFile,
                ));
            }
            Err(err) => return Err(err),
        };
        let Some(next_fd) = exported else {
            continue;
        };
        merged = match merged {
            None => Some(next_fd),
            Some(prev_fd) => Some(ops.merge(prev_fd.as_fd(), next_fd.as_fd())?),
        };
    }

    Ok(merged.map_or(
        DmabufSyncFileExport::Signaled,
        DmabufSyncFileExport::SyncFile,
    ))
}

fn import_planes_with_ops(
    ops: &impl SyncFileOps,
    plane_fds: &[BorrowedFd<'_>],
    sync_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<bool> {
    let unique_fds = dedup_plane_fds(ops, plane_fds);
    if unique_fds.is_empty() {
        return Ok(false);
    }
    for fd in unique_fds {
        match ops.import(fd, sync_fd, flags) {
            Ok(()) => {}
            Err(err) if is_sync_file_ioctl_unsupported(&err) => {
                warn_import_unsupported_once(&err);
                return Ok(false);
            }
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

pub fn export_dmabuf_sync_file(
    dmabuf_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<DmabufSyncFileExport> {
    export_planes_with_ops(&LinuxSyncFileOps, &[dmabuf_fd], flags)
}

pub fn export_dmabuf_planes_sync_file(
    plane_fds: &[BorrowedFd<'_>],
    flags: u32,
) -> io::Result<DmabufSyncFileExport> {
    export_planes_with_ops(&LinuxSyncFileOps, plane_fds, flags)
}

pub fn import_dmabuf_sync_file(
    dmabuf_fd: BorrowedFd<'_>,
    sync_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<bool> {
    import_planes_with_ops(&LinuxSyncFileOps, &[dmabuf_fd], sync_fd, flags)
}

pub fn import_dmabuf_planes_sync_file(
    plane_fds: &[BorrowedFd<'_>],
    sync_fd: BorrowedFd<'_>,
    flags: u32,
) -> io::Result<bool> {
    import_planes_with_ops(&LinuxSyncFileOps, plane_fds, sync_fd, flags)
}

pub fn merge_sync_files(a: BorrowedFd<'_>, b: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    sys_merge_sync_files(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        collections::{HashMap, VecDeque},
        os::fd::AsFd,
    };

    fn dummy_fd() -> OwnedFd {
        smithay::reexports::rustix::pipe::pipe()
            .expect("create pipe")
            .0
    }

    struct MockSyncFileOps {
        identities: HashMap<c_int, Option<(u64, u64)>>,
        export_results: RefCell<VecDeque<io::Result<Option<OwnedFd>>>>,
        import_results: RefCell<VecDeque<io::Result<()>>>,
        merge_results: RefCell<VecDeque<io::Result<OwnedFd>>>,
        exported_calls: RefCell<Vec<(c_int, u32)>>,
        imported_calls: RefCell<Vec<(c_int, c_int, u32)>>,
        merge_calls: RefCell<usize>,
    }

    impl MockSyncFileOps {
        fn new() -> Self {
            Self {
                identities: HashMap::new(),
                export_results: RefCell::new(VecDeque::new()),
                import_results: RefCell::new(VecDeque::new()),
                merge_results: RefCell::new(VecDeque::new()),
                exported_calls: RefCell::new(Vec::new()),
                imported_calls: RefCell::new(Vec::new()),
                merge_calls: RefCell::new(0),
            }
        }
    }

    impl SyncFileOps for MockSyncFileOps {
        fn fd_identity(&self, fd: BorrowedFd<'_>) -> Option<(u64, u64)> {
            self.identities.get(&fd.as_raw_fd()).copied().flatten()
        }

        fn export(&self, dmabuf_fd: BorrowedFd<'_>, flags: u32) -> io::Result<Option<OwnedFd>> {
            self.exported_calls
                .borrow_mut()
                .push((dmabuf_fd.as_raw_fd(), flags));
            self.export_results
                .borrow_mut()
                .pop_front()
                .unwrap_or(Ok(None))
        }

        fn import(
            &self,
            dmabuf_fd: BorrowedFd<'_>,
            sync_fd: BorrowedFd<'_>,
            flags: u32,
        ) -> io::Result<()> {
            self.imported_calls.borrow_mut().push((
                dmabuf_fd.as_raw_fd(),
                sync_fd.as_raw_fd(),
                flags,
            ));
            self.import_results
                .borrow_mut()
                .pop_front()
                .unwrap_or(Ok(()))
        }

        fn merge(&self, _a: BorrowedFd<'_>, _b: BorrowedFd<'_>) -> io::Result<OwnedFd> {
            *self.merge_calls.borrow_mut() += 1;
            self.merge_results
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Ok(dummy_fd()))
        }
    }

    #[test]
    fn ioctl_abi_constants_and_struct_sizes_match_linux_headers() {
        assert_eq!(DMA_BUF_SYNC_READ, 1);
        assert_eq!(DMA_BUF_SYNC_WRITE, 2);
        assert_eq!(DMA_BUF_IOCTL_EXPORT_SYNC_FILE, 0xc008_6202);
        assert_eq!(DMA_BUF_IOCTL_IMPORT_SYNC_FILE, 0x4008_6203);
        assert_eq!(SYNC_IOC_MERGE, 0xc030_3e03);
        assert_eq!(std::mem::size_of::<DmaBufSyncFile>(), 8);
        assert_eq!(std::mem::size_of::<SyncMergeData>(), 48);
    }

    #[test]
    fn classify_exported_fd_handles_signaled_and_invalid_values() {
        assert!(
            classify_exported_fd(-1)
                .expect("minus one is signaled")
                .is_none()
        );
        assert!(classify_exported_fd(-2).is_err());
        assert!(classify_exported_fd(i32::MIN).is_err());
    }

    #[test]
    fn export_deduplicates_shared_bo_and_merges_disjoint_planes() {
        let p0 = dummy_fd();
        let p1 = dummy_fd();
        let p2 = dummy_fd();

        let mut ops = MockSyncFileOps::new();
        ops.identities.insert(p0.as_raw_fd(), Some((1, 100)));
        ops.identities.insert(p1.as_raw_fd(), Some((1, 100)));
        ops.identities.insert(p2.as_raw_fd(), Some((1, 200)));
        ops.export_results
            .borrow_mut()
            .push_back(Ok(Some(dummy_fd())));
        ops.export_results
            .borrow_mut()
            .push_back(Ok(Some(dummy_fd())));
        ops.merge_results.borrow_mut().push_back(Ok(dummy_fd()));

        let res = export_planes_with_ops(
            &ops,
            &[p0.as_fd(), p1.as_fd(), p2.as_fd()],
            DMA_BUF_SYNC_READ,
        )
        .expect("export and merge");

        assert!(matches!(res, DmabufSyncFileExport::SyncFile(_)));
        assert_eq!(ops.exported_calls.borrow().len(), 2);
        assert_eq!(*ops.merge_calls.borrow(), 1);
    }

    #[test]
    fn export_keeps_unknown_identity_fds_and_returns_signaled_when_empty() {
        let p0 = dummy_fd();
        let p1 = dummy_fd();

        let mut ops = MockSyncFileOps::new();
        ops.identities.insert(p0.as_raw_fd(), None);
        ops.identities.insert(p1.as_raw_fd(), None);
        ops.export_results.borrow_mut().push_back(Ok(None));
        ops.export_results.borrow_mut().push_back(Ok(None));

        let res = export_planes_with_ops(&ops, &[p0.as_fd(), p1.as_fd()], DMA_BUF_SYNC_READ)
            .expect("export signaled");

        assert!(matches!(res, DmabufSyncFileExport::Signaled));
        assert_eq!(ops.exported_calls.borrow().len(), 2);
        assert_eq!(*ops.merge_calls.borrow(), 0);
    }

    #[test]
    fn export_and_import_handle_enotty_and_enosys_as_unsupported() {
        let bo = dummy_fd();
        let sync_fd = dummy_fd();

        for errno in [libc::ENOTTY, libc::ENOSYS] {
            let mut ops = MockSyncFileOps::new();
            ops.identities.insert(bo.as_raw_fd(), Some((1, 42)));
            ops.export_results
                .borrow_mut()
                .push_back(Err(io::Error::from_raw_os_error(errno)));
            let exported = export_planes_with_ops(&ops, &[bo.as_fd()], DMA_BUF_SYNC_READ)
                .expect("unsupported export degrades cleanly");
            assert!(matches!(exported, DmabufSyncFileExport::Unsupported));

            ops.import_results
                .borrow_mut()
                .push_back(Err(io::Error::from_raw_os_error(errno)));
            let imported =
                import_planes_with_ops(&ops, &[bo.as_fd()], sync_fd.as_fd(), DMA_BUF_SYNC_READ)
                    .expect("unsupported import degrades cleanly");
            assert!(!imported);
        }
    }

    #[test]
    fn export_propagates_merge_error_and_non_unsupported_ioctl_errors() {
        let p0 = dummy_fd();
        let p1 = dummy_fd();

        let mut ops = MockSyncFileOps::new();
        ops.identities.insert(p0.as_raw_fd(), Some((1, 1)));
        ops.identities.insert(p1.as_raw_fd(), Some((1, 2)));
        ops.export_results
            .borrow_mut()
            .push_back(Ok(Some(dummy_fd())));
        ops.export_results
            .borrow_mut()
            .push_back(Ok(Some(dummy_fd())));
        ops.merge_results
            .borrow_mut()
            .push_back(Err(io::Error::from_raw_os_error(libc::EINVAL)));

        assert!(
            export_planes_with_ops(&ops, &[p0.as_fd(), p1.as_fd()], DMA_BUF_SYNC_READ).is_err()
        );

        let mut err_ops = MockSyncFileOps::new();
        err_ops.identities.insert(p0.as_raw_fd(), Some((1, 1)));
        err_ops
            .export_results
            .borrow_mut()
            .push_back(Err(io::Error::from_raw_os_error(libc::EBADF)));
        assert!(export_planes_with_ops(&err_ops, &[p0.as_fd()], DMA_BUF_SYNC_READ).is_err());
    }

    #[test]
    fn import_deduplicates_shared_bo_and_returns_false_for_empty_planes() {
        let p0 = dummy_fd();
        let p1 = dummy_fd();
        let p2 = dummy_fd();
        let sync_fd = dummy_fd();

        let mut ops = MockSyncFileOps::new();
        ops.identities.insert(p0.as_raw_fd(), Some((2, 10)));
        ops.identities.insert(p1.as_raw_fd(), Some((2, 10)));
        ops.identities.insert(p2.as_raw_fd(), Some((2, 20)));

        assert!(
            !import_planes_with_ops(&ops, &[], sync_fd.as_fd(), DMA_BUF_SYNC_READ)
                .expect("empty import")
        );
        assert!(
            import_planes_with_ops(
                &ops,
                &[p0.as_fd(), p1.as_fd(), p2.as_fd()],
                sync_fd.as_fd(),
                DMA_BUF_SYNC_READ
            )
            .expect("deduplicated import")
        );
        assert_eq!(ops.imported_calls.borrow().len(), 2);
    }

    #[test]
    fn export_preserves_prior_fence_when_later_plane_returns_unsupported() {
        let p0 = dummy_fd();
        let p1 = dummy_fd();

        for errno in [libc::ENOTTY, libc::ENOSYS] {
            let mut ops = MockSyncFileOps::new();
            ops.identities.insert(p0.as_raw_fd(), Some((3, 1)));
            ops.identities.insert(p1.as_raw_fd(), Some((3, 2)));
            ops.export_results
                .borrow_mut()
                .push_back(Ok(Some(dummy_fd())));
            ops.export_results
                .borrow_mut()
                .push_back(Err(io::Error::from_raw_os_error(errno)));

            let res = export_planes_with_ops(&ops, &[p0.as_fd(), p1.as_fd()], DMA_BUF_SYNC_READ)
                .expect("later unsupported plane must preserve earlier fence");
            assert!(matches!(res, DmabufSyncFileExport::SyncFile(_)));
            assert_eq!(*ops.merge_calls.borrow(), 0);
        }
    }

    #[expect(
        unsafe_code,
        reason = "simulating EINTR/EINVAL errno in unit test requires unsafe libc::__errno_location"
    )]
    fn set_test_errno(errno: c_int) {
        // SAFETY: libc::__errno_location returns a valid thread-local mutable pointer on Linux.
        let ptr = unsafe { libc::__errno_location() };
        // SAFETY: `ptr` points to this thread's writable `c_int` errno slot.
        unsafe { *ptr = errno };
    }

    #[test]
    fn retry_eintr_retries_until_success_or_non_eintr_error() {
        let mut attempts = 0_usize;
        retry_eintr(|| {
            attempts += 1;
            if attempts < 3 {
                set_test_errno(libc::EINTR);
                -1
            } else {
                0
            }
        })
        .expect("should retry EINTR and succeed");
        assert_eq!(attempts, 3);

        let err = retry_eintr(|| {
            set_test_errno(libc::EINVAL);
            -1
        })
        .expect_err("non-EINTR must return error immediately");
        assert_eq!(err.raw_os_error(), Some(libc::EINVAL));
    }

    #[test]
    fn import_on_non_dmabuf_fd_returns_error_or_unsupported_without_leaking() {
        let pipe_fd = dummy_fd();
        let sync_fd = dummy_fd();
        let exported = export_dmabuf_sync_file(pipe_fd.as_fd(), DMA_BUF_SYNC_READ);
        assert!(
            matches!(exported, Ok(DmabufSyncFileExport::Unsupported) | Err(_)),
            "pipe fd must not succeed as a dma-buf sync_file export"
        );
        let imported = import_dmabuf_sync_file(pipe_fd.as_fd(), sync_fd.as_fd(), DMA_BUF_SYNC_READ);
        assert!(
            matches!(imported, Ok(false) | Err(_)),
            "pipe fd must not succeed as a dma-buf sync_file import"
        );
    }
}
