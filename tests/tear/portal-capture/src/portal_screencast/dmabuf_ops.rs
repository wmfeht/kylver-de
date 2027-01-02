// SPDX-License-Identifier: MIT

use std::{
    io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

use kylver_portal::{
    dmabuf_pool::{
        BufferAllocationKind, DMA_BUF_SYNC_READ, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
        DRM_FORMAT_XRGB8888, DmabufDescriptor, DmabufFormatOffer, DmabufPlane,
        DmabufSyncFileExport, PixelFormat, PoolError, ShmBufferPool, SyncOps, TimelineCursor,
        compute_frame_geometry, decode_dmabuf_dev_t, decode_dmabuf_modifiers,
        export_dmabuf_sync_file_with_ops, import_dmabuf_sync_file_with_ops, intersect_modifiers,
        select_capture_format, syncobj_create_with_ops, syncobj_destroy_with_ops,
        syncobj_timeline_signal_with_ops,
    },
    wayland_capture::{combine_presentation_time_ns, compute_aspect_fit_dimensions},
};
use rustix::fs::MemfdFlags;
use wayland_client::protocol::wl_shm;

use super::actions::{DmabufCase, SyncStepSpec};

struct MockSyncOps {
    unsupported: bool,
}

impl MockSyncOps {
    fn check_supported(&self) -> io::Result<()> {
        if self.unsupported {
            return Err(io::Error::from_raw_os_error(
                rustix::io::Errno::NOTTY.raw_os_error(),
            ));
        }
        Ok(())
    }
}

macro_rules! impl_mock_sync_ops {
    ($target:ty) => {
        impl SyncOps for $target {
            fn export_dmabuf_sync_file(
                &self,
                _: BorrowedFd<'_>,
                _: u32,
            ) -> io::Result<Option<OwnedFd>> {
                self.check_supported()?;
                Ok(None)
            }

            fn import_dmabuf_sync_file(
                &self,
                _: BorrowedFd<'_>,
                _: BorrowedFd<'_>,
                _: u32,
            ) -> io::Result<()> {
                self.check_supported()
            }

            fn syncobj_create(&self, _: BorrowedFd<'_>, _: u32) -> io::Result<u32> {
                Ok(7)
            }

            fn syncobj_destroy(&self, _: BorrowedFd<'_>, _: u32) -> io::Result<()> {
                Ok(())
            }

            fn syncobj_handle_to_fd(
                &self,
                _: BorrowedFd<'_>,
                _: u32,
                _: u32,
            ) -> io::Result<OwnedFd> {
                rustix::fs::memfd_create("mock-sync", MemfdFlags::CLOEXEC).map_err(io::Error::from)
            }

            fn syncobj_fd_to_handle(
                &self,
                _: BorrowedFd<'_>,
                _: BorrowedFd<'_>,
                _: u32,
            ) -> io::Result<u32> {
                Ok(8)
            }

            fn syncobj_transfer(
                &self,
                _: BorrowedFd<'_>,
                _: u32,
                _: u64,
                _: u32,
                _: u64,
                _: u32,
            ) -> io::Result<()> {
                Ok(())
            }

            fn syncobj_timeline_signal(&self, _: BorrowedFd<'_>, _: u32, _: u64) -> io::Result<()> {
                Ok(())
            }

            fn syncobj_eventfd(
                &self,
                _: BorrowedFd<'_>,
                _: u32,
                _: u64,
                _: BorrowedFd<'_>,
                _: u32,
            ) -> io::Result<()> {
                Ok(())
            }
        }
    };
}

impl_mock_sync_ops!(MockSyncOps);

struct PlaneSpec {
    plane_idx: u32,
    stride: u32,
}

pub struct DmabufOps {
    timeline: TimelineCursor,
    dummy_fd: OwnedFd,
}

impl DmabufOps {
    pub fn new() -> Result<Self, String> {
        let dummy_fd = rustix::fs::memfd_create("kylver-tear-dmabuf-mock", MemfdFlags::CLOEXEC)
            .map_err(|e| format!("memfd_create failed: {e}"))?;
        Ok(Self {
            timeline: TimelineCursor::new(0),
            dummy_fd,
        })
    }

    fn dup_fd(&self) -> Result<OwnedFd, (String, String)> {
        self.dummy_fd
            .try_clone()
            .map_err(|e| ("dup-fd".to_owned(), e.to_string()))
    }

    fn plane(&self, spec: PlaneSpec) -> Result<DmabufPlane, (String, String)> {
        Ok(DmabufPlane {
            fd: self.dup_fd()?,
            plane_idx: spec.plane_idx,
            offset: 0,
            stride: spec.stride,
        })
    }

    pub fn validate_dmabuf(&self, case: DmabufCase) -> Result<(), (String, String)> {
        let (desc, should_succeed) = self.build_descriptor(case)?;
        let res = desc.validate();
        if res.is_ok() != should_succeed {
            return Err((
                "dmabuf-validate-mismatch".to_owned(),
                format!("case {case:?}: expected ok={should_succeed}, got {res:?}"),
            ));
        }
        verify_dmabuf_format_selection()
    }

    fn build_descriptor(
        &self,
        case: DmabufCase,
    ) -> Result<(DmabufDescriptor, bool), (String, String)> {
        let make = |size: (u32, u32), format, modifier, planes| DmabufDescriptor {
            width: size.0,
            height: size.1,
            format,
            modifier,
            planes,
        };
        let xrgb = PixelFormat::Xrgb8888;
        let lin = DRM_FORMAT_MOD_LINEAR;
        let tiled = 0x0300_0000_0060_6014;
        let p = |plane_idx, stride| PlaneSpec { plane_idx, stride };
        match case {
            DmabufCase::ValidLinear => Ok((
                make((320, 240), xrgb, lin, vec![self.plane(p(0, 1280))?]),
                true,
            )),
            DmabufCase::ValidTiledSmallStride => Ok((
                make((320, 240), xrgb, tiled, vec![self.plane(p(0, 64))?]),
                true,
            )),
            DmabufCase::ZeroPlanes => Ok((make((320, 240), xrgb, lin, Vec::new()), false)),
            DmabufCase::TooManyPlanes => {
                let mut planes = Vec::with_capacity(5);
                for i in 0..5 {
                    planes.push(self.plane(p(i, 1280))?);
                }
                Ok((make((320, 240), xrgb, lin, planes), false))
            }
            DmabufCase::DuplicatePlaneIdx => Ok((
                make(
                    (320, 240),
                    xrgb,
                    lin,
                    vec![self.plane(p(0, 1280))?, self.plane(p(0, 1280))?],
                ),
                false,
            )),
            DmabufCase::LinearUnderStride => Ok((
                make((320, 240), xrgb, lin, vec![self.plane(p(0, 640))?]),
                false,
            )),
            DmabufCase::OddDimNv12 => Ok((
                make(
                    (321, 240),
                    PixelFormat::Nv12,
                    lin,
                    vec![self.plane(p(0, 321))?],
                ),
                false,
            )),
        }
    }

    pub fn sync_timeline_step(&mut self, spec: SyncStepSpec) -> Result<(), (String, String)> {
        if self.timeline.current() == 0 {
            verify_pool_and_timeline_bounds()?;
        }
        self.advance_timeline(&spec)?;
        self.exercise_sync_ops(&spec)?;
        verify_capture_math()
    }

    fn advance_timeline(&mut self, spec: &SyncStepSpec) -> Result<(), (String, String)> {
        let cur = self.timeline.current();
        if spec.non_monotonic {
            if !matches!(
                self.timeline.advance_to(cur),
                Err(PoolError::NonMonotonicTimelinePoint { .. })
            ) {
                return Err((
                    "timeline-non-monotonic-accepted".to_owned(),
                    "TimelineCursor::advance_to accepted non-monotonic point".to_owned(),
                ));
            }
            return Ok(());
        }
        let next = self
            .timeline
            .next_point()
            .map_err(|e| ("timeline-next".to_owned(), e.to_string()))?;
        if next != cur + 1 {
            return Err((
                "timeline-increment".to_owned(),
                format!("expected next={}, got {next}", cur + 1),
            ));
        }
        Ok(())
    }

    fn exercise_sync_ops(&self, spec: &SyncStepSpec) -> Result<(), (String, String)> {
        let unsupported = spec.ioctl_unsupported;
        let ops = MockSyncOps { unsupported };
        let fd = self.dummy_fd.as_fd();
        let export = export_dmabuf_sync_file_with_ops(&ops, fd, DMA_BUF_SYNC_READ)
            .map_err(|e| ("export-sync".to_owned(), e.to_string()))?;
        let import_ok = import_dmabuf_sync_file_with_ops(&ops, fd, fd, DMA_BUF_SYNC_READ)
            .map_err(|e| ("import-sync".to_owned(), e.to_string()))?;
        let matches_mode = if unsupported {
            matches!(export, DmabufSyncFileExport::Unsupported) && !import_ok
        } else {
            matches!(export, DmabufSyncFileExport::Signaled) && import_ok
        };
        if !matches_mode {
            return Err((
                "sync-ioctl-handling".to_owned(),
                format!("unexpected sync ioctl result for unsupported={unsupported}"),
            ));
        }
        let Some(handle) = syncobj_create_with_ops(&ops, fd, 0)
            .map_err(|e| ("syncobj-create".to_owned(), e.to_string()))?
        else {
            return Err((
                "syncobj-create-none".to_owned(),
                "mock syncobj_create returned None".to_owned(),
            ));
        };
        syncobj_timeline_signal_with_ops(&ops, fd, handle, self.timeline.current())
            .map_err(|e| ("syncobj-signal".to_owned(), e.to_string()))?;
        let _ = syncobj_destroy_with_ops(&ops, fd, handle)
            .map_err(|e| ("syncobj-destroy".to_owned(), e.to_string()))?;
        Ok(())
    }
}

fn verify_dmabuf_format_selection() -> Result<(), (String, String)> {
    let sel = select_capture_format(
        640,
        480,
        &[DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID],
        }],
        &[DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        }],
        &[wl_shm::Format::Argb8888],
        true,
    )
    .map_err(|e| ("select-format".to_owned(), e.to_string()))?;
    if sel.allocation
        != (BufferAllocationKind::Dmabuf {
            modifier: DRM_FORMAT_MOD_LINEAR,
        })
    {
        return Err((
            "select-format-dmabuf".to_owned(),
            format!("unexpected selected allocation: {:?}", sel.allocation),
        ));
    }
    let helpers_ok = intersect_modifiers(&[1, 2, 3], &[3, 1]) == vec![1, 3]
        && decode_dmabuf_dev_t(&42_u64.to_ne_bytes()) == Some(42)
        && decode_dmabuf_modifiers(&7_u64.to_ne_bytes()) == vec![7]
        && compute_frame_geometry(0, 100, PixelFormat::Argb8888).is_err();
    if !helpers_ok {
        return Err((
            "dmabuf-helper-invariant".to_owned(),
            "dmabuf helper returned unexpected result".to_owned(),
        ));
    }
    Ok(())
}

fn verify_pool_and_timeline_bounds() -> Result<(), (String, String)> {
    let mut max_cursor = TimelineCursor::new(u64::MAX);
    if !matches!(
        max_cursor.next_point(),
        Err(PoolError::TimelinePointOverflow)
    ) {
        return Err((
            "timeline-overflow-accepted".to_owned(),
            "TimelineCursor::new(u64::MAX).next_point() did not overflow".to_owned(),
        ));
    }
    let invalid_accepted = ShmBufferPool::new(16, 16, PixelFormat::Argb8888, 0).is_ok()
        || ShmBufferPool::new(16, 16, PixelFormat::Argb8888, 9).is_ok()
        || PixelFormat::Nv12
            .convert_to_rgba8(&[0; 64], 4, 4, 4)
            .is_ok()
        || PixelFormat::Argb8888
            .convert_to_rgba8(&[0; 4], 4, 4, 16)
            .is_ok();
    if invalid_accepted {
        return Err((
            "pool-boundary-accepted".to_owned(),
            "ShmBufferPool or convert_to_rgba8 accepted invalid boundary input".to_owned(),
        ));
    }
    Ok(())
}

fn verify_capture_math() -> Result<(), (String, String)> {
    if combine_presentation_time_ns(0, 12, 345) != 12_000_000_345 {
        return Err((
            "presentation-time-ns".to_owned(),
            "unexpected presentation ns".to_owned(),
        ));
    }
    let (fit_w, fit_h) = compute_aspect_fit_dimensions(3840, 2160, 320, 180)
        .map_err(|e| ("aspect-fit".to_owned(), e.to_string()))?;
    let in_bounds = fit_w > 0 && fit_h > 0 && fit_w <= 320 && fit_h <= 180;
    if !in_bounds {
        return Err((
            "aspect-fit-bounds".to_owned(),
            format!("aspect fit out of bounds: {fit_w}x{fit_h}"),
        ));
    }
    Ok(())
}
