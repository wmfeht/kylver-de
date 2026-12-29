// SPDX-License-Identifier: MIT

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use kylver_gpu::{AcquireSyncHandle, ExplicitSyncPool, GpuError};
use smithay::{
    backend::{
        allocator::{
            Slot,
            dmabuf::{AsDmabuf, Dmabuf},
            gbm::GbmBuffer,
        },
        renderer::utils::{Buffer as RendererBuffer, RendererSurfaceStateUserData},
    },
    reexports::{calloop::LoopHandle, rustix::io::fcntl_dupfd_cloexec},
    wayland::{compositor::SurfaceData, dmabuf::get_dmabuf},
};
use tracing::{debug, warn};

use super::{explicit_sync::prepare_composited_acquire_waits, runtime::DrmRuntime};
use crate::syncobj::{
    DMA_BUF_SYNC_READ, DMA_BUF_SYNC_WRITE, DmabufSyncFileExport, PendingReleaseSync,
    PendingReleaseSyncQueue, SurfaceSyncPoints, export_dmabuf_planes_sync_file,
    import_dmabuf_planes_sync_file, poll_fd_ready,
};

const IMPLICIT_RELEASE_DUP_FALLBACK_WAIT_MS: u32 = 500;

#[derive(Debug)]
pub(super) struct ImplicitDmabufSync {
    pub(super) dmabuf: Dmabuf,
    pub(super) held_buffer: RendererBuffer,
}

#[derive(Debug, Default)]
pub(super) struct CompositedSyncBatch {
    pub(super) explicit: Vec<SurfaceSyncPoints>,
    pub(super) implicit: Vec<ImplicitDmabufSync>,
}

pub(super) fn extract_implicit_dmabuf_from_states(
    states: &SurfaceData,
) -> Option<ImplicitDmabufSync> {
    let data = states.data_map.get::<RendererSurfaceStateUserData>()?;
    let rs = data
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let held_buffer = rs.buffer()?.clone();
    let dmabuf = get_dmabuf(&held_buffer).ok()?.clone();
    Some(ImplicitDmabufSync {
        dmabuf,
        held_buffer,
    })
}

pub(super) fn prepare_batch_acquire_waits(
    explicit_sync: &mut ExplicitSyncPool,
    sync_batch: &CompositedSyncBatch,
) -> Result<Vec<AcquireSyncHandle>, GpuError> {
    let mut acquire_waits =
        match prepare_composited_acquire_waits(explicit_sync, &sync_batch.explicit) {
            Ok(waits) => waits,
            Err(GpuError::DeviceLost) => return Err(GpuError::DeviceLost),
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to import composited explicit-sync acquire waits; continuing frame"
                );
                Vec::new()
            }
        };
    if let Err(err) = append_implicit_dmabuf_acquire_waits(
        explicit_sync,
        &sync_batch.implicit,
        &mut acquire_waits,
    ) {
        if matches!(err, GpuError::DeviceLost) {
            return Err(GpuError::DeviceLost);
        }
        warn!(
            error = %err,
            "failed to import implicit DMA-BUF acquire waits; continuing frame"
        );
    }
    Ok(acquire_waits)
}

pub(super) fn append_implicit_dmabuf_acquire_waits(
    explicit_sync: &mut ExplicitSyncPool,
    implicit_dmabufs: &[ImplicitDmabufSync],
    waits: &mut Vec<AcquireSyncHandle>,
) -> Result<(), GpuError> {
    if implicit_dmabufs.is_empty() || !explicit_sync.is_explicit() {
        return Ok(());
    }

    for implicit in implicit_dmabufs {
        let exported = {
            let plane_fds: Vec<_> = implicit.dmabuf.handles().collect();
            export_dmabuf_planes_sync_file(&plane_fds, DMA_BUF_SYNC_READ)
        };
        let acquire_fd = match exported {
            Ok(DmabufSyncFileExport::SyncFile(fd)) => fd,
            Ok(DmabufSyncFileExport::Signaled | DmabufSyncFileExport::Unsupported) => continue,
            Err(err) => {
                debug!(
                    error = %err,
                    "failed to export implicit DMA-BUF acquire sync_file for composited frame"
                );
                continue;
            }
        };
        match explicit_sync.import_acquire_sync_fd(acquire_fd) {
            Ok(handle) if !handle.is_noop() => waits.push(handle),
            Ok(_) => {}
            Err(GpuError::DeviceLost) => {
                for handle in waits.drain(..) {
                    explicit_sync.cancel_acquire(handle);
                }
                return Err(GpuError::DeviceLost);
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to import implicit DMA-BUF acquire sync_file; skipping surface wait"
                );
            }
        }
    }
    Ok(())
}

fn hold_until_sync_fd_signals<D: 'static, T: Send + 'static>(
    loop_handle: &LoopHandle<'static, D>,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    held: T,
    master_fd: &OwnedFd,
) {
    let dup_fd = match fcntl_dupfd_cloexec(master_fd, 0) {
        Ok(fd) => fd,
        Err(err) => {
            warn!(
                error = %err,
                "failed to dup release SYNC_FD for implicit DMA-BUF fallback; polling before release"
            );
            match poll_fd_ready(
                master_fd.as_fd(),
                Some(IMPLICIT_RELEASE_DUP_FALLBACK_WAIT_MS),
            ) {
                Ok(true) => {}
                Ok(false) => warn!(
                    timeout_ms = IMPLICIT_RELEASE_DUP_FALLBACK_WAIT_MS,
                    "timed out polling release SYNC_FD after dup failure; releasing deferred buffer(s)"
                ),
                Err(poll_err) => warn!(
                    error = %poll_err,
                    "error polling release SYNC_FD after dup failure; releasing deferred buffer(s)"
                ),
            }
            drop(held);
            return;
        }
    };
    if matches!(poll_fd_ready(dup_fd.as_fd(), Some(0)), Ok(true)) {
        drop(held);
        return;
    }
    let pending = PendingReleaseSync::with_callback(dup_fd, move || {
        drop(held);
        Ok(())
    });
    if let Err(err) = loop_handle.insert_source(pending, |(), &mut (), _| Ok(())) {
        warn!(
            error = %err.error,
            "failed to register implicit DMA-BUF release fence in calloop; queueing for poll fallback"
        );
        pending_release_syncs.push(err.inserted);
    }
}

pub(super) fn attach_release_sync_fd_to_implicit_dmabufs(
    loop_handle: &LoopHandle<'static, DrmRuntime>,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    implicit_dmabufs: Vec<ImplicitDmabufSync>,
    master_fd: &OwnedFd,
) {
    let mut deferred = Vec::new();
    let mut iter = implicit_dmabufs.into_iter();
    while let Some(implicit) = iter.next() {
        let imported = {
            let plane_fds: Vec<_> = implicit.dmabuf.handles().collect();
            import_dmabuf_planes_sync_file(&plane_fds, master_fd.as_fd(), DMA_BUF_SYNC_READ)
        };
        match imported {
            Ok(true) => drop(implicit.held_buffer),
            Ok(false) => {
                deferred.push(implicit.held_buffer);
                deferred.extend(iter.map(|item| item.held_buffer));
                break;
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to import read release sync_file into client DMA-BUF; holding wl_buffer.release until fence signals"
                );
                deferred.push(implicit.held_buffer);
            }
        }
    }
    if !deferred.is_empty() {
        hold_until_sync_fd_signals(loop_handle, pending_release_syncs, deferred, master_fd);
    }
}

pub(super) fn import_scanout_slot_write_fence(
    gbm_slot: &Slot<GbmBuffer>,
    master_fd: BorrowedFd<'_>,
) -> bool {
    let dmabuf = match gbm_slot.export() {
        Ok(dmabuf) => dmabuf,
        Err(err) => {
            warn!(
                error = %err,
                "failed to export GBM scanout slot DMA-BUF for implicit write fence; falling back to CPU wait"
            );
            return false;
        }
    };
    let plane_fds: Vec<_> = dmabuf.handles().collect();
    match import_dmabuf_planes_sync_file(&plane_fds, master_fd, DMA_BUF_SYNC_WRITE) {
        Ok(imported) => imported,
        Err(err) => {
            warn!(
                error = %err,
                "failed to import render-completion sync_file onto GBM scanout slot; falling back to CPU wait"
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use smithay::reexports::{
        calloop::EventLoop,
        rustix::{io::write as rustix_write, pipe::pipe},
    };

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn hold_until_sync_fd_signals_defers_drop_until_calloop_readiness() {
        let mut event_loop: EventLoop<'static, ()> = EventLoop::try_new().expect("calloop");
        let mut queue = PendingReleaseSyncQueue::new();
        let (read_fd, write_fd) = pipe().expect("create pipe");
        let dropped = Arc::new(AtomicBool::new(false));

        hold_until_sync_fd_signals(
            &event_loop.handle(),
            &mut queue,
            DropFlag(Arc::clone(&dropped)),
            &read_fd,
        );
        assert!(queue.is_empty(), "calloop registration should succeed");
        event_loop
            .dispatch(Some(Duration::ZERO), &mut ())
            .expect("dispatch before signal");
        assert!(
            !dropped.load(Ordering::SeqCst),
            "held buffer must not be released before sync_file signals"
        );

        assert_eq!(rustix_write(&write_fd, &[1_u8]).expect("signal pipe"), 1);
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut ())
            .expect("dispatch after signal");
        assert!(
            dropped.load(Ordering::SeqCst),
            "held buffer must be released once calloop sees readable sync_file"
        );
    }

    #[test]
    fn hold_until_sync_fd_signals_drops_immediately_when_already_signaled() {
        let event_loop: EventLoop<'static, ()> = EventLoop::try_new().expect("calloop");
        let mut queue = PendingReleaseSyncQueue::new();
        let (read_fd, write_fd) = pipe().expect("create pipe");
        assert_eq!(rustix_write(&write_fd, &[1_u8]).expect("signal pipe"), 1);
        let dropped = Arc::new(AtomicBool::new(false));

        hold_until_sync_fd_signals(
            &event_loop.handle(),
            &mut queue,
            DropFlag(Arc::clone(&dropped)),
            &read_fd,
        );
        assert!(
            dropped.load(Ordering::SeqCst),
            "already-signaled sync_file must release immediately without registering calloop watch"
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn hold_until_sync_fd_signals_batches_multiple_deferred_buffers_in_one_watch() {
        let mut event_loop: EventLoop<'static, ()> = EventLoop::try_new().expect("calloop");
        let mut queue = PendingReleaseSyncQueue::new();
        let (read_fd, write_fd) = pipe().expect("create pipe");
        let dropped_a = Arc::new(AtomicBool::new(false));
        let dropped_b = Arc::new(AtomicBool::new(false));
        let deferred = vec![
            DropFlag(Arc::clone(&dropped_a)),
            DropFlag(Arc::clone(&dropped_b)),
        ];

        hold_until_sync_fd_signals(&event_loop.handle(), &mut queue, deferred, &read_fd);
        event_loop
            .dispatch(Some(Duration::ZERO), &mut ())
            .expect("dispatch before signal");
        assert!(!dropped_a.load(Ordering::SeqCst));
        assert!(!dropped_b.load(Ordering::SeqCst));

        assert_eq!(rustix_write(&write_fd, &[1_u8]).expect("signal pipe"), 1);
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut ())
            .expect("dispatch after signal");
        assert!(dropped_a.load(Ordering::SeqCst));
        assert!(dropped_b.load(Ordering::SeqCst));
    }
}
