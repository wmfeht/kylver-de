// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::{
    FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader, ShmRingWriter,
};
use rune::text::ATLAS_SIZE;

use crate::{ATLAS_START_ROWS, MirrorAtlas};

fn check_atlas_rows(mirror: &MirrorAtlas, height: u32, max_row: u32, dirty: (u32, u32)) {
    assert_eq!(mirror.gpu_atlas_height(), height);
    assert_eq!(mirror.max_seen_row(), max_row);
    assert_eq!(mirror.atlas().dirty, Some(dirty));
}

#[test]
fn mirror_atlas_handles_narrow_rings_growth_steps_and_invalidate() {
    let layout = RingLayout::new(8, 1024, 1024).expect("narrow ring layout");
    let writer = ShmRingWriter::create("kylver-atlas-unit", layout).expect("writer");
    let reader = ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
        .expect("reader");

    let mut mirror = MirrorAtlas::new();
    assert_eq!(mirror.gpu_atlas_height(), ATLAS_START_ROWS);
    assert_eq!(mirror.max_seen_row(), 0);

    // Write rows 4..20 with marker byte 0xAB
    let rows_a = vec![0xAB_u8; 1024 * 16];
    writer
        .write_slot_atlas_rows(0, 4, 20, &rows_a)
        .expect("write rows_a");
    let meta_a = FrameCommitMeta {
        slot_idx: 0,
        frame_seq: 1,
        instance_count: 0,
        atlas_dirty_y_start: 4,
        atlas_dirty_y_end: 20,
        atlas_width: 1024,
        atlas_height: 128,
        glass: PanelGlassSpec::default(),
        wants_next_frame: false,
    };
    assert!(mirror.sync_from_ring(&reader, &meta_a).expect("sync a"));
    check_atlas_rows(&mirror, 256, 20, (4, 20));
    assert_eq!(mirror.atlas().data[4 * ATLAS_SIZE as usize], 0xAB);
    assert_eq!(mirror.atlas().data[4 * ATLAS_SIZE as usize + 1023], 0xAB);
    assert_eq!(mirror.atlas().data[4 * ATLAS_SIZE as usize + 1024], 0);

    // Simulate Renderer consuming dirty rows
    mirror.atlas_mut().dirty = None;

    // Grow atlas height from 256 -> 512 with new rows 260..280
    let rows_b = vec![0xCD_u8; 1024 * 20];
    writer
        .write_slot_atlas_rows(1, 260, 280, &rows_b)
        .expect("write rows_b");
    let meta_b = FrameCommitMeta {
        slot_idx: 1,
        frame_seq: 2,
        instance_count: 0,
        atlas_dirty_y_start: 260,
        atlas_dirty_y_end: 280,
        atlas_width: 1024,
        atlas_height: 512,
        glass: PanelGlassSpec::default(),
        wants_next_frame: false,
    };
    assert!(mirror.sync_from_ring(&reader, &meta_b).expect("sync b"));
    // Critical: dirty must widen back to row 0 so rows 4..20 are uploaded into the new 512 texture!
    check_atlas_rows(&mirror, 512, 280, (0, 280));
    assert_eq!(mirror.atlas().data[4 * ATLAS_SIZE as usize], 0xAB);
    assert_eq!(mirror.atlas().data[260 * ATLAS_SIZE as usize], 0xCD);

    // Invalidate resets GPU height tracking and marks 0..280 dirty
    mirror.atlas_mut().dirty = None;
    mirror.invalidate();
    assert_eq!(mirror.gpu_atlas_height(), 256);
    assert_eq!(mirror.atlas().dirty, Some((0, 280)));
}

#[test]
fn mirror_atlas_invalidate_clears_stale_dirty_when_empty() {
    let mut mirror = MirrorAtlas::new();
    assert_eq!(mirror.max_seen_row(), 0);
    // Simulate a stale dirty band when no rows were ever tracked by `sync_from_ring`.
    mirror.atlas_mut().dirty = Some((0, 16));
    mirror.invalidate();
    assert_eq!(mirror.atlas().dirty, None);
    assert_eq!(mirror.gpu_atlas_height(), ATLAS_START_ROWS);
}
