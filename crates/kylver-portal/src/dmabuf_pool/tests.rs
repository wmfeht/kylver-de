// SPDX-License-Identifier: MIT

use std::{
    cell::RefCell,
    collections::VecDeque,
    fs, io,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use pipewire::spa::param::video::VideoFormat;
use rustix::fs::{SeekFrom, makedev, seek};
use wayland_client::{
    Connection, Proxy,
    protocol::{wl_buffer::WlBuffer, wl_shm, wl_shm_pool::WlShmPool},
};

use super::{
    AllocatedDmabuf, BufferAllocationKind, BufferSlotState, DEFAULT_POOL_SLOTS,
    DMA_BUF_IOCTL_EXPORT_SYNC_FILE, DMA_BUF_IOCTL_IMPORT_SYNC_FILE, DMA_BUF_SYNC_READ,
    DMA_BUF_SYNC_WRITE, DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12, DRM_FORMAT_P010,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, DRM_IOCTL_SYNCOBJ_CREATE,
    DRM_IOCTL_SYNCOBJ_DESTROY, DRM_IOCTL_SYNCOBJ_EVENTFD, DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE,
    DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD, DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL, DRM_IOCTL_SYNCOBJ_TRANSFER,
    DmabufAllocatorBackend, DmabufDescriptor, DmabufFormatOffer, DmabufPlane, DmabufSyncFileExport,
    ExternalSlotRegistry, FrameGeometry, MAX_DMABUF_PLANES, MAX_POOL_SLOTS, PixelFormat,
    PlaneGeometry, PoolError, PoolSlotCounts, ShmBufferPool, SyncOps, TimelineCursor,
    allocator::{GbmProbeOps, probe_modifier_with_ops},
    compute_frame_geometry, decode_dmabuf_dev_t, decode_dmabuf_modifiers, export_dmabuf_sync_file,
    export_dmabuf_sync_file_with_ops, import_dmabuf_sync_file, import_dmabuf_sync_file_with_ops,
    intersect_modifiers, plane_byte_size, resolve_render_node_in_dirs, select_capture_format,
    sync::{
        DmaBufSyncFile, DrmSyncobjCreate, DrmSyncobjDestroy, DrmSyncobjEventfd, DrmSyncobjHandle,
        DrmSyncobjTimelineArray, DrmSyncobjTransfer, classify_exported_fd, retry_eintr,
    },
    syncobj_create, syncobj_create_with_ops, syncobj_destroy_with_ops, syncobj_eventfd_with_ops,
    syncobj_fd_to_handle_with_ops, syncobj_handle_to_fd_with_ops, syncobj_timeline_signal_with_ops,
    syncobj_transfer_with_ops,
};

#[test]
fn fourcc_spa_and_wl_shm_round_trips() {
    let cases = [
        (
            PixelFormat::Xrgb8888,
            DRM_FORMAT_XRGB8888,
            wl_shm::Format::Xrgb8888,
            VideoFormat::BGRx,
        ),
        (
            PixelFormat::Argb8888,
            DRM_FORMAT_ARGB8888,
            wl_shm::Format::Argb8888,
            VideoFormat::BGRA,
        ),
        (
            PixelFormat::Xbgr8888,
            DRM_FORMAT_XBGR8888,
            wl_shm::Format::Xbgr8888,
            VideoFormat::RGBx,
        ),
        (
            PixelFormat::Abgr8888,
            DRM_FORMAT_ABGR8888,
            wl_shm::Format::Abgr8888,
            VideoFormat::RGBA,
        ),
    ];

    for (fmt, fourcc, wl_fmt, spa_fmt) in cases {
        assert_fourcc(fmt, fourcc);
        assert_shm(fmt, wl_fmt);
        assert_eq!(fmt.to_spa_video_format(), spa_fmt);
        assert_eq!(PixelFormat::from_spa_video_format(spa_fmt), Some(fmt));
    }

    assert_eq!(PixelFormat::from_fourcc(0x1234_5678), None);
    assert_eq!(PixelFormat::from_wl_shm(wl_shm::Format::Nv12), None);
    assert_eq!(PixelFormat::from_wl_shm(wl_shm::Format::P010), None);
    assert_eq!(PixelFormat::from_spa_video_format(VideoFormat::YUY2), None);
}

fn assert_fourcc(fmt: PixelFormat, fourcc: u32) {
    assert_eq!(fmt.to_fourcc(), fourcc);
    assert_eq!(PixelFormat::from_fourcc(fourcc), Some(fmt));
}

fn assert_shm(fmt: PixelFormat, wl_fmt: wl_shm::Format) {
    assert_eq!(fmt.to_wl_shm(), wl_fmt);
    assert_eq!(PixelFormat::from_wl_shm(wl_fmt), Some(fmt));
}

#[test]
fn pixel_format_to_rgba8_swizzles_channels_correctly() {
    // 1x1 pixel with R=0x11, G=0x22, B=0x33, A=0x44
    let xrgb_bytes = [0x33, 0x22, 0x11, 0x00];
    assert_eq!(
        PixelFormat::Xrgb8888
            .convert_to_rgba8(&xrgb_bytes, 1, 1, 4)
            .expect("convert XRGB8888"),
        vec![0x11, 0x22, 0x33, 0xff]
    );

    let argb_bytes = [0x33, 0x22, 0x11, 0x44];
    assert_eq!(
        PixelFormat::Argb8888
            .convert_to_rgba8(&argb_bytes, 1, 1, 4)
            .expect("convert ARGB8888"),
        vec![0x11, 0x22, 0x33, 0x44]
    );

    let xbgr_bytes = [0x11, 0x22, 0x33, 0x00];
    assert_eq!(
        PixelFormat::Xbgr8888
            .convert_to_rgba8(&xbgr_bytes, 1, 1, 4)
            .expect("convert XBGR8888"),
        vec![0x11, 0x22, 0x33, 0xff]
    );

    let abgr_bytes = [0x11, 0x22, 0x33, 0x44];
    assert_eq!(
        PixelFormat::Abgr8888
            .convert_to_rgba8(&abgr_bytes, 1, 1, 4)
            .expect("convert ABGR8888"),
        vec![0x11, 0x22, 0x33, 0x44]
    );
}

#[test]
fn modifier_intersection_and_invalid_fallback() {
    const TILED_A: u64 = 0x0100_0000_0000_0001;
    const TILED_B: u64 = 0x0100_0000_0000_0002;

    // Concrete intersection preserves compositor preference order and deduplicates.
    let shared = intersect_modifiers(
        &[TILED_B, TILED_A, DRM_FORMAT_MOD_LINEAR, TILED_A],
        &[DRM_FORMAT_MOD_LINEAR, TILED_A, DRM_FORMAT_MOD_INVALID],
    );
    assert_eq!(shared, vec![TILED_A, DRM_FORMAT_MOD_LINEAR]);

    // Concrete modifiers take precedence over DRM_FORMAT_MOD_INVALID.
    let concrete_over_invalid = intersect_modifiers(
        &[DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR],
        &[DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR],
    );
    assert_eq!(concrete_over_invalid, vec![DRM_FORMAT_MOD_LINEAR]);

    // When no concrete modifier overlaps, both sides accepting INVALID yields INVALID.
    let invalid_fallback = intersect_modifiers(
        &[TILED_A, DRM_FORMAT_MOD_INVALID],
        &[TILED_B, DRM_FORMAT_MOD_INVALID],
    );
    assert_eq!(invalid_fallback, vec![DRM_FORMAT_MOD_INVALID]);

    // Empty modifier list also permits implicit modifier fallback if peer accepts it.
    assert_eq!(
        intersect_modifiers(&[], &[DRM_FORMAT_MOD_INVALID]),
        vec![DRM_FORMAT_MOD_INVALID]
    );

    // Disjoint concrete modifiers without INVALID produce an empty intersection (SHM fallback).
    assert!(intersect_modifiers(&[TILED_A], &[TILED_B]).is_empty());
}

#[test]
fn select_capture_format_prefers_dmabuf_and_falls_back_to_memfd() {
    const TILED: u64 = 0x0100_0000_0000_0007;

    let comp_dmabuf = vec![
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![TILED, DRM_FORMAT_MOD_LINEAR],
        },
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_ARGB8888,
            modifiers: vec![DRM_FORMAT_MOD_INVALID],
        },
    ];
    let cons_dmabuf = vec![
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_ARGB8888,
            modifiers: vec![DRM_FORMAT_MOD_INVALID],
        },
    ];
    let comp_shm = [wl_shm::Format::Argb8888, wl_shm::Format::Xrgb8888];

    // Prefers concrete DMA-BUF modifier when available.
    let selected = select_capture_format(1920, 1080, &comp_dmabuf, &cons_dmabuf, &comp_shm, true)
        .expect("select concrete DMA-BUF");
    assert_eq!(selected.format, PixelFormat::Xrgb8888);
    assert_eq!(
        selected.allocation,
        BufferAllocationKind::Dmabuf {
            modifier: DRM_FORMAT_MOD_LINEAR
        }
    );
    assert_eq!(selected.geometry.stride, 1920 * 4);

    // Disabling DMA-BUF (e.g. llvmpipe/headless) cleanly selects MemFd.
    let shm_only = select_capture_format(1920, 1080, &comp_dmabuf, &cons_dmabuf, &comp_shm, false)
        .expect("select MemFd when dmabuf disabled");
    assert_eq!(shm_only.format, PixelFormat::Xrgb8888);
    assert_eq!(shm_only.allocation, BufferAllocationKind::MemFd);

    // Incompatible DMA-BUF modifiers cleanly fall back to MemFd.
    let mismatched_cons = vec![DmabufFormatOffer {
        fourcc: DRM_FORMAT_XRGB8888,
        modifiers: vec![0xdead_beef],
    }];
    let fallback = select_capture_format(
        1280,
        720,
        &comp_dmabuf,
        &mismatched_cons,
        &[wl_shm::Format::Argb8888],
        true,
    )
    .expect("fall back to MemFd");
    assert_eq!(fallback.format, PixelFormat::Argb8888);
    assert_eq!(fallback.allocation, BufferAllocationKind::MemFd);
}

#[test]
fn concrete_modifier_outranks_implicit_even_on_a_less_preferred_format() {
    let offers = [
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_INVALID],
        },
        DmabufFormatOffer {
            fourcc: DRM_FORMAT_ARGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        },
    ];
    let selected =
        select_capture_format(32, 16, &offers, &offers, &[], true).expect("concrete DMA-BUF");
    assert_eq!(selected.format, PixelFormat::Argb8888);
    assert_eq!(
        selected.allocation,
        BufferAllocationKind::Dmabuf {
            modifier: DRM_FORMAT_MOD_LINEAR
        }
    );

    let implicit =
        select_capture_format(32, 16, &offers, &offers[..1], &[], true).expect("implicit DMA-BUF");
    assert_eq!(implicit.format, PixelFormat::Xrgb8888);
    assert_eq!(
        implicit.allocation,
        BufferAllocationKind::Dmabuf {
            modifier: DRM_FORMAT_MOD_INVALID
        }
    );
}

#[test]
fn format_negotiation_precedes_geometry_validation() {
    assert!(matches!(
        select_capture_format(0, 0, &[], &[], &[], true),
        Err(PoolError::NoCompatibleFormat)
    ));
    assert!(matches!(
        select_capture_format(0, 0, &[], &[], &[wl_shm::Format::Argb8888], true),
        Err(PoolError::InvalidGeometry { .. })
    ));
}

#[test]
fn checked_geometry_rejects_zero_and_stride_overflow() {
    assert!(matches!(
        compute_frame_geometry(0, 100, PixelFormat::Xrgb8888),
        Err(PoolError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        compute_frame_geometry(100, 0, PixelFormat::Xrgb8888),
        Err(PoolError::InvalidGeometry { .. })
    ));
    // width * 4 overflows u32
    assert_stride_overflow();
}

fn assert_stride_overflow() {
    assert!(matches!(
        compute_frame_geometry(u32::MAX / 2, 1, PixelFormat::Xrgb8888),
        Err(PoolError::ArithmeticOverflow { .. })
    ));
    // stride fits in u32 but exceeds i32::MAX
    assert!(matches!(
        compute_frame_geometry((i32::MAX as u32) / 4 + 1, 1, PixelFormat::Xrgb8888),
        Err(PoolError::ArithmeticOverflow { .. })
    ));
    // stride * height overflows i32::MAX
    assert!(matches!(
        compute_frame_geometry(65_536, 16_384, PixelFormat::Xrgb8888),
        Err(PoolError::ArithmeticOverflow { .. })
    ));
}

#[test]
fn memfd_shm_pool_allocation_borrow_return_and_resize_lifecycle() {
    let mut pool = ShmBufferPool::new_default(64, 32, PixelFormat::Argb8888)
        .expect("allocate 4-slot memfd pool");
    assert_eq!(pool.len(), DEFAULT_POOL_SLOTS);
    assert_eq!(DEFAULT_POOL_SLOTS, 4);
    assert_eq!(pool.generation(), 1);
    assert_eq!(pool.geometry().stride, 256);
    assert_eq!(pool.geometry().byte_size, 64 * 32 * 4);
    assert_eq!(pool.geometry().plane_count, 1);
    assert_all_free(&pool);

    // Acquire all 4 slots; 5th acquire must return None.
    let s0 = pool.acquire_for_capture().expect("slot 0");
    let s1 = pool.acquire_for_capture().expect("slot 1");
    let s2 = pool.acquire_for_capture().expect("slot 2");
    let s3 = pool.acquire_for_capture().expect("slot 3");
    assert_eq!((s0, s1, s2, s3), (0, 1, 2, 3));
    assert_eq!(pool.acquire_for_capture(), None);

    // Write BGRA pixels into slot 0 and verify dup_cloexec_fd + RGBA8 conversion.
    let mut bgra = vec![0_u8; pool.geometry().byte_size];
    bgra[0..4].copy_from_slice(&[0x10, 0x20, 0x30, 0xff]);
    pool.slot(s0)
        .expect("slot 0 ref")
        .write_bytes(&bgra)
        .expect("write slot 0");
    let dup_fd = pool
        .slot(s0)
        .expect("slot 0 ref")
        .dup_cloexec_fd()
        .expect("dup CLOEXEC fd");
    assert!(dup_fd.as_raw_fd() >= 0);

    let rgba = pool
        .slot(s0)
        .expect("slot 0 ref")
        .read_rgba8()
        .expect("read RGBA8");
    assert_eq!(&rgba[0..4], &[0x30, 0x20, 0x10, 0xff]);

    queue_and_release(&mut pool, s0);
    resize_pool(&mut pool);
}

fn assert_all_free(pool: &ShmBufferPool) {
    assert_eq!(
        pool.counts(),
        PoolSlotCounts {
            free: DEFAULT_POOL_SLOTS,
            capturing: 0,
            queued_in_pipewire: 0,
        }
    );
}

fn queue_and_release(pool: &mut ShmBufferPool, s0: usize) {
    // Transition slot 0: Capturing -> QueuedInPipeWire -> Free.
    pool.mark_queued_in_pipewire(s0)
        .expect("mark slot 0 queued");
    assert_eq!(
        pool.slot(s0).expect("slot 0").state(),
        BufferSlotState::QueuedInPipeWire
    );
    // Double transition to QueuedInPipeWire must fail.
    assert!(matches!(
        pool.mark_queued_in_pipewire(s0),
        Err(PoolError::InvalidSlotTransition { .. })
    ));

    pool.release_slot(s0).expect("release slot 0");
    assert_eq!(
        pool.counts(),
        PoolSlotCounts {
            free: 1,
            capturing: DEFAULT_POOL_SLOTS - 1,
            queued_in_pipewire: 0,
        }
    );
    // Releasing an already-free slot must fail.
    assert!(matches!(
        pool.release_slot(s0),
        Err(PoolError::InvalidSlotTransition { .. })
    ));
}

fn resize_pool(pool: &mut ShmBufferPool) {
    // Resize reallocates fresh slots and increments generation.
    pool.resize(128, 64, PixelFormat::Xrgb8888)
        .expect("resize pool");
    assert_eq!(pool.generation(), 2);
    assert_resized_layout(pool);
    assert_all_free(pool);

    // Invalid resize preserves existing pool state.
    assert!(pool.resize(0, 64, PixelFormat::Xrgb8888).is_err());
    assert_eq!(pool.generation(), 2);
    assert_eq!(pool.geometry().width, 128);
}

fn assert_resized_layout(pool: &ShmBufferPool) {
    assert_eq!(pool.geometry().width, 128);
    assert_eq!(pool.geometry().height, 64);
    assert_eq!(pool.geometry().stride, 512);
    assert_eq!(pool.format(), PixelFormat::Xrgb8888);
}

#[test]
fn rejects_invalid_pool_sizes() {
    // Invalid slot count rejected.
    assert!(matches!(
        ShmBufferPool::new(64, 64, PixelFormat::Xrgb8888, 0),
        Err(PoolError::InvalidSlotCount { requested: 0 })
    ));
    assert!(matches!(
        ShmBufferPool::new(64, 64, PixelFormat::Xrgb8888, MAX_POOL_SLOTS + 1),
        Err(PoolError::InvalidSlotCount { .. })
    ));
}

#[test]
fn decode_dmabuf_dev_t_and_modifiers() {
    let dev: u64 = 0x0000_0000_0000_e280;
    assert_eq!(decode_dmabuf_dev_t(&dev.to_ne_bytes()), Some(dev));
    let dev32: u32 = 0x0000_e280;
    assert_eq!(
        decode_dmabuf_dev_t(&dev32.to_ne_bytes()),
        Some(u64::from(dev32))
    );
    assert_eq!(decode_dmabuf_dev_t(&[1, 2, 3]), None);

    let mut mod_bytes = Vec::new();
    mod_bytes.extend_from_slice(&DRM_FORMAT_MOD_LINEAR.to_ne_bytes());
    mod_bytes.extend_from_slice(&DRM_FORMAT_MOD_INVALID.to_ne_bytes());
    assert_eq!(
        decode_dmabuf_modifiers(&mod_bytes),
        vec![DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID]
    );
}

#[test]
fn dmabuf_descriptor_validation_and_render_node_lookup() {
    use std::path::Path;

    use super::{DmabufDescriptor, resolve_render_node_in_dir};

    // Empty planes rejected.
    let empty = DmabufDescriptor {
        width: 64,
        height: 64,
        format: PixelFormat::Xrgb8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: Vec::new(),
    };
    assert!(matches!(
        empty.validate(),
        Err(PoolError::InvalidDmabufDescriptor(_))
    ));

    // Valid 1-plane descriptor backed by a real memfd.
    let pool = ShmBufferPool::new(64, 32, PixelFormat::Xrgb8888, 1).expect("temp fd pool");
    let fd = pool
        .slot(0)
        .expect("slot 0")
        .dup_cloexec_fd()
        .expect("dup fd");
    let valid = descriptor(vec![plane(fd, 256)]);
    let geom = valid.validate().expect("valid dmabuf descriptor");
    assert_eq!(geom.stride, 256);
    let dup = valid.dup_primary_plane_fd().expect("dup primary plane fd");
    assert!(dup.as_raw_fd() >= 0);

    // Stride smaller than row bytes rejected.
    let bad_stride = descriptor(vec![plane(dup, 128)]);
    assert!(matches!(
        bad_stride.validate(),
        Err(PoolError::InvalidDmabufDescriptor(_))
    ));

    // Duplicate plane_idx rejected.
    let fd_a = pool
        .slot(0)
        .expect("slot 0")
        .dup_cloexec_fd()
        .expect("dup a");
    let fd_b = pool
        .slot(0)
        .expect("slot 0")
        .dup_cloexec_fd()
        .expect("dup b");
    let dup_plane = descriptor(vec![plane(fd_a, 256), plane(fd_b, 256)]);
    assert!(matches!(
        dup_plane.validate(),
        Err(PoolError::InvalidDmabufDescriptor(_))
    ));

    // Stride exceeding i32::MAX rejected.
    let fd_ovf = pool
        .slot(0)
        .expect("slot 0")
        .dup_cloexec_fd()
        .expect("dup ovf");
    let huge_stride = descriptor(vec![plane(fd_ovf, (i32::MAX as u32) + 1)]);
    assert!(matches!(
        huge_stride.validate(),
        Err(PoolError::ArithmeticOverflow { .. })
    ));

    // Non-existent DRM directory returns None safely.
    assert_eq!(
        resolve_render_node_in_dir(Path::new("/nonexistent/kylver-dri-test"), 0x1234),
        None
    );
}

#[test]
fn padded_rows_skip_padding_and_reject_zero_height() {
    // Padded row stride (stride > width * 4) skips padding bytes cleanly, and height == 0 fails.
    let padded_2x2_xrgb = [
        // Row 0: 2 pixels + 4 bytes padding (stride = 12)
        0x33, 0x22, 0x11, 0x00, 0x66, 0x55, 0x44, 0x00, 0xde, 0xad, 0xbe, 0xef,
        // Row 1: 2 pixels + 4 bytes padding (stride = 12)
        0x99, 0x88, 0x77, 0x00, 0xcc, 0xbb, 0xaa, 0x00, 0xfe, 0xed, 0xfa, 0xce,
    ];
    assert_eq!(
        PixelFormat::Xrgb8888
            .convert_to_rgba8(&padded_2x2_xrgb, 2, 2, 12)
            .expect("convert padded XRGB8888"),
        vec![
            0x11, 0x22, 0x33, 0xff, 0x44, 0x55, 0x66, 0xff, 0x77, 0x88, 0x99, 0xff, 0xaa, 0xbb,
            0xcc, 0xff,
        ]
    );
    assert!(matches!(
        PixelFormat::Xrgb8888.convert_to_rgba8(&padded_2x2_xrgb, 2, 0, 8),
        Err(PoolError::InvalidGeometry { .. })
    ));
}

fn plane(fd: std::os::fd::OwnedFd, stride: u32) -> super::DmabufPlane {
    super::DmabufPlane {
        fd,
        plane_idx: 0,
        offset: 0,
        stride,
    }
}

fn descriptor(planes: Vec<super::DmabufPlane>) -> super::DmabufDescriptor {
    super::DmabufDescriptor {
        width: 64,
        height: 32,
        format: PixelFormat::Xrgb8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes,
    }
}

fn dummy_pipe_fd() -> OwnedFd {
    std::io::pipe().expect("create pipe").0.into()
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn hdr10_format_round_trips_and_classification() {
    let cases = [
        (
            PixelFormat::Xbgr2101010,
            DRM_FORMAT_XBGR2101010,
            wl_shm::Format::Xbgr2101010,
            VideoFormat::xBGR_210LE,
        ),
        (
            PixelFormat::Abgr2101010,
            DRM_FORMAT_ABGR2101010,
            wl_shm::Format::Abgr2101010,
            VideoFormat::ABGR_210LE,
        ),
    ];

    assert_eq!(
        PixelFormat::HDR_PREFERRED_ORDER,
        [
            PixelFormat::P010,
            PixelFormat::Xbgr2101010,
            PixelFormat::Abgr2101010,
        ]
    );
    for fmt in PixelFormat::PREFERRED_ORDER {
        assert!(!fmt.is_hdr());
        assert!(!fmt.is_planar_yuv());
        assert!(fmt.is_packed_rgb8());
        assert!(fmt.supports_dimensions(3, 5));
        assert_eq!(fmt.try_to_wl_shm(), Some(fmt.to_wl_shm()));
    }

    for (fmt, fourcc, wl_fmt, spa_fmt) in cases {
        assert!(fmt.is_hdr());
        assert!(!fmt.is_planar_yuv());
        assert!(!fmt.is_packed_rgb8());
        assert_eq!(fmt.plane_count(), 1);
        assert_fourcc(fmt, fourcc);
        assert_shm(fmt, wl_fmt);
        assert_eq!(fmt.try_to_wl_shm(), Some(wl_fmt));
        assert_eq!(fmt.to_spa_video_format(), spa_fmt);
        assert_eq!(PixelFormat::from_spa_video_format(spa_fmt), Some(fmt));
        assert_eq!(fmt.to_fourcc(), drm_fourcc_value(fmt));
    }
}

#[test]
fn planar_yuv_format_round_trips_geometry_and_conversion() {
    let cases = [
        (
            PixelFormat::Nv12,
            DRM_FORMAT_NV12,
            VideoFormat::NV12,
            false,
            1_u32,
        ),
        (
            PixelFormat::P010,
            DRM_FORMAT_P010,
            VideoFormat::P010_10LE,
            true,
            2_u32,
        ),
    ];

    for (fmt, fourcc, spa_fmt, expect_hdr, luma_bps) in cases {
        assert_fourcc(fmt, fourcc);
        assert_eq!(fmt.to_fourcc(), drm_fourcc_value(fmt));
        assert_eq!(fmt.to_spa_video_format(), spa_fmt);
        assert_eq!(PixelFormat::from_spa_video_format(spa_fmt), Some(fmt));
        assert_eq!(fmt.try_to_wl_shm(), None);
        assert_eq!(fmt.is_hdr(), expect_hdr);
        assert!(fmt.is_planar_yuv());
        assert!(!fmt.is_packed_rgb8());
        assert_eq!(fmt.plane_count(), 2);
        assert_eq!(fmt.bytes_per_pixel(), luma_bps);
        assert!(fmt.supports_dimensions(1920, 1080));
        assert!(!fmt.supports_dimensions(1921, 1080));
        assert!(!fmt.supports_dimensions(1920, 1081));
        assert!(!fmt.supports_dimensions(0, 1080));

        let geom = compute_frame_geometry(64, 32, fmt).expect("even planar geometry");
        let y_stride = 64 * luma_bps;
        let y_size = (y_stride * 32) as usize;
        let uv_size = (y_stride * 16) as usize;
        assert_eq!(geom.plane_count, 2);
        assert!(geom.is_multi_plane());
        assert_eq!(geom.stride, y_stride);
        assert_eq!(geom.byte_size, y_size + uv_size);
        assert_eq!(
            geom.plane(0),
            Some(PlaneGeometry {
                width: 64,
                height: 32,
                stride: y_stride,
                byte_size: y_size,
            })
        );
        assert_eq!(
            geom.plane(1),
            Some(PlaneGeometry {
                width: 32,
                height: 16,
                stride: y_stride,
                byte_size: uv_size,
            })
        );
        assert!(matches!(
            compute_frame_geometry(63, 32, fmt),
            Err(PoolError::InvalidGeometry { .. })
        ));
        assert!(matches!(
            compute_frame_geometry(64, 31, fmt),
            Err(PoolError::InvalidGeometry { .. })
        ));
    }
}

fn drm_fourcc_value(fmt: PixelFormat) -> u32 {
    drm_fourcc::DrmFourcc::try_from(fmt.to_fourcc()).expect("valid drm-fourcc") as u32
}

#[test]
fn convert_to_rgba8_rejects_hdr10_and_planar_formats() {
    let bytes = [0_u8; 16];
    for fmt in [
        PixelFormat::Xbgr2101010,
        PixelFormat::Abgr2101010,
        PixelFormat::Nv12,
        PixelFormat::P010,
    ] {
        assert!(matches!(
            fmt.convert_to_rgba8(&bytes, 2, 2, 8),
            Err(PoolError::UnsupportedCpuConversion { format }) if format == fmt
        ));
        let pool = ShmBufferPool::new(2, 2, fmt, 1).expect("non-rgb8 memfd pool");
        assert!(matches!(
            pool.slot(0).expect("slot 0").read_rgba8(),
            Err(PoolError::UnsupportedCpuConversion { format }) if format == fmt
        ));
    }
}

#[test]
fn multi_plane_frame_geometry_and_validation() {
    let y_plane = PlaneGeometry {
        width: 1920,
        height: 1080,
        stride: 1920,
        byte_size: 1920 * 1080,
    };
    let uv_plane = PlaneGeometry {
        width: 960,
        height: 540,
        stride: 1920,
        byte_size: 1920 * 540,
    };
    let geom =
        FrameGeometry::from_planes(1920, 1080, &[y_plane, uv_plane]).expect("multi-plane geometry");
    assert_eq!(geom.plane_count, 2);
    assert!(geom.is_multi_plane());
    assert_eq!(geom.active_planes(), &[y_plane, uv_plane]);
    assert_eq!(geom.plane(0), Some(y_plane));
    assert_eq!(geom.plane(1), Some(uv_plane));
    assert_eq!(geom.plane(2), None);
    assert_eq!(geom.byte_size_for_plane(1), Some(uv_plane.size()));
    assert_eq!(geom.size(), y_plane.byte_size + uv_plane.byte_size);
    assert_eq!(geom.stride, y_plane.stride);
    assert_eq!(uv_plane.stride_i32(), 1920);
    assert_eq!(uv_plane.byte_size_u32(), 1920 * 540);

    assert!(matches!(
        FrameGeometry::from_planes(64, 64, &[]),
        Err(PoolError::InvalidGeometry { .. })
    ));
    let too_many = [y_plane; MAX_DMABUF_PLANES + 1];
    assert!(matches!(
        FrameGeometry::from_planes(1920, 1080, &too_many),
        Err(PoolError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        FrameGeometry::from_planes(
            64,
            64,
            &[PlaneGeometry {
                width: 64,
                height: 64,
                stride: 0,
                byte_size: 64,
            }]
        ),
        Err(PoolError::InvalidGeometry { .. })
    ));
    assert!(matches!(
        FrameGeometry::from_planes(
            64,
            64,
            &[
                PlaneGeometry {
                    width: 64,
                    height: 64,
                    stride: 256,
                    byte_size: usize::MAX,
                },
                PlaneGeometry {
                    width: 64,
                    height: 64,
                    stride: 256,
                    byte_size: 1,
                },
            ]
        ),
        Err(PoolError::ArithmeticOverflow { .. })
    ));
}

#[test]
fn compressed_aux_plane_and_tiled_stride_validation() {
    const TILED_CCS: u64 = 0x0100_0000_0000_0008;
    let pool = ShmBufferPool::new(64, 32, PixelFormat::Xrgb8888, 1).expect("temp fd pool");
    let slot = pool.slot(0).expect("slot 0");

    let aux_desc = DmabufDescriptor {
        width: 64,
        height: 32,
        format: PixelFormat::Xrgb8888,
        modifier: TILED_CCS,
        planes: vec![
            DmabufPlane {
                fd: slot.dup_cloexec_fd().expect("dup 0"),
                plane_idx: 0,
                offset: 0,
                stride: 128,
            },
            DmabufPlane {
                fd: slot.dup_cloexec_fd().expect("dup 1"),
                plane_idx: 1,
                offset: 4096,
                stride: 64,
            },
        ],
    };
    assert!(aux_desc.validate().is_ok());

    let linear_aux_desc = DmabufDescriptor {
        width: 64,
        height: 32,
        format: PixelFormat::Xrgb8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: vec![
            DmabufPlane {
                fd: slot.dup_cloexec_fd().expect("dup 0"),
                plane_idx: 0,
                offset: 0,
                stride: 256,
            },
            DmabufPlane {
                fd: slot.dup_cloexec_fd().expect("dup 1"),
                plane_idx: 1,
                offset: 4096,
                stride: 32,
            },
        ],
    };
    assert!(linear_aux_desc.validate().is_ok());

    let zero_aux_stride = DmabufDescriptor {
        width: 64,
        height: 32,
        format: PixelFormat::Xrgb8888,
        modifier: TILED_CCS,
        planes: vec![
            DmabufPlane {
                fd: slot.dup_cloexec_fd().expect("dup 0"),
                plane_idx: 0,
                offset: 0,
                stride: 256,
            },
            DmabufPlane {
                fd: slot.dup_cloexec_fd().expect("dup 1"),
                plane_idx: 1,
                offset: 4096,
                stride: 0,
            },
        ],
    };
    assert!(matches!(
        zero_aux_stride.validate(),
        Err(PoolError::InvalidDmabufDescriptor(_))
    ));

    let invalid_mod_short_primary = DmabufDescriptor {
        width: 64,
        height: 32,
        format: PixelFormat::Xrgb8888,
        modifier: DRM_FORMAT_MOD_INVALID,
        planes: vec![DmabufPlane {
            fd: slot.dup_cloexec_fd().expect("dup 0"),
            plane_idx: 0,
            offset: 0,
            stride: 128,
        }],
    };
    assert!(matches!(
        invalid_mod_short_primary.validate(),
        Err(PoolError::InvalidDmabufDescriptor(_))
    ));
}

#[test]
fn plane_byte_size_measures_memfd_and_falls_back_for_pipes() {
    let pool = ShmBufferPool::new(64, 32, PixelFormat::Xrgb8888, 1).expect("memfd pool");
    let fd = pool
        .slot(0)
        .expect("slot 0")
        .dup_cloexec_fd()
        .expect("dup fd");
    let _ = seek(fd.as_fd(), SeekFrom::Start(16)).expect("seek to 16");
    assert_eq!(plane_byte_size(fd.as_fd(), 0, 256, 32), 64 * 32 * 4);
    assert_eq!(seek(fd.as_fd(), SeekFrom::Current(0)).expect("cursor"), 16);
    assert_eq!(
        plane_byte_size(fd.as_fd(), 1024, 256, 32),
        64 * 32 * 4 - 1024
    );

    let pipe_fd = dummy_pipe_fd();
    assert_eq!(plane_byte_size(pipe_fd.as_fd(), 0, 256, 32), 256 * 32);

    let desc = descriptor(vec![DmabufPlane {
        fd,
        plane_idx: 0,
        offset: 512,
        stride: 256,
    }]);
    assert_eq!(desc.plane_sizes(), vec![64 * 32 * 4 - 512]);
}

#[test]
fn fake_sysfs_card_resolves_sibling_render_node() {
    let dev_dir = TestDir::new("kylver-dev-dri");
    let sysfs_dir = TestDir::new("kylver-sysfs-char");
    let dev_t = makedev(226, 0);
    let drm_dir = sysfs_dir.path().join("226:0").join("device").join("drm");
    fs::create_dir_all(&drm_dir).expect("create fake sysfs drm dir");
    fs::write(drm_dir.join("card0"), b"").expect("create card0");
    fs::write(drm_dir.join("renderDbad"), b"").expect("create invalid name");
    fs::write(drm_dir.join("renderD129"), b"").expect("create renderD129");
    fs::write(drm_dir.join("renderD128"), b"").expect("create renderD128");

    // Missing target node in dev_dir yields None.
    assert_eq!(
        resolve_render_node_in_dirs(dev_dir.path(), sysfs_dir.path(), dev_t),
        None
    );

    // Lower-numbered render node is chosen deterministically when present in dev_dir.
    fs::write(dev_dir.path().join("renderD129"), b"").expect("create dev renderD129");
    assert_eq!(
        resolve_render_node_in_dirs(dev_dir.path(), sysfs_dir.path(), dev_t),
        Some(dev_dir.path().join("renderD129"))
    );

    fs::write(dev_dir.path().join("renderD128"), b"").expect("create dev renderD128");
    assert_eq!(
        resolve_render_node_in_dirs(dev_dir.path(), sysfs_dir.path(), dev_t),
        Some(dev_dir.path().join("renderD128"))
    );
}

struct MockProbeOps {
    mod2_res: Option<Result<(u64, usize), i32>>,
    mod_res: Option<Result<(u64, usize), i32>>,
    linear_res: Result<(u64, usize), i32>,
    implicit_res: Result<(u64, usize), i32>,
    calls: Vec<&'static str>,
}

impl MockProbeOps {
    fn all_fail() -> Self {
        Self {
            mod2_res: Some(Err(libc::EINVAL)),
            mod_res: Some(Err(libc::EINVAL)),
            linear_res: Err(libc::ENOTSUP),
            implicit_res: Err(libc::ENOMEM),
            calls: Vec::new(),
        }
    }
}

impl GbmProbeOps for MockProbeOps {
    fn create_with_modifiers2(
        &mut self,
        _width: u32,
        _height: u32,
        format: PixelFormat,
        modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError> {
        self.calls.push("mod2");
        self.mod2_res
            .take()
            .unwrap_or(Err(libc::EINVAL))
            .map_err(|errno| PoolError::GbmAllocation {
                format,
                modifier: modifiers.first().copied().unwrap_or(DRM_FORMAT_MOD_INVALID),
                source: io::Error::from_raw_os_error(errno),
            })
    }

    fn create_with_modifiers(
        &mut self,
        _width: u32,
        _height: u32,
        format: PixelFormat,
        modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError> {
        self.calls.push("mod");
        self.mod_res
            .take()
            .unwrap_or(Err(libc::EINVAL))
            .map_err(|errno| PoolError::GbmAllocation {
                format,
                modifier: modifiers.first().copied().unwrap_or(DRM_FORMAT_MOD_INVALID),
                source: io::Error::from_raw_os_error(errno),
            })
    }

    fn create_linear(
        &mut self,
        _width: u32,
        _height: u32,
        format: PixelFormat,
    ) -> Result<(u64, usize), PoolError> {
        self.calls.push("linear");
        self.linear_res.map_err(|errno| PoolError::GbmAllocation {
            format,
            modifier: DRM_FORMAT_MOD_LINEAR,
            source: io::Error::from_raw_os_error(errno),
        })
    }

    fn create_implicit(
        &mut self,
        _width: u32,
        _height: u32,
        format: PixelFormat,
    ) -> Result<(u64, usize), PoolError> {
        self.calls.push("implicit");
        self.implicit_res.map_err(|errno| PoolError::GbmAllocation {
            format,
            modifier: DRM_FORMAT_MOD_INVALID,
            source: io::Error::from_raw_os_error(errno),
        })
    }
}

struct MockBackend {
    probed: (u64, usize),
}

impl DmabufAllocatorBackend for MockBackend {
    fn probe_modifier(
        &mut self,
        _width: u32,
        _height: u32,
        _format: PixelFormat,
        _modifiers: &[u64],
    ) -> Result<(u64, usize), PoolError> {
        Ok(self.probed)
    }

    fn allocate(
        &mut self,
        width: u32,
        height: u32,
        format: PixelFormat,
        modifier: u64,
    ) -> Result<AllocatedDmabuf, PoolError> {
        let geom = compute_frame_geometry(width, height, format)?;
        let desc = DmabufDescriptor {
            width,
            height,
            format,
            modifier,
            planes: vec![DmabufPlane {
                fd: dummy_pipe_fd(),
                plane_idx: 0,
                offset: 0,
                stride: geom.stride,
            }],
        };
        let sizes = vec![geom.byte_size_u32()];
        Ok(AllocatedDmabuf::new(desc, sizes, Box::new(42_u64)))
    }
}

#[test]
fn gbm_probe_fallback_ladder_and_mock_backend() {
    const TILED: u64 = 0x0100_0000_0000_0001;
    let mods = [TILED, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID];

    // 1. Tiled succeeds on with_modifiers2.
    let mut ops = MockProbeOps::all_fail();
    ops.mod2_res = Some(Ok((TILED, 2)));
    assert_eq!(
        probe_modifier_with_ops(&mut ops, 64, 32, PixelFormat::Xrgb8888, &mods).expect("tiled"),
        (TILED, 2)
    );
    assert_eq!(ops.calls, vec!["mod2"]);

    // 2. Tiled falls back to LINEAR when tiled allocation fails.
    let mut ops = MockProbeOps::all_fail();
    ops.linear_res = Ok((DRM_FORMAT_MOD_LINEAR, 1));
    assert_eq!(
        probe_modifier_with_ops(&mut ops, 64, 32, PixelFormat::Xrgb8888, &mods).expect("linear"),
        (DRM_FORMAT_MOD_LINEAR, 1)
    );
    assert_eq!(ops.calls, vec!["mod2", "mod", "mod2", "mod", "linear"]);

    // 3. LINEAR fails -> falls back to INVALID.
    let mut ops = MockProbeOps::all_fail();
    ops.implicit_res = Ok((DRM_FORMAT_MOD_INVALID, 1));
    assert_eq!(
        probe_modifier_with_ops(&mut ops, 64, 32, PixelFormat::Xrgb8888, &mods).expect("implicit"),
        (DRM_FORMAT_MOD_INVALID, 1)
    );
    assert_eq!(
        ops.calls,
        vec!["mod2", "mod", "mod2", "mod", "linear", "implicit"]
    );

    // 4. All stages fail -> error propagated.
    let mut ops = MockProbeOps::all_fail();
    assert!(matches!(
        probe_modifier_with_ops(&mut ops, 64, 32, PixelFormat::Xrgb8888, &mods),
        Err(PoolError::GbmAllocation { .. })
    ));

    // 5. Mock DmabufAllocatorBackend returns AllocatedDmabuf with backing preserved.
    let mut backend = MockBackend { probed: (TILED, 1) };
    assert_eq!(
        backend
            .probe_modifier(64, 32, PixelFormat::Xbgr2101010, &mods)
            .expect("probe"),
        (TILED, 1)
    );
    let alloc = backend
        .allocate(64, 32, PixelFormat::Xbgr2101010, TILED)
        .expect("allocate");
    assert_eq!(alloc.descriptor.format, PixelFormat::Xbgr2101010);
    assert_eq!(alloc.plane_sizes, vec![64 * 32 * 4]);
}

#[test]
fn external_slot_registry_lifecycle() {
    let (sock, _peer) = UnixStream::pair().expect("unix stream pair");
    let conn = Connection::from_socket(sock).expect("wayland connection");
    let weak = conn.backend().downgrade();

    let mut registry = ExternalSlotRegistry::new();
    assert!(registry.is_empty());

    registry.insert(
        1,
        WlBuffer::inert(weak.clone()),
        Some(WlShmPool::inert(weak.clone())),
    );
    registry.insert(2, WlBuffer::inert(weak.clone()), None);
    assert_eq!(registry.len(), 2);
    assert!(registry.get(1).is_some());
    assert!(registry.get_slot(1).expect("slot 1").wl_pool().is_some());
    assert!(registry.get_slot(2).expect("slot 2").wl_pool().is_none());

    // Overwriting keeps slot count unchanged and drops the previous entry.
    registry.insert(1, WlBuffer::inert(weak), None);
    assert_eq!(registry.len(), 2);
    assert!(registry.get_slot(1).expect("slot 1").wl_pool().is_none());

    assert!(registry.remove(1));
    assert!(!registry.remove(1));
    assert_eq!(registry.len(), 1);
    assert!(registry.get(1).is_none());

    registry.clear();
    assert!(registry.is_empty());
}

struct MockSyncOps {
    export_res: RefCell<VecDeque<io::Result<Option<OwnedFd>>>>,
    import_res: RefCell<VecDeque<io::Result<()>>>,
    create_res: RefCell<VecDeque<io::Result<u32>>>,
    destroy_res: RefCell<VecDeque<io::Result<()>>>,
    handle_to_fd_res: RefCell<VecDeque<io::Result<OwnedFd>>>,
    fd_to_handle_res: RefCell<VecDeque<io::Result<u32>>>,
    transfer_res: RefCell<VecDeque<io::Result<()>>>,
    signal_res: RefCell<VecDeque<io::Result<()>>>,
    eventfd_res: RefCell<VecDeque<io::Result<()>>>,
}

impl MockSyncOps {
    fn failing(errno: i32) -> Self {
        let err = || io::Error::from_raw_os_error(errno);
        Self {
            export_res: RefCell::new(VecDeque::from([Err(err())])),
            import_res: RefCell::new(VecDeque::from([Err(err())])),
            create_res: RefCell::new(VecDeque::from([Err(err())])),
            destroy_res: RefCell::new(VecDeque::from([Err(err())])),
            handle_to_fd_res: RefCell::new(VecDeque::from([Err(err())])),
            fd_to_handle_res: RefCell::new(VecDeque::from([Err(err())])),
            transfer_res: RefCell::new(VecDeque::from([Err(err())])),
            signal_res: RefCell::new(VecDeque::from([Err(err())])),
            eventfd_res: RefCell::new(VecDeque::from([Err(err())])),
        }
    }
}

impl SyncOps for MockSyncOps {
    fn export_dmabuf_sync_file(
        &self,
        _dmabuf_fd: std::os::fd::BorrowedFd<'_>,
        _flags: u32,
    ) -> io::Result<Option<OwnedFd>> {
        self.export_res.borrow_mut().pop_front().unwrap_or(Ok(None))
    }

    fn import_dmabuf_sync_file(
        &self,
        _dmabuf_fd: std::os::fd::BorrowedFd<'_>,
        _sync_fd: std::os::fd::BorrowedFd<'_>,
        _flags: u32,
    ) -> io::Result<()> {
        self.import_res.borrow_mut().pop_front().unwrap_or(Ok(()))
    }

    fn syncobj_create(&self, _drm_fd: std::os::fd::BorrowedFd<'_>, _flags: u32) -> io::Result<u32> {
        self.create_res.borrow_mut().pop_front().unwrap_or(Ok(7))
    }

    fn syncobj_destroy(
        &self,
        _drm_fd: std::os::fd::BorrowedFd<'_>,
        _handle: u32,
    ) -> io::Result<()> {
        self.destroy_res.borrow_mut().pop_front().unwrap_or(Ok(()))
    }

    fn syncobj_handle_to_fd(
        &self,
        _drm_fd: std::os::fd::BorrowedFd<'_>,
        _handle: u32,
        _flags: u32,
    ) -> io::Result<OwnedFd> {
        self.handle_to_fd_res
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Ok(dummy_pipe_fd()))
    }

    fn syncobj_fd_to_handle(
        &self,
        _drm_fd: std::os::fd::BorrowedFd<'_>,
        _sync_fd: std::os::fd::BorrowedFd<'_>,
        _flags: u32,
    ) -> io::Result<u32> {
        self.fd_to_handle_res
            .borrow_mut()
            .pop_front()
            .unwrap_or(Ok(9))
    }

    fn syncobj_transfer(
        &self,
        _drm_fd: std::os::fd::BorrowedFd<'_>,
        _src_handle: u32,
        _src_point: u64,
        _dst_handle: u32,
        _dst_point: u64,
        _flags: u32,
    ) -> io::Result<()> {
        self.transfer_res.borrow_mut().pop_front().unwrap_or(Ok(()))
    }

    fn syncobj_timeline_signal(
        &self,
        _drm_fd: std::os::fd::BorrowedFd<'_>,
        _handle: u32,
        _point: u64,
    ) -> io::Result<()> {
        self.signal_res.borrow_mut().pop_front().unwrap_or(Ok(()))
    }

    fn syncobj_eventfd(
        &self,
        _drm_fd: std::os::fd::BorrowedFd<'_>,
        _handle: u32,
        _point: u64,
        _event_fd: std::os::fd::BorrowedFd<'_>,
        _flags: u32,
    ) -> io::Result<()> {
        self.eventfd_res.borrow_mut().pop_front().unwrap_or(Ok(()))
    }
}

#[test]
fn sync_ioctl_abi_constants_and_struct_sizes_match_linux_headers() {
    assert_eq!(DMA_BUF_SYNC_READ, 1);
    assert_eq!(DMA_BUF_SYNC_WRITE, 2);
    assert_eq!(DMA_BUF_IOCTL_EXPORT_SYNC_FILE, 0xc008_6202);
    assert_eq!(DMA_BUF_IOCTL_IMPORT_SYNC_FILE, 0x4008_6203);
    assert_eq!(DRM_IOCTL_SYNCOBJ_CREATE, 0xc008_64bf);
    assert_eq!(DRM_IOCTL_SYNCOBJ_DESTROY, 0xc008_64c0);
    assert_eq!(DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD, 0xc010_64c1);
    assert_eq!(DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE, 0xc010_64c2);
    assert_eq!(DRM_IOCTL_SYNCOBJ_TRANSFER, 0xc020_64cc);
    assert_eq!(DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL, 0xc018_64cd);
    assert_eq!(DRM_IOCTL_SYNCOBJ_EVENTFD, 0xc018_64cf);
    assert_eq!(std::mem::size_of::<DmaBufSyncFile>(), 8);
    assert_eq!(std::mem::size_of::<DrmSyncobjCreate>(), 8);
    assert_eq!(std::mem::size_of::<DrmSyncobjDestroy>(), 8);
    assert_eq!(std::mem::size_of::<DrmSyncobjHandle>(), 16);
    assert_eq!(std::mem::size_of::<DrmSyncobjTransfer>(), 32);
    assert_eq!(std::mem::size_of::<DrmSyncobjTimelineArray>(), 24);
    assert_eq!(std::mem::size_of::<DrmSyncobjEventfd>(), 24);
}

#[test]
fn sync_ops_degrade_gracefully_on_enotty_and_enosys() {
    let fd_a = dummy_pipe_fd();
    let fd_b = dummy_pipe_fd();

    for errno in [libc::ENOTTY, libc::ENOSYS] {
        let ops = MockSyncOps::failing(errno);
        assert!(matches!(
            export_dmabuf_sync_file_with_ops(&ops, fd_a.as_fd(), DMA_BUF_SYNC_READ)
                .expect("export degrades"),
            DmabufSyncFileExport::Unsupported
        ));
        assert!(
            !import_dmabuf_sync_file_with_ops(&ops, fd_a.as_fd(), fd_b.as_fd(), DMA_BUF_SYNC_WRITE)
                .expect("import degrades")
        );
        assert_eq!(
            syncobj_create_with_ops(&ops, fd_a.as_fd(), 0).expect("create degrades"),
            None
        );
        assert!(!syncobj_destroy_with_ops(&ops, fd_a.as_fd(), 1).expect("destroy degrades"));
        assert!(
            syncobj_handle_to_fd_with_ops(&ops, fd_a.as_fd(), 1, 0)
                .expect("handle_to_fd degrades")
                .is_none()
        );
        assert_eq!(
            syncobj_fd_to_handle_with_ops(&ops, fd_a.as_fd(), fd_b.as_fd(), 0)
                .expect("fd_to_handle degrades"),
            None
        );
        assert!(
            !syncobj_transfer_with_ops(&ops, fd_a.as_fd(), 1, 0, 2, 1, 0)
                .expect("transfer degrades")
        );
        assert!(
            !syncobj_timeline_signal_with_ops(&ops, fd_a.as_fd(), 1, 1).expect("signal degrades")
        );
        assert!(
            !syncobj_eventfd_with_ops(&ops, fd_a.as_fd(), 1, 1, fd_b.as_fd(), 0)
                .expect("eventfd degrades")
        );
    }

    let bad_ops = MockSyncOps::failing(libc::EBADF);
    assert!(export_dmabuf_sync_file_with_ops(&bad_ops, fd_a.as_fd(), DMA_BUF_SYNC_READ).is_err());
    assert!(syncobj_create_with_ops(&bad_ops, fd_a.as_fd(), 0).is_err());
    assert!(syncobj_handle_to_fd_with_ops(&bad_ops, fd_a.as_fd(), 1, 0).is_err());
    assert!(syncobj_fd_to_handle_with_ops(&bad_ops, fd_a.as_fd(), fd_b.as_fd(), 0).is_err());
}

#[test]
fn sync_classify_retry_and_timeline_cursor_helpers() {
    assert!(
        classify_exported_fd(-1, "test")
            .expect("signaled")
            .is_none()
    );
    assert!(classify_exported_fd(-2, "test").is_err());

    retry_eintr(|| 0).expect("zero succeeds");
    let err = retry_eintr(|| {
        let _ = fs::File::open("/nonexistent/kylver-errno-check");
        -1
    })
    .expect_err("ENOENT fails immediately");
    assert_eq!(err.raw_os_error(), Some(libc::ENOENT));

    let mut cursor = TimelineCursor::new(0);
    assert_eq!(cursor.current(), 0);
    assert_eq!(cursor.next_point().expect("point 1"), 1);
    assert_eq!(cursor.next_point().expect("point 2"), 2);
    cursor.advance_to(10).expect("advance to 10");
    assert_eq!(cursor.current(), 10);
    assert!(matches!(
        cursor.advance_to(10),
        Err(PoolError::NonMonotonicTimelinePoint {
            previous: 10,
            requested: 10
        })
    ));
    assert!(matches!(
        cursor.advance_to(5),
        Err(PoolError::NonMonotonicTimelinePoint {
            previous: 10,
            requested: 5
        })
    ));

    let mut max_cursor = TimelineCursor::new(u64::MAX);
    assert!(matches!(
        max_cursor.next_point(),
        Err(PoolError::TimelinePointOverflow)
    ));
}

#[test]
fn gbm_probe_tiled_only_does_not_fall_back_to_linear_or_invalid() {
    const TILED: u64 = 0x0100_0000_0000_0009;
    let mut ops = MockProbeOps::all_fail();
    ops.linear_res = Ok((DRM_FORMAT_MOD_LINEAR, 1));
    ops.implicit_res = Ok((DRM_FORMAT_MOD_INVALID, 1));
    assert!(matches!(
        probe_modifier_with_ops(&mut ops, 64, 32, PixelFormat::Xrgb8888, &[TILED]),
        Err(PoolError::GbmAllocation { modifier, .. }) if modifier == TILED
    ));
    assert_eq!(ops.calls, vec!["mod2", "mod"]);
}

#[test]
fn sync_ioctls_on_pipe_fd_degrade_or_error_safely() {
    let pipe_a = dummy_pipe_fd();
    let pipe_b = dummy_pipe_fd();
    assert!(matches!(
        export_dmabuf_sync_file(pipe_a.as_fd(), DMA_BUF_SYNC_READ),
        Ok(DmabufSyncFileExport::Unsupported) | Err(_)
    ));
    assert!(matches!(
        import_dmabuf_sync_file(pipe_a.as_fd(), pipe_b.as_fd(), DMA_BUF_SYNC_WRITE),
        Ok(false) | Err(_)
    ));
    assert!(matches!(
        syncobj_create(pipe_a.as_fd(), 0),
        Ok(None) | Err(_)
    ));
}
