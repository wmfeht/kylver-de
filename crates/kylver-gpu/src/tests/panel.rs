// SPDX-License-Identifier: MIT

//! CPU Rune producer and readback checks for the shared panel ring.
use crate::{ATLAS_START_ROWS, MemfdPanelHost, PanelId, PanelRenderOutput};
use kylver_protocol::shm_ring::{FrameCommitMeta, PanelGlassSpec, ShmRingWriter};
use rune::text::ATLAS_SIZE;
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};
use std::ops::Range;

#[derive(Clone)]
pub(super) struct PanelScene {
    phase: u8,
}

fn panel_scene_view(state: &PanelScene, _: &mut Cx<PanelScene>) -> El {
    let mut root = col()
        .w_full()
        .h_full()
        .fill(Color {
            r: 0.08,
            g: 0.10,
            b: 0.14,
            a: 1.0,
        })
        .child(
            // Top colored banner rectangle
            el().w_full().h(28.0).fill(Color {
                r: 0.15,
                g: 0.50,
                b: 0.95,
                a: 1.0,
            }),
        )
        .child(
            // Primary text rendered in the upper band (rows < 256 of the atlas)
            el().w_full().h(40.0).child(
                text("ALPHA KYLVER 12:34")
                    .font(TextStyle::new(22.0, 500.0))
                    .color(Color::WHITE),
            ),
        );

    if state.phase >= 1 {
        // Phase 1: fill shelves within rows < 256 so earlier shelves are occupied.
        root = add_glyph_rows(root, &[18.0, 24.0, 28.0]);
    }

    if state.phase >= 2 {
        // Phase 2: rasterize large new glyphs pushing Rune's shelf allocator past
        // ATLAS_START_ROWS (256) into rows 256..512+ without modifying ALPHA's rows (< 30).
        root = add_glyph_rows(root, &[36.0, 42.0, 48.0, 54.0, 60.0, 66.0, 72.0]);
        // Dedicated visible marker line rendered below the upper bands.
        root = root.child(
            el().w_full()
                .h(48.0)
                .child(
                    text("OMEGA")
                        .font(TextStyle::new(38.0, 600.0))
                        .color(Color {
                            r: 1.0,
                            g: 0.85,
                            b: 0.20,
                            a: 1.0,
                        }),
                ),
        );
    }

    root
}

fn add_glyph_rows(mut root: El, sizes: &[f32]) -> El {
    let sample = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()_+-=[]{}";

    for &sz in sizes {
        root = root.child(
            el().w_full().h(12.0).child(
                text(sample)
                    .font(TextStyle::new(sz, 400.0))
                    .color(Color::WHITE),
            ),
        );
    }
    root
}

pub(super) fn runtime(width: u32, height: u32) -> Runtime<PanelScene> {
    let mut rt = Runtime::new(
        PanelScene { phase: 0 },
        panel_scene_view,
        (width as f32, height as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    rt
}

fn bright_channel(rgb: [u8; 3], threshold: u8) -> bool {
    rgb.into_iter().any(|channel| channel >= threshold)
}

pub(super) fn count_bright_pixels(
    rgba: &[u8],
    width: u32,
    rows: Range<u32>,
    threshold: u8,
) -> usize {
    let mut count = 0;
    for y in rows {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            let r = rgba[idx];
            let g = rgba[idx + 1];
            let b = rgba[idx + 2];
            let a = rgba[idx + 3];
            if a > 200 && bright_channel([r, g, b], threshold) {
                count += 1;
            }
        }
    }
    count
}

pub(super) fn write_runtime_frame_to_ring<S: 'static>(
    rt: &mut Runtime<S>,
    writer: &ShmRingWriter,
    (slot_idx, frame_seq): (usize, u32),
    glass: PanelGlassSpec,
) -> FrameCommitMeta {
    let instance_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let instance_count = writer
        .write_slot_instances(slot_idx, instance_bytes)
        .expect("write instances to memfd ring");

    let atlas_width = ATLAS_SIZE;
    let atlas_height = u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize))
        .expect("atlas height fits in u32");

    let (dirty_y0, dirty_y1) = if let Some((y0, y1)) = rt.text.atlas.dirty.take() {
        let y1 = y1.min(atlas_height);
        if y0 < y1 {
            let start = (y0 as usize) * (ATLAS_SIZE as usize);
            let end = (y1 as usize) * (ATLAS_SIZE as usize);
            writer
                .write_slot_atlas_rows(slot_idx, y0, y1, &rt.text.atlas.data[start..end])
                .expect("write dirty R8 atlas rows to memfd ring");
            (y0, y1)
        } else {
            (0, 0)
        }
    } else {
        (0, 0)
    };

    FrameCommitMeta {
        slot_idx: u32::try_from(slot_idx).expect("slot index fits in u32"),
        frame_seq,
        instance_count,
        atlas_dirty_y_start: dirty_y0,
        atlas_dirty_y_end: dirty_y1,
        atlas_width,
        atlas_height,
        glass,
        wants_next_frame: rt.animating,
    }
}

pub(super) fn advance_phase(rt: &mut Runtime<PanelScene>, phase: u8) {
    let _ = rt.update_if(|s, tx| {
        s.phase = phase;
        tx.settle();
        true
    });
    let _ = rt.frame(0.016);
}

pub(super) fn initial_label_pixels(
    host: &MemfdPanelHost,
    panel_id: PanelId,
    glass_1: PanelGlassSpec,
    (width, height): (u32, u32),
) -> usize {
    let panel = host.panel(panel_id).expect("panel exists");
    assert_eq!(panel.render_count(), 1);
    assert_eq!(panel.last_frame_seq(), Some(1));
    assert_eq!(panel.glass_spec(), glass_1);

    assert_eq!(panel.atlas().gpu_atlas_height(), ATLAS_START_ROWS);

    let rgba = panel
        .output()
        .and_then(PanelRenderOutput::as_pixels)
        .expect("offscreen panel must produce RGBA pixels");
    assert_eq!(rgba.len(), (width * height * 4) as usize);

    // Verify top blue banner rect rendered at (10, 10)
    let banner_idx = ((10 * width + 10) * 4) as usize;
    assert!(
        rgba[banner_idx + 2] > 180 && rgba[banner_idx + 3] > 240,
        "expected bright blue banner pixel, got {:?}",
        &rgba[banner_idx..banner_idx + 4]
    );

    // Verify "ALPHA KYLVER 12:34" text glyphs rendered inside y = 28..68
    let lit = count_bright_pixels(rgba, width, 28..68, 180);
    assert!(
        lit > 40,
        "expected visible white glyph pixels in ALPHA band, got {lit}"
    );
    lit
}

pub(super) fn check_duplicate(
    host: &mut MemfdPanelHost,
    panel_id: PanelId,
    commit_1: &FrameCommitMeta,
) {
    // --- Unchanged frame_seq: must skip ALL GPU work ---
    let rendered_dup = host
        .ingest_commit(panel_id, commit_1)
        .expect("duplicate frame_seq must succeed");
    assert!(
        !rendered_dup,
        "unchanged frame_seq must skip GPU work and return Ok(false)"
    );
    assert_eq!(
        host.panel(panel_id).expect("panel").render_count(),
        1,
        "render_count must not increment when frame_seq is unchanged"
    );
}

pub(super) fn check_growth(commit_1: &FrameCommitMeta, commit_3: &FrameCommitMeta) {
    assert!(
        commit_3.atlas_height > ATLAS_START_ROWS,
        "expected atlas height to grow past 256 rows, got {}",
        commit_3.atlas_height
    );
    assert!(
        commit_3.atlas_dirty_y_start >= commit_1.atlas_dirty_y_end,
        "expected frame 3 dirty band ({}..{}) to NOT overlap ALPHA's rows (0..{}), proving MirrorAtlas preserves earlier rows on growth",
        commit_3.atlas_dirty_y_start,
        commit_3.atlas_dirty_y_end,
        commit_1.atlas_dirty_y_end,
    );
    assert!(
        commit_3.atlas_dirty_y_end > ATLAS_START_ROWS,
        "expected newly rasterized dirty rows past 256, got {}..{}",
        commit_3.atlas_dirty_y_start,
        commit_3.atlas_dirty_y_end
    );
}

pub(super) fn check_grown_label(
    host: &MemfdPanelHost,
    panel_id: PanelId,
    (width, height): (u32, u32),
    alpha_band_pixels_frame1: usize,
) {
    let panel = host.panel(panel_id).expect("panel exists");
    assert_eq!(panel.render_count(), 3);
    assert!(
        panel.atlas().gpu_atlas_height() >= 512,
        "mirror atlas GPU height should grow to at least 512, got {}",
        panel.atlas().gpu_atlas_height()
    );

    let rgba_3 = panel
        .output()
        .and_then(PanelRenderOutput::as_pixels)
        .expect("frame 3 RGBA pixels");
    // Verify original "ALPHA KYLVER 12:34" glyphs in rows < 30 survived the 256 -> 512+
    // texture recreation intact even though frame 3 did NOT resend rows 0..30!
    let alpha_band_pixels_frame3 = count_bright_pixels(rgba_3, width, 28..68, 180);
    assert_eq!(
        alpha_band_pixels_frame3, alpha_band_pixels_frame1,
        "ALPHA glyphs from rows < 256 must survive atlas texture growth (256 -> 512+) without corruption"
    );
    // Verify newly added glyphs rendered below y = 68
    let grown_region_pixels = count_bright_pixels(rgba_3, width, 68..height, 180);
    assert!(
        grown_region_pixels > 100,
        "expected visible glyphs from grown atlas rows > 256, got {grown_region_pixels}"
    );
}
