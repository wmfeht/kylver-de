// SPDX-License-Identifier: MIT

use std::path::Path;

use kylver_core::WindowId;
use smithay::{
    reexports::wayland_server::{Display, protocol::wl_shm},
    wayland::shm::BufferData,
};

use super::{
    MAX_STORED_ICON_DIMENSION, MAX_TOPLEVEL_ICON_DIMENSION, ToplevelIconState, WindowIconRecord,
    cache::PngSpec,
    decode::{
        ShmIconView, decode_pixel_premul_rgba, read_shm_downscaled, unpremultiply_rgba,
        validate_shm_icon_layout,
    },
};
use crate::state::KylverState;

fn build_padded_shm_bytes(
    dim: usize,
    offset: usize,
    row_pad: usize,
    pixel_at: impl Fn(usize, usize) -> u32,
) -> (Vec<u8>, usize) {
    let stride = dim * 4 + row_pad;
    let mut bytes = vec![0xDE_u8; offset + stride * dim];
    for y in 0..dim {
        let row_start = offset + y * stride;
        for x in 0..dim {
            let start = row_start + x * 4;
            bytes[start..start + 4].copy_from_slice(&pixel_at(x, y).to_ne_bytes());
        }
    }
    (bytes, stride)
}

#[test]
fn validate_shm_icon_layout_accepts_large_square_up_to_limit_and_rejects_above() {
    for dim in [16, 256, 512, 786, 1024, MAX_TOPLEVEL_ICON_DIMENSION as i32] {
        let stride = dim * 4;
        let len = (stride as usize) * (dim as usize);
        let data = BufferData {
            offset: 0,
            width: dim,
            height: dim,
            stride,
            format: wl_shm::Format::Argb8888,
        };
        assert!(validate_shm_icon_layout(&data, len).is_ok(), "dim={dim}");
    }

    let over = (MAX_TOPLEVEL_ICON_DIMENSION + 1) as i32;
    let over_stride = over * 4;
    let over_len = (over_stride as usize) * (over as usize);
    let over_data = BufferData {
        offset: 0,
        width: over,
        height: over,
        stride: over_stride,
        format: wl_shm::Format::Argb8888,
    };
    assert!(validate_shm_icon_layout(&over_data, over_len).is_err());

    let small = BufferData {
        offset: 0,
        width: 4,
        height: 4,
        stride: 16,
        format: wl_shm::Format::Argb8888,
    };
    assert!(validate_shm_icon_layout(&small, 64).is_ok());
    assert!(validate_shm_icon_layout(&small, (isize::MAX as usize).saturating_add(1)).is_err());
}

#[test]
fn premul_pixel_decode_and_unpremultiply_preserve_transparency_semantics() {
    // Transparent pixel zeroes stale RGB so downscale box averaging never bleeds hidden color.
    assert_eq!(
        decode_pixel_premul_rgba(wl_shm::Format::Argb8888, 0x00FF_8040u32.to_ne_bytes()),
        [0, 0, 0, 0]
    );
    assert_eq!(
        unpremultiply_rgba(decode_pixel_premul_rgba(
            wl_shm::Format::Argb8888,
            0x8040_0080u32.to_ne_bytes()
        )),
        [128, 0, 255, 128]
    );
    assert_eq!(
        unpremultiply_rgba(decode_pixel_premul_rgba(
            wl_shm::Format::Argb8888,
            0x40FF_8020u32.to_ne_bytes()
        )),
        [255, 255, 128, 64]
    );
    assert_eq!(
        unpremultiply_rgba([128, 128, 128, 128]),
        [255, 255, 255, 128]
    );
    assert_eq!(MAX_STORED_ICON_DIMENSION, 256);
}

#[test]
fn downscale_handles_unaligned_padded_mixed_premul_and_boundary_dimensions() {
    // 512x512 with odd unaligned offset=3, row_pad=5, and 50/50 opaque white + transparent-stale-red
    // per 2x2 box averages in premul space to pure white at ~50% alpha with zero red bleed.
    let (bytes, stride) = build_padded_shm_bytes(512, 3, 5, |x, y| {
        if (x + y) % 2 == 0 {
            0xFFFF_FFFF
        } else {
            0x00FF_0000
        }
    });
    let data = BufferData {
        offset: 3,
        width: 512,
        height: 512,
        stride: stride as i32,
        format: wl_shm::Format::Argb8888,
    };
    let view = ShmIconView::from_slice(&bytes, &data).expect("padded view");
    let out = read_shm_downscaled(&view, MAX_STORED_ICON_DIMENSION);
    assert_eq!(out.len(), (MAX_STORED_ICON_DIMENSION as usize).pow(2) * 4);
    assert_eq!(&out[..4], &[255, 255, 255, 128]);
    assert_eq!(&out[out.len() - 4..], &[255, 255, 255, 128]);

    // Boundary dimensions: 257 (minimal downscale), 1025 (step transition 1->2), 2048 (strided).
    for (dim, format, word, expected) in [
        (
            257usize,
            wl_shm::Format::Xrgb8888,
            0x5511_2233u32,
            [0x11, 0x22, 0x33, 255],
        ),
        (
            1025usize,
            wl_shm::Format::Abgr8888,
            0xFF33_2211u32,
            [0x11, 0x22, 0x33, 255],
        ),
        (
            2048usize,
            wl_shm::Format::Xbgr8888,
            0xAA44_5566u32,
            [0x66, 0x55, 0x44, 255],
        ),
    ] {
        let (buf, st) = build_padded_shm_bytes(dim, 1, 3, |_, _| word);
        let bd = BufferData {
            offset: 1,
            width: dim as i32,
            height: dim as i32,
            stride: st as i32,
            format,
        };
        let v = ShmIconView::from_slice(&buf, &bd).expect("boundary view");
        let rgba = read_shm_downscaled(&v, MAX_STORED_ICON_DIMENSION);
        assert_eq!(&rgba[..4], &expected, "dim={dim} start");
        assert_eq!(&rgba[rgba.len() - 4..], &expected, "dim={dim} end");
    }
}

#[test]
fn overview_icon_path_prefers_named_icon_lookup_and_falls_back_to_buffer_path() {
    let mut display = Display::<KylverState>::new().expect("display");
    let mut state = ToplevelIconState::new(&display.handle());
    let win = WindowId(42);
    let dir = tempfile::tempdir().expect("tempdir");
    let themed_png = dir.path().join("themed.png");
    std::fs::write(&themed_png, b"png").expect("write themed");
    let themed_str = themed_png.to_string_lossy().into_owned();
    state
        .png_cache
        .insert_named_cache_entry("my-app".to_owned(), Some(themed_str.clone()));
    state
        .png_cache
        .insert_named_cache_entry("missing-app".to_owned(), None);
    state.windows.insert(
        win,
        WindowIconRecord {
            icon_name: Some("my-app".to_owned()),
            icon_path: Some("/tmp/fallback.png".to_owned()),
            content_hash: Some(1),
            png_ref: None,
        },
    );
    assert_eq!(state.overview_icon_path(win), Some(themed_str));
    state.windows.get_mut(&win).expect("rec").icon_name = Some("missing-app".to_owned());
    assert_eq!(
        state.overview_icon_path(win),
        Some("/tmp/fallback.png".to_owned())
    );
    let _ = display.flush_clients();
}

#[test]
fn acquire_png_file_isolates_hash_collisions_and_tracks_refcounts() {
    let display = Display::<KylverState>::new().expect("display");
    let mut state = ToplevelIconState::new(&display.handle());
    let forced_hash = 0xDEAD_BEEF_CAFE_BABE;
    let rgba_a = vec![255, 0, 0, 255];
    let rgba_b = vec![0, 255, 0, 255];
    let rgba_c = vec![0, 255, 0, 255, 0, 0, 255, 255, 1, 2, 3, 255, 4, 5, 6, 255];

    let spec_a1 = PngSpec {
        window_id: WindowId(1),
        hash: forced_hash,
        width: 1,
        height: 1,
        rgba: &rgba_a,
    };
    let (ref_a1, path_a1) = state.png_cache.acquire_png_file(&spec_a1).expect("file a1");
    let spec_a2 = PngSpec {
        window_id: WindowId(2),
        hash: forced_hash,
        width: 1,
        height: 1,
        rgba: &rgba_a,
    };
    let (ref_a2, path_a2) = state.png_cache.acquire_png_file(&spec_a2).expect("file a2");
    assert_eq!(ref_a1, ref_a2);
    assert_eq!(path_a1, path_a2);
    assert_eq!(state.cached_file_count(), 1);

    let spec_b = PngSpec {
        window_id: WindowId(3),
        hash: forced_hash,
        width: 1,
        height: 1,
        rgba: &rgba_b,
    };
    let (ref_b, path_b) = state.png_cache.acquire_png_file(&spec_b).expect("file b");
    assert_ne!(ref_a1, ref_b);
    assert_ne!(path_a1, path_b);
    assert_eq!(state.cached_file_count(), 2);

    let spec_c = PngSpec {
        window_id: WindowId(4),
        hash: forced_hash,
        width: 2,
        height: 2,
        rgba: &rgba_c,
    };
    let (ref_c, path_c) = state.png_cache.acquire_png_file(&spec_c).expect("file c");
    assert_ne!(ref_b, ref_c);
    assert_ne!(path_b, path_c);
    assert_eq!(state.cached_file_count(), 3);

    state.png_cache.release_png_ref(Some(ref_a1));
    assert!(Path::new(&path_a1).exists());
    assert_eq!(state.cached_file_count(), 3);

    state.png_cache.release_png_ref(Some(ref_a2));
    assert!(!Path::new(&path_a1).exists());
    assert!(Path::new(&path_b).exists());
    assert!(Path::new(&path_c).exists());
    assert_eq!(state.cached_file_count(), 2);

    state.png_cache.release_png_ref(Some(ref_b));
    state.png_cache.release_png_ref(Some(ref_c));
    assert_eq!(state.cached_file_count(), 0);
    assert!(state.png_cache.is_empty());
}
