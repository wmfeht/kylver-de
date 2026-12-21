// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn scaled_image_pool_enforces_lru_eviction() {
    let pool = ScaledImagePool::new(2);
    let img = CachedPixels::new(2, 2, Arc::from(vec![255u8; 16]));
    pool.insert_ready("a.png", 16, 16, img.clone());
    pool.insert_ready("b.png", 16, 16, img.clone());
    assert_eq!(pool.len(), 2);
    let _ = pool.get_or_load("a.png", Some(16.0), Some(16.0));
    pool.insert_ready("c.png", 16, 16, img);
    assert_eq!(pool.len(), 2);
    pool.clear();
    assert!(pool.is_empty());
    assert_eq!(pool.total_bytes(), 0);
}

#[test]
fn scaled_image_pool_enforces_byte_budget_and_skips_oversized_entries() {
    // Each 4x4 RGBA8 image is 64 bytes; cap at 128 bytes (2 images max).
    let pool = ScaledImagePool::with_limits(16, 128);
    let img = CachedPixels::new(4, 4, Arc::from(vec![255u8; 64]));
    pool.insert_ready("a.png", 4, 4, img.clone());
    pool.insert_ready("b.png", 4, 4, img.clone());
    assert_eq!(pool.len(), 2);
    assert_eq!(pool.total_bytes(), 128);

    // Inserting a third 64-byte image evicts the oldest LRU entry ("a.png").
    pool.insert_ready("c.png", 4, 4, img);
    assert_eq!(pool.len(), 2);
    assert_eq!(pool.total_bytes(), 128);
    assert!(matches!(
        pool.get_or_load("b.png", Some(4.0), Some(4.0)),
        ScaledImageStatus::Ready(_)
    ));
    assert!(matches!(
        pool.get_or_load("c.png", Some(4.0), Some(4.0)),
        ScaledImageStatus::Ready(_)
    ));
    assert!(matches!(
        pool.get_or_load("a.png", Some(4.0), Some(4.0)),
        ScaledImageStatus::Failed
    ));

    // A single image larger than max_bytes (256 > 128) is not retained in the pool.
    let oversized = CachedPixels::new(8, 8, Arc::from(vec![128u8; 256]));
    pool.insert_ready("huge.png", 8, 8, oversized);
    assert!(pool.total_bytes() <= 128);
    pool.clear();
    assert_eq!(pool.total_bytes(), 0);
}

#[test]
fn scaled_image_pool_overwrite_updates_bytes_and_oversized_overwrite_evicts_stale() {
    let pool = ScaledImagePool::with_limits(4, 128);
    let img_64 = CachedPixels::new(4, 4, Arc::from(vec![1u8; 64]));
    let img_16 = CachedPixels::new(2, 2, Arc::from(vec![2u8; 16]));
    let img_256 = CachedPixels::new(8, 8, Arc::from(vec![3u8; 256]));

    pool.insert_ready("a.png", 4, 4, img_64.clone());
    pool.insert_ready("b.png", 4, 4, img_64);
    assert_eq!(pool.len(), 2);
    assert_eq!(pool.total_bytes(), 128);

    // Overwriting an existing key with a smaller image keeps total_bytes exact.
    pool.insert_ready("a.png", 4, 4, img_16);
    assert_eq!(pool.len(), 2);
    assert_eq!(pool.total_bytes(), 80);
    assert!(matches!(
        pool.get_or_load("a.png", Some(4.0), Some(4.0)),
        ScaledImageStatus::Ready(px) if px.rgba.len() == 16
    ));

    // Overwriting an existing key with an oversized image must evict the stale entry.
    pool.insert_ready("a.png", 4, 4, img_256);
    assert_eq!(pool.len(), 1);
    assert_eq!(pool.total_bytes(), 64);
    assert!(matches!(
        pool.get_or_load("a.png", Some(4.0), Some(4.0)),
        ScaledImageStatus::Failed
    ));
    assert!(matches!(
        pool.get_or_load("b.png", Some(4.0), Some(4.0)),
        ScaledImageStatus::Ready(_)
    ));
}

#[test]
fn scaled_image_pool_clamps_dimensions_and_enforces_decode_limits() {
    let tmp = tempfile::TempDir::new().expect("tempdir");

    // 1280x64 PNG exceeds MAX_DECODE_DIMENSION (1024) and must be clamped even when
    // target_w/target_h are None.
    let wide_path = tmp.path().join("wide.png");
    let wide = image::RgbaImage::from_pixel(1280, 64, image::Rgba([40, 120, 220, 255]));
    wide.save(&wide_path).expect("save wide png");

    let pool = ScaledImagePool::new(4);
    let wide_str = wide_path.to_string_lossy().into_owned();
    match pool.get_or_load(&wide_str, None, None) {
        ScaledImageStatus::Ready(px) => {
            assert!(
                px.width <= MAX_DECODE_DIMENSION,
                "uncapped decode must clamp width to {MAX_DECODE_DIMENSION}, got {}",
                px.width
            );
            assert!(px.height <= MAX_DECODE_DIMENSION);
            assert_eq!(px.rgba.len(), (px.width * px.height * 4) as usize);
        }
        ScaledImageStatus::Failed => panic!("expected wide png to decode cleanly"),
    }

    // Explicit smaller target scales down further.
    match pool.get_or_load(&wide_str, Some(128.0), Some(64.0)) {
        ScaledImageStatus::Ready(px) => {
            assert!(px.width <= 128);
            assert!(px.height <= 64);
        }
        ScaledImageStatus::Failed => panic!("expected explicit target resize to succeed"),
    }

    // Image exceeding MAX_DECODE_SOURCE_DIMENSION (4096) must be rejected by image::Limits.
    let huge_path = tmp.path().join("huge.png");
    let huge = image::RgbaImage::from_pixel(
        MAX_DECODE_SOURCE_DIMENSION + 16,
        4,
        image::Rgba([0, 0, 0, 255]),
    );
    huge.save(&huge_path).expect("save huge png");
    let huge_status = pool.get_or_load(&huge_path.to_string_lossy(), None, None);
    assert!(
        matches!(huge_status, ScaledImageStatus::Failed),
        "decoder limits must reject oversized source dimensions"
    );
}

fn gzip_stored_bytes(payload: &[u8]) -> Vec<u8> {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in payload {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc = !crc;
    let len = u16::try_from(payload.len()).expect("test payload fits single stored block");
    let mut out = Vec::with_capacity(10 + 5 + payload.len() + 8);
    // RFC 1952 gzip header (ID1, ID2, CM=8, FLG=0, MTIME=0, XFL=0, OS=255).
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff]);
    // Single final stored DEFLATE block.
    out.push(0x01);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(payload);
    // CRC32 + ISIZE trailer.
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out
}

#[test]
fn scaled_image_pool_decodes_svg_svgz_ico_and_invalidates_on_file_update() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let pool = ScaledImagePool::new(8);

    check_svg_update(&tmp, &pool);
    check_svgz(&tmp, &pool);
    check_ico(&tmp, &pool);
    check_delayed_image(&tmp, &pool);

    // 6. Malformed SVG fails gracefully without panicking.
    let bad_svg = tmp.path().join("broken.svg");
    std::fs::write(&bad_svg, b"<svg><unclosed").expect("write broken svg");
    assert!(matches!(
        pool.get_or_load(&bad_svg.to_string_lossy(), Some(32.0), Some(32.0)),
        ScaledImageStatus::Failed
    ));
}

fn check_svg_update(tmp: &tempfile::TempDir, pool: &ScaledImagePool) {
    // 1. Standard third-party .svg icon decodes to non-empty colored RGBA8 pixels.
    let svg_path = tmp.path().join("discord.svg");
    let blue_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#3366ff"/></svg>"##;
    std::fs::write(&svg_path, blue_svg).expect("write svg");
    let svg_str = svg_path.to_string_lossy().into_owned();
    let first_px = match pool.get_or_load(&svg_str, Some(36.0), Some(36.0)) {
        ScaledImageStatus::Ready(px) => px,
        ScaledImageStatus::Failed => panic!("expected .svg icon to decode cleanly"),
    };
    assert_eq!((first_px.width, first_px.height), (36, 36));
    let center_idx = ((18 * first_px.width + 18) * 4) as usize;
    assert_eq!(
        &first_px.rgba[center_idx..center_idx + 4],
        &[0x33, 0x66, 0xff, 0xff],
        "rasterized SVG center pixel must match fill color"
    );

    // Repeated lookup without disk changes must reuse the exact same Arc buffer / Pixels handle.
    let cached_px = match pool.get_or_load(&svg_str, Some(36.0), Some(36.0)) {
        ScaledImageStatus::Ready(px) => px,
        ScaledImageStatus::Failed => panic!("expected cached .svg hit"),
    };
    assert!(
        Arc::ptr_eq(&first_px.rgba, &cached_px.rgba),
        "unchanged file must reuse the exact cached RGBA allocation"
    );

    // 2. Dynamic in-place update of the same path (e.g. unread badge) must invalidate cache.
    let red_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#ee2233"/><circle cx="20" cy="4" r="3" fill="#ffffff"/></svg>"##;
    std::fs::write(&svg_path, red_svg).expect("overwrite svg");
    let updated_px = match pool.get_or_load(&svg_str, Some(36.0), Some(36.0)) {
        ScaledImageStatus::Ready(px) => px,
        ScaledImageStatus::Failed => panic!("expected updated .svg to reload cleanly"),
    };
    assert!(
        !Arc::ptr_eq(&first_px.rgba, &updated_px.rgba),
        "modified file must decode fresh pixels instead of returning stale cache"
    );
    assert_eq!(
        &updated_px.rgba[center_idx..center_idx + 4],
        &[0xee, 0x22, 0x33, 0xff],
        "reloaded SVG must reflect updated fill color"
    );
}

fn check_svgz(tmp: &tempfile::TempDir, pool: &ScaledImagePool) {
    // 3. Gzipped .svgz icon decodes cleanly via Rune's sandboxed SVGZ path.
    let svgz_path = tmp.path().join("breeze-tray.svgz");
    let green_svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 16"><rect width="32" height="16" fill="#22aa44"/></svg>"##;
    std::fs::write(&svgz_path, gzip_stored_bytes(green_svg)).expect("write svgz");
    match pool.get_or_load(&svgz_path.to_string_lossy(), Some(40.0), Some(16.0)) {
        ScaledImageStatus::Ready(px) => {
            assert!(px.width <= 40 && px.height <= 16);
            let mid = (((px.height / 2) * px.width + (px.width / 2)) * 4) as usize;
            assert_eq!(&px.rgba[mid..mid + 4], &[0x22, 0xaa, 0x44, 0xff]);
        }
        ScaledImageStatus::Failed => panic!("expected .svgz icon to decode cleanly"),
    }
}

fn check_ico(tmp: &tempfile::TempDir, pool: &ScaledImagePool) {
    // 4. .ico file decodes cleanly via enabled image::ico feature.
    let ico_path = tmp.path().join("wine-app.ico");
    let ico_img = image::RgbaImage::from_pixel(16, 16, image::Rgba([0xAA, 0x55, 0x11, 0xFF]));
    ico_img
        .save_with_format(&ico_path, image::ImageFormat::Ico)
        .expect("save ico");
    match pool.get_or_load(&ico_path.to_string_lossy(), Some(32.0), Some(32.0)) {
        ScaledImageStatus::Ready(px) => {
            assert_eq!((px.width, px.height), (16, 16));
            assert_eq!(&px.rgba[0..4], &[0xAA, 0x55, 0x11, 0xFF]);
        }
        ScaledImageStatus::Failed => panic!("expected .ico icon to decode cleanly"),
    }
}

fn check_delayed_image(tmp: &tempfile::TempDir, pool: &ScaledImagePool) {
    // 5. Missing file initially caches Failed, then loads immediately once created.
    let delayed_path = tmp.path().join("delayed.png");
    let delayed_str = delayed_path.to_string_lossy().into_owned();
    assert!(matches!(
        pool.get_or_load(&delayed_str, Some(32.0), Some(32.0)),
        ScaledImageStatus::Failed
    ));
    let delayed_img = image::RgbaImage::from_pixel(8, 8, image::Rgba([0x10, 0x90, 0xE0, 0xFF]));
    delayed_img.save(&delayed_path).expect("create delayed png");
    match pool.get_or_load(&delayed_str, Some(32.0), Some(32.0)) {
        ScaledImageStatus::Ready(px) => {
            assert_eq!((px.width, px.height), (8, 8));
            assert_eq!(&px.rgba[0..4], &[0x10, 0x90, 0xE0, 0xFF]);
        }
        ScaledImageStatus::Failed => panic!("newly created file must invalidate Failed entry"),
    }
}
