// SPDX-License-Identifier: MIT

use super::{
    CursorState, DRM_FORMAT_ARGB8888, DamageRect, MAX_DAMAGE_RECTS, PixelFormat, VideoFormat,
    clamp_damage_rects, effective_damage_rects, ffi, spa_sys,
};
use std::mem::size_of;

#[test]
fn damage_rect_clamping_and_empty_full_frame_fallback() {
    // Empty damage list on a valid frame falls back to full-frame damage.
    assert_eq!(
        effective_damage_rects(&[], 1920, 1080),
        vec![DamageRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }]
    );

    // Negative, OOB, empty, and partially clipped rects.
    let raw = vec![
        DamageRect {
            x: -10,
            y: -20,
            width: 50,
            height: 60,
        }, // -> (0, 0, 40, 40)
        DamageRect {
            x: 1900,
            y: 1050,
            width: 100,
            height: 100,
        }, // -> (1900, 1050, 20, 30)
        DamageRect {
            x: 2000,
            y: 0,
            width: 50,
            height: 50,
        }, // completely OOB -> dropped
        DamageRect {
            x: 10,
            y: 10,
            width: 0,
            height: 10,
        }, // empty -> dropped
        DamageRect {
            x: 10,
            y: 10,
            width: -5,
            height: 10,
        }, // negative width -> dropped
    ];
    let clamped = clamp_damage_rects(&raw, 1920, 1080);
    assert_eq!(
        clamped,
        vec![
            DamageRect {
                x: 0,
                y: 0,
                width: 40,
                height: 40
            },
            DamageRect {
                x: 1900,
                y: 1050,
                width: 20,
                height: 30
            },
        ]
    );
}

#[test]
fn damage_overflow_merges_tail() {
    // >16 valid rects: first 15 preserved, remaining merged into 16th bounding box.
    let many: Vec<DamageRect> = (0..25)
        .map(|i| DamageRect {
            x: i * 10,
            y: i * 5,
            width: 8,
            height: 4,
        })
        .collect();
    let merged = clamp_damage_rects(&many, 1920, 1080);
    assert_eq!(merged.len(), MAX_DAMAGE_RECTS);
    // 16th rect must span from i=15 (x=150, y=75) to i=24 (x=240+8=248, y=120+4=124).
    assert_eq!(
        merged[15],
        DamageRect {
            x: 150,
            y: 75,
            width: 98,
            height: 49,
        }
    );
}

#[test]
fn spa_header_writer_sets_timestamp_and_sequence() {
    // Header write test
    let mut header = spa_sys::spa_meta_header {
        flags: 0,
        offset: 0,
        pts: 0,
        dts_offset: 0,
        seq: 0,
    };
    #[expect(
        unsafe_code,
        reason = "testing unsafe write_meta_header on stack-owned spa_meta_header"
    )]
    // SAFETY: `&mut header` is valid, aligned, and uniquely owned for `size_of::<spa_meta_header>()`.
    let wrote_hdr = unsafe {
        ffi::write_meta_header(
            (&mut header as *mut spa_sys::spa_meta_header).cast(),
            size_of::<spa_sys::spa_meta_header>(),
            spa_sys::spa_meta_header {
                flags: 0,
                offset: 0,
                pts: 987_654_321,
                dts_offset: 0,
                seq: 12,
            },
        )
    };
    assert!(wrote_hdr);
    assert_eq!(header.pts, 987_654_321);
    assert_eq!(header.seq, 12);
}

#[test]
fn damage_writer_terminates_regions() {
    // Damage regions write + sentinel termination test
    let mut regions = [spa_sys::spa_meta_region {
        region: spa_sys::spa_region {
            position: spa_sys::spa_point { x: 99, y: 99 },
            size: spa_sys::spa_rectangle {
                width: 99,
                height: 99,
            },
        },
    }; 4];
    #[expect(
        unsafe_code,
        reason = "testing unsafe write_meta_damage_regions on stack-owned region array"
    )]
    // SAFETY: `regions` is aligned and uniquely owned for `4 * size_of::<spa_meta_region>()`.
    let written = unsafe {
        ffi::write_meta_damage_regions(
            regions.as_mut_ptr().cast(),
            size_of::<spa_sys::spa_meta_region>() * 4,
            &[DamageRect {
                x: 5,
                y: 10,
                width: 100,
                height: 50,
            }],
        )
    };
    assert_eq!(written, 1);
    assert_eq!(regions[0].region.position.x, 5);
    assert_eq!(regions[0].region.size.width, 100);
    let sentinel = &regions[1];
    // Sentinel entry zeroed out
    assert_eq!(sentinel.region.size.width, 0);
    assert_eq!(sentinel.region.size.height, 0);
}

#[test]
fn recycled_cursor_metadata_tracks_visibility() {
    // Visible cursor metadata write test (aligned backing storage)
    let mut cursor_buf = [0_u64; 32];
    let cursor_state = CursorState {
        visible: true,
        x: 320,
        y: 240,
        hotspot_x: 4,
        hotspot_y: 6,
        bitmap_width: 2,
        bitmap_height: 2,
        bitmap_stride: 8,
        bitmap_format: PixelFormat::from_fourcc(DRM_FORMAT_ARGB8888).expect("ARGB8888"),
        bitmap_bytes: Some(vec![0xaa; 16]),
        generation: 3,
    };
    #[expect(
        unsafe_code,
        reason = "testing unsafe write_meta_cursor on stack-owned aligned buffer"
    )]
    // SAFETY: `cursor_buf` is 8-byte aligned and uniquely owned for `size_of::<[u64; 32]>()`.
    let wrote_visible = unsafe {
        ffi::write_meta_cursor(
            cursor_buf.as_mut_ptr().cast(),
            size_of::<[u64; 32]>(),
            &cursor_state,
        )
    };
    assert!(wrote_visible);

    // Hidden cursor writes non-zero SPA format with 0x0 dimensions so consumers hide it.
    let hidden_cursor = CursorState {
        visible: false,
        bitmap_format: PixelFormat::Argb8888,
        ..CursorState::default()
    };
    #[expect(
        unsafe_code,
        reason = "testing unsafe write_meta_cursor for hidden cursor on stack-owned buffer"
    )]
    // SAFETY: `cursor_buf` is 8-byte aligned and uniquely owned for `size_of::<[u64; 32]>()`.
    let wrote_hidden = unsafe {
        ffi::write_meta_cursor(
            cursor_buf.as_mut_ptr().cast(),
            size_of::<[u64; 32]>(),
            &hidden_cursor,
        )
    };
    assert!(wrote_hidden);

    #[expect(
        unsafe_code,
        reason = "reading written spa_meta_bitmap back from stack-owned test buffer"
    )]
    // SAFETY: `cursor_buf` was just populated by `write_meta_cursor` with `spa_meta_cursor`
    // followed immediately by `spa_meta_bitmap` at `size_of::<spa_meta_cursor>()`.
    let hidden_bitmap = unsafe {
        std::ptr::read(
            cursor_buf
                .as_ptr()
                .cast::<u8>()
                .wrapping_add(size_of::<spa_sys::spa_meta_cursor>())
                .cast::<spa_sys::spa_meta_bitmap>(),
        )
    };
    assert_eq!(hidden_bitmap.format, VideoFormat::BGRA.as_raw());
    assert_eq!(hidden_bitmap.size.width, 0);
    assert_eq!(hidden_bitmap.size.height, 0);

    assert_cursor_invalidated(&mut cursor_buf);
}

fn assert_cursor_invalidated(cursor_buf: &mut [u64; 32]) {
    // Invalid cursor (frame.cursor == None) writes id = 0 to clear stale cursor state.
    #[expect(
        unsafe_code,
        reason = "testing unsafe write_meta_cursor_invalid on stack-owned buffer"
    )]
    // SAFETY: `cursor_buf` is 8-byte aligned and uniquely owned for `size_of::<[u64; 32]>()`.
    let wrote_invalid = unsafe {
        ffi::write_meta_cursor_invalid(cursor_buf.as_mut_ptr().cast(), size_of::<[u64; 32]>())
    };
    assert!(wrote_invalid);
    #[expect(
        unsafe_code,
        reason = "reading written spa_meta_cursor id back from stack-owned test buffer"
    )]
    // SAFETY: `cursor_buf` was just written by `write_meta_cursor_invalid`.
    let invalid_cursor =
        unsafe { std::ptr::read(cursor_buf.as_ptr().cast::<spa_sys::spa_meta_cursor>()) };
    assert_eq!(invalid_cursor.id, 0);
}

#[test]
fn spa_meta_sync_timeline_writer_preserves_flags_and_points() {
    let mut timeline = ffi::SpaMetaSyncTimeline {
        flags: 0,
        padding: 0,
        acquire_point: 0,
        release_point: 0,
    };
    assert_eq!(size_of::<ffi::SpaMetaSyncTimeline>(), 24);
    #[expect(
        unsafe_code,
        reason = "testing unsafe write_meta_sync_timeline on stack-owned struct"
    )]
    // SAFETY: `&mut timeline` is valid, aligned, and uniquely owned for 24 bytes.
    let wrote = unsafe {
        ffi::write_meta_sync_timeline(
            (&mut timeline as *mut ffi::SpaMetaSyncTimeline).cast(),
            size_of::<ffi::SpaMetaSyncTimeline>(),
            ffi::SpaMetaSyncTimeline {
                flags: ffi::SPA_META_SYNC_TIMELINE_UNSCHEDULED_RELEASE,
                padding: 0,
                acquire_point: 41,
                release_point: 42,
            },
        )
    };
    assert!(wrote);
    assert_eq!(
        timeline.flags,
        ffi::SPA_META_SYNC_TIMELINE_UNSCHEDULED_RELEASE
    );
    assert_eq!(timeline.acquire_point, 41);
    assert_eq!(timeline.release_point, 42);
}
