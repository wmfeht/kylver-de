// SPDX-License-Identifier: MIT

use std::os::fd::AsRawFd;

use pipewire::spa::param::video::VideoFormat;
use wayland_client::protocol::wl_shm;

use super::{
    BufferAllocationKind, BufferSlotState, DEFAULT_POOL_SLOTS, DRM_FORMAT_ABGR8888,
    DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XRGB8888, DmabufFormatOffer, MAX_POOL_SLOTS, PixelFormat, PoolError, PoolSlotCounts,
    ShmBufferPool, compute_frame_geometry, decode_dmabuf_dev_t, decode_dmabuf_modifiers,
    intersect_modifiers, select_capture_format,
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
    assert_eq!(PixelFormat::from_spa_video_format(VideoFormat::NV12), None);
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
        .expect("allocate 3-slot memfd pool");
    assert_eq!(pool.len(), DEFAULT_POOL_SLOTS);
    assert_eq!(pool.generation(), 1);
    assert_eq!(pool.geometry().stride, 256);
    assert_eq!(pool.geometry().byte_size, 64 * 32 * 4);
    assert_all_free(&pool);

    // Acquire all 3 slots; 4th acquire must return None.
    let s0 = pool.acquire_for_capture().expect("slot 0");
    let s1 = pool.acquire_for_capture().expect("slot 1");
    let s2 = pool.acquire_for_capture().expect("slot 2");
    assert_eq!((s0, s1, s2), (0, 1, 2));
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
            free: 3,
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
            capturing: 2,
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
