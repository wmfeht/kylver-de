// SPDX-License-Identifier: MIT

use crate::wgpu;
use kylver_protocol::shm_ring::{
    FrameCommitMeta, ImagePageUpdate, PanelGlassSpec, RingLayout, ShmRingReader, ShmRingWriter,
};
use rune::text::ATLAS_SIZE;
use rune::{
    Color, Cx, El, Env, FontSmoothing, Pixels, Runtime, SurfaceFit, TextStyle, col, el, text,
};

use super::{DEFAULT_MAX_IDLE_RENDERERS, MemfdPanelHost, PanelId};
use crate::atlas_mirror::ATLAS_START_ROWS;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::PanelRenderOutput;

#[derive(Clone)]
struct LabelScene {
    label: &'static str,
    accent: Color,
}

fn label_scene_view(state: &LabelScene, _: &mut Cx<LabelScene>) -> El {
    col()
        .w_full()
        .h_full()
        .fill(Color {
            r: 0.06,
            g: 0.08,
            b: 0.12,
            a: 1.0,
        })
        .child(el().w_full().h(10.0).fill(state.accent))
        .child(
            el().w_full().h(54.0).child(
                text(state.label)
                    .font(TextStyle::new(28.0, 600.0))
                    .color(Color::WHITE),
            ),
        )
}

fn label_runtime(
    label: &'static str,
    [r, g, b]: [f32; 3],
    width: u32,
    height: u32,
) -> Runtime<LabelScene> {
    let mut rt = Runtime::new(
        LabelScene {
            label,
            accent: Color { r, g, b, a: 1.0 },
        },
        label_scene_view,
        (width as f32, height as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    rt
}

fn panel_pixels<'a>(host: &'a MemfdPanelHost, id: PanelId, message: &str) -> &'a [u8] {
    host.panel(id)
        .and_then(|p| p.output())
        .and_then(PanelRenderOutput::as_pixels)
        .expect(message)
}

fn assert_renderer_counts(host: &MemfdPanelHost, attached: usize, idle: usize) {
    assert_eq!(host.memory_stats().attached_renderers, attached);
    assert_eq!(host.memory_stats().idle_pooled_renderers, idle);
}

fn clean_commit(previous: FrameCommitMeta, frame_seq: u32) -> FrameCommitMeta {
    FrameCommitMeta {
        frame_seq,
        atlas_dirty_y_start: 0,
        atlas_dirty_y_end: 0,
        ..previous
    }
}

fn make_ring_pair(name: &str) -> (ShmRingWriter, ShmRingReader) {
    let layout = RingLayout::new(8192, ATLAS_SIZE, ATLAS_SIZE).expect("valid ring layout");
    let writer = ShmRingWriter::create(name, layout).expect("create memfd ring");
    let reader = ShmRingReader::from_fd(
        writer.try_clone_fd().expect("clone memfd"),
        writer.byte_size(),
    )
    .expect("open ShmRingReader");
    (writer, reader)
}

fn write_runtime_commit<S: 'static>(
    rt: &mut Runtime<S>,
    writer: &ShmRingWriter,
    slot_idx: usize,
    frame_seq: u32,
) -> FrameCommitMeta {
    let instance_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let instance_count = writer
        .write_slot_instances(slot_idx, instance_bytes)
        .expect("write instances to ring");

    let atlas_height = u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize))
        .expect("atlas height fits in u32");

    let (dirty_y0, dirty_y1) = if let Some((y0, y1)) = rt.text.atlas.dirty.take() {
        let y1 = y1.min(atlas_height);
        if y0 < y1 {
            let start = (y0 as usize) * (ATLAS_SIZE as usize);
            let end = (y1 as usize) * (ATLAS_SIZE as usize);
            writer
                .write_slot_atlas_rows(slot_idx, y0, y1, &rt.text.atlas.data[start..end])
                .expect("write dirty atlas rows");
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
        atlas_width: ATLAS_SIZE,
        atlas_height,
        glass: PanelGlassSpec::default(),
        wants_next_frame: false,
    }
}

fn bright_rgb(rgba: &[u8], idx: usize, threshold: u8) -> bool {
    rgba[idx] >= threshold || rgba[idx + 1] >= threshold || rgba[idx + 2] >= threshold
}

fn count_bright_pixels(
    rgba: &[u8],
    width: u32,
    rows: std::ops::Range<u32>,
    threshold: u8,
) -> usize {
    let mut lit = 0;
    for y in rows {
        for x in 0..width {
            let idx = ((y * width + x) * 4) as usize;
            if rgba[idx + 3] > 200 && bright_rgb(rgba, idx, threshold) {
                lit += 1;
            }
        }
    }
    lit
}

fn mount_panels(
    host: &mut MemfdPanelHost,
    width: u32,
    height: u32,
) -> Vec<(PanelId, ShmRingWriter)> {
    let mut writers = Vec::new();
    for idx in 1..=12_u64 {
        let id = PanelId(idx);
        host.register_panel(id, format!("panel-{idx}"), width, height)
            .expect("register panel");
        let (writer, reader) = make_ring_pair(&format!("kylver-pool-{idx}"));
        host.attach_ring(id, reader).expect("attach ring");
        writers.push((id, writer));
    }

    // Mounting 12 panels must attach 0 Renderers eagerly!
    let stats0 = host.memory_stats();
    assert_mounted_stats(&stats0);
    assert_eq!(
        stats0.total_target_pixel_bytes,
        12 * (width as usize) * (height as usize) * 4
    );
    writers
}

fn assert_mounted_stats(stats0: &super::PanelHostMemoryStats) {
    assert_eq!(stats0.panel_count, 12);
    assert_eq!(stats0.attached_renderers, 0);
    assert_eq!(stats0.idle_pooled_renderers, 0);
    assert_eq!(stats0.max_idle_renderers, DEFAULT_MAX_IDLE_RENDERERS);
}

fn assert_active_panels(host: &MemfdPanelHost) {
    let stats_active = host.memory_stats();
    assert_eq!(stats_active.attached_renderers, 2);
    assert_eq!(stats_active.idle_pooled_renderers, 0);
    assert!(stats_active.total_atlas_cpu_bytes > 0);
    assert_initial_attachments(host);
}

fn assert_initial_attachments(host: &MemfdPanelHost) {
    assert!(host.panel(PanelId(1)).expect("p1").has_renderer());
    assert!(host.panel(PanelId(2)).expect("p2").has_renderer());
    assert!(!host.panel(PanelId(3)).expect("p3").has_renderer());
}

fn reclaim_second_panel(host: &mut MemfdPanelHost, commit_1: FrameCommitMeta) {
    // Advance 5 frames; touch panel #1 on frame 4 while panel #2 stays idle since frame 0.
    for _ in 0..4 {
        host.advance_frame();
    }
    let commit_1b = clean_commit(commit_1, 2);
    assert!(
        host.ingest_commit(PanelId(1), &commit_1b)
            .expect("render #1 frame 2")
    );
    host.advance_frame();
    assert_eq!(host.frame_counter(), 5);

    // Reclaiming panels idle >= 3 frames must reclaim panel #2 only, keeping panel #1 attached
    // and preserving panel #2's rendered output intact!
    let reclaimed = host.reclaim_idle_renderers(3);
    assert_eq!(reclaimed, 1);
    assert!(host.panel(PanelId(1)).expect("p1").has_renderer());
    assert!(!host.panel(PanelId(2)).expect("p2").has_renderer());
    assert_retained_output(host);
    let stats_after_reclaim = host.memory_stats();
    assert_eq!(stats_after_reclaim.attached_renderers, 1);
    assert_eq!(stats_after_reclaim.idle_pooled_renderers, 1);

    // Explicit release on panel #1 moves its Renderer into the idle pool too.
    assert!(host.release_panel_renderer(PanelId(1)));
    assert!(!host.release_panel_renderer(PanelId(1)));
    assert_renderer_counts(host, 0, 2);
}

fn assert_retained_output(host: &MemfdPanelHost) {
    assert!(
        host.panel(PanelId(2))
            .expect("p2")
            .output()
            .and_then(PanelRenderOutput::as_pixels)
            .is_some(),
        "reclaiming an idle Renderer must keep the panel's rendered output intact"
    );
}

fn render_batch(
    host: &mut MemfdPanelHost,
    rt: &mut Runtime<LabelScene>,
    writers: &[(PanelId, ShmRingWriter)],
    atlas_rows: u32,
) -> Option<FrameCommitMeta> {
    // Render 6 panels concurrently on the current frame.
    let mut last_commit_1 = None;
    for (id, writer) in writers.iter().take(6) {
        rt.text.atlas.dirty = Some((0, atlas_rows));
        let commit = write_runtime_commit(rt, writer, 1, 10);
        assert!(host.ingest_commit(*id, &commit).expect("render batch"));
        if *id == PanelId(1) {
            last_commit_1 = Some(commit);
        }
    }
    assert_renderer_counts(host, 6, 0);

    // Panels active on the current frame MUST NEVER be reclaimed even when threshold == 0.
    assert_eq!(host.reclaim_idle_renderers(0), 0);
    assert_renderer_counts(host, 6, 0);
    last_commit_1
}

fn check_pending_reclamation(host: &mut MemfdPanelHost, last_commit_1: Option<FrameCommitMeta>) {
    // Queue a pending commit on panel #1, then advance a frame: panel #1 has a pending commit
    // and must NOT be reclaimed, while the other 5 idle panels reclaim cleanly (capped at 4).
    let pending_1 = clean_commit(last_commit_1.expect("panel #1 commit recorded"), 11);
    host.queue_commit(PanelId(1), pending_1)
        .expect("queue pending commit on #1");
    host.advance_frame();
    assert_eq!(host.reclaim_idle_renderers(1), 5);
    assert!(
        host.panel(PanelId(1)).expect("p1").has_renderer(),
        "panel with pending_commit must not be reclaimed"
    );
    assert_renderer_counts(host, 1, 4);
}

fn drain_pending_panel(host: &mut MemfdPanelHost) {
    // After encoding panel #1's pending commit and advancing another frame, panel #1 reclaims
    // too while idle_pooled_renderers stays strictly capped at max_idle_renderers (4).
    let mut enc = host
        .context()
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-pending-drain"),
        });
    assert_eq!(
        host.encode_dirty_panels(&mut enc)
            .expect("encode pending #1"),
        1
    );
    let guards = host.take_pending_submit_guards();
    host.context().queue().submit(Some(enc.finish()));
    for guard in guards {
        guard.settle_submitted();
    }
    // Still on the current frame -> must not reclaim yet.
    assert_eq!(host.reclaim_idle_renderers(1), 0);
    host.advance_frame();
    assert_eq!(host.reclaim_idle_renderers(1), 1);

    let stats_capped = host.memory_stats();
    assert_eq!(stats_capped.attached_renderers, 0);
    assert_eq!(stats_capped.idle_pooled_renderers, 4);
    assert!(
        stats_capped.attached_renderers + stats_capped.idle_pooled_renderers
            <= stats_capped.max_idle_renderers
    );

    // Lowering max_idle_renderers immediately trims pooled renderers.
    host.set_max_idle_renderers(2);
    assert_eq!(host.memory_stats().idle_pooled_renderers, 2);
    assert_eq!(host.memory_stats().max_idle_renderers, 2);
}

#[test]
fn twelve_mounted_panels_bound_renderer_vram_via_lazy_checkout_and_idle_reclamation() {
    let width = 160_u32;
    let height = 64_u32;
    let ctx = VulkanHostContext::new_headless_fallback().expect("init fallback Vulkan ctx");
    let mut host = MemfdPanelHost::new_offscreen(ctx);
    assert_eq!(host.max_idle_renderers(), DEFAULT_MAX_IDLE_RENDERERS);
    assert_eq!(host.frame_counter(), 0);

    let writers = mount_panels(&mut host, width, height);
    let mut rt = label_runtime("ACTIVE", [0.2, 0.6, 0.95], width, height);

    // Render only 2 active panels (#1 and #2).
    let commit_1 = write_runtime_commit(&mut rt, &writers[0].1, 0, 1);
    assert!(
        host.ingest_commit(PanelId(1), &commit_1)
            .expect("render #1")
    );
    // Re-mark full atlas dirty for panel #2's independent ring.
    let atlas_rows =
        u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize)).expect("atlas rows");
    rt.text.atlas.dirty = Some((0, atlas_rows));
    let commit_2 = write_runtime_commit(&mut rt, &writers[1].1, 0, 1);
    assert!(
        host.ingest_commit(PanelId(2), &commit_2)
            .expect("render #2")
    );

    assert_active_panels(&host);
    reclaim_second_panel(&mut host, commit_1);
    let last_commit_1 = render_batch(&mut host, &mut rt, &writers, atlas_rows);
    check_pending_reclamation(&mut host, last_commit_1);
    drain_pending_panel(&mut host);
}

fn release_to_single_slot(host: &mut MemfdPanelHost, id: PanelId) {
    assert!(host.release_panel_renderer(id));
    assert_renderer_counts(host, 0, 1);
}

#[test]
fn recycled_renderer_reuploads_full_mirror_atlas_preventing_stale_glyph_corruption() {
    let width = 200_u32;
    let height = 72_u32;

    // Two completely independent CPU-only Rune runtimes with distinct glyph sets ("ALPHA" vs
    // "OMEGA") occupying overlapping top atlas rows `0..N`.
    let mut rt_alpha = label_runtime("ALPHA", [0.10, 0.45, 0.95], width, height);
    let mut rt_omega = label_runtime("OMEGA", [0.95, 0.55, 0.10], width, height);

    let (writer_a, reader_a) = make_ring_pair("kylver-recycle-alpha");
    let (writer_b, reader_b) = make_ring_pair("kylver-recycle-omega");

    let ctx = VulkanHostContext::new_headless_fallback().expect("init fallback Vulkan ctx");
    let mut host = MemfdPanelHost::new_offscreen(ctx);
    // Restrict idle pool to 1 so Panel A and Panel B are guaranteed to share the exact same
    // physical Rune Renderer instance across handoffs.
    host.set_max_idle_renderers(1);

    let panel_a = PanelId(10);
    let panel_b = PanelId(20);
    host.register_panel(panel_a, "alpha", width, height)
        .expect("register alpha");
    host.register_panel(panel_b, "omega", width, height)
        .expect("register omega");
    host.attach_ring(panel_a, reader_a).expect("attach alpha");
    host.attach_ring(panel_b, reader_b).expect("attach omega");

    // 1. Render Panel B ("OMEGA") and capture exact baseline pixels.
    let commit_b1 = write_runtime_commit(&mut rt_omega, &writer_b, 0, 1);
    assert!(commit_b1.atlas_dirty_y_end > 0);
    assert!(host.ingest_commit(panel_b, &commit_b1).expect("render B1"));
    let expected_omega_rgba = panel_pixels(&host, panel_b, "B1 pixels").to_vec();
    assert!(
        count_bright_pixels(&expected_omega_rgba, width, 10..height, 180) > 30,
        "expected visible OMEGA glyph pixels"
    );

    // 2. Release Panel B's Renderer into the 1-slot idle pool.
    release_to_single_slot(&mut host, panel_b);

    // 3. Render Panel A ("ALPHA") — checks out Panel B's recycled Renderer and overwrites its
    //    GPU glyph atlas rows with "ALPHA" glyphs!
    let commit_a1 = write_runtime_commit(&mut rt_alpha, &writer_a, 0, 1);
    assert!(commit_a1.atlas_dirty_y_end > 0);
    assert!(host.ingest_commit(panel_a, &commit_a1).expect("render A1"));
    assert_renderer_counts(&host, 1, 0);
    let alpha_rgba = panel_pixels(&host, panel_a, "A1 pixels").to_vec();
    assert_ne!(
        alpha_rgba, expected_omega_rgba,
        "ALPHA and OMEGA must render distinct pixels"
    );

    // 4. Release Panel A's Renderer (now holding ALPHA glyphs in GPU VRAM) back to the pool.
    release_to_single_slot(&mut host, panel_a);

    // 5. Render Panel B again with `atlas_dirty == 0..0` (zero incremental glyph rows in the
    //    commit). Checkout MUST invalidate Panel B's MirrorAtlas and re-upload Panel B's
    //    cached OMEGA rows onto the recycled Renderer so pixels match OMEGA byte-for-byte!
    let commit_b2 = clean_commit(commit_b1, 2);
    assert!(host.ingest_commit(panel_b, &commit_b2).expect("render B2"));
    assert_renderer_counts(&host, 1, 0);

    let actual_b2_rgba = panel_pixels(&host, panel_b, "B2 pixels");
    assert_eq!(
        actual_b2_rgba,
        expected_omega_rgba.as_slice(),
        "recycled Renderer must re-upload Panel B's MirrorAtlas rows cleanly with zero ALPHA glyph bleed"
    );
}

#[test]
fn unregister_recycles_up_to_cap_and_gpu_reset_drains_idle_pool_cleanly() {
    let width = 128_u32;
    let height = 64_u32;
    let ctx = VulkanHostContext::new_headless_fallback().expect("init fallback Vulkan ctx");
    let mut host = MemfdPanelHost::new_offscreen(ctx);
    host.set_max_idle_renderers(2);

    let mut rt = label_runtime("RESET", [0.3, 0.8, 0.4], width, height);
    let atlas_rows =
        u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize)).expect("atlas rows");

    for idx in 1..=3_u64 {
        let id = PanelId(idx);
        host.register_panel(id, format!("unreg-{idx}"), width, height)
            .expect("register");
        let (writer, reader) = make_ring_pair(&format!("kylver-unreg-{idx}"));
        host.attach_ring(id, reader).expect("attach");
        rt.text.atlas.dirty = Some((0, atlas_rows));
        let commit = write_runtime_commit(&mut rt, &writer, 0, 1);
        assert!(host.ingest_commit(id, &commit).expect("render"));
    }
    assert_renderer_counts(&host, 3, 0);

    // Unregistering recycles warm Renderers into idle_renderers up to max_idle_renderers (2).
    let removed_1 = host.unregister_panel(PanelId(1)).expect("unregister #1");
    assert!(!removed_1.has_renderer());
    assert_eq!(host.memory_stats().idle_pooled_renderers, 1);

    let _ = host.unregister_panel(PanelId(2)).expect("unregister #2");
    assert_eq!(host.memory_stats().idle_pooled_renderers, 2);

    // Third unregister exceeds cap (2), so excess Renderer is dropped instead of growing pool.
    let _ = host.unregister_panel(PanelId(3)).expect("unregister #3");
    assert_eq!(host.memory_stats().idle_pooled_renderers, 2);
    assert_eq!(host.memory_stats().panel_count, 0);

    // Register panel #4, render it (pops 1 warm Renderer, leaving 1 in idle_renderers).
    let p4 = PanelId(4);
    host.register_panel(p4, "survivor", width, height)
        .expect("register #4");
    let (writer_4, reader_4) = make_ring_pair("kylver-survivor-4");
    host.attach_ring(p4, reader_4).expect("attach #4");
    rt.text.atlas.dirty = Some((0, atlas_rows));
    let commit_4 = write_runtime_commit(&mut rt, &writer_4, 0, 1);
    assert!(host.ingest_commit(p4, &commit_4).expect("render #4"));
    let before_rgba = panel_pixels(&host, p4, "p4 before reset").to_vec();
    assert_renderer_counts(&host, 1, 1);

    reset_and_check_survivor(&mut host, p4, commit_4, &before_rgba);
}

fn reset_and_check_survivor(
    host: &mut MemfdPanelHost,
    p4: PanelId,
    commit_4: FrameCommitMeta,
    before_rgba: &[u8],
) {
    // Simulate GPU_LOST + handle_gpu_reset: must drain idle_renderers AND detach old per-panel
    // renderers cleanly before old VkDevice teardown.
    host.context().mark_lost();
    let prev_gen = host.context_generation();
    host.handle_gpu_reset().expect("handle_gpu_reset");
    assert_eq!(host.context_generation(), prev_gen + 1);
    assert_eq!(host.memory_stats().idle_pooled_renderers, 0);
    assert_eq!(host.memory_stats().attached_renderers, 0);

    // Subsequent commit with `0..0` dirty rows must lazily allocate a fresh Renderer on the new
    // VkDevice and reproduce the exact pixels cleanly.
    let commit_4_after = clean_commit(commit_4, 2);
    assert!(
        host.ingest_commit(p4, &commit_4_after)
            .expect("render #4 after reset")
    );
    let after_rgba = panel_pixels(host, p4, "p4 after reset");
    assert_eq!(after_rgba, before_rgba);
    assert_renderer_counts(host, 1, 0);
}

#[derive(Clone)]
struct GrownAtlasScene {
    phase: u8,
}

fn grown_atlas_scene_view(state: &GrownAtlasScene, _: &mut Cx<GrownAtlasScene>) -> El {
    let mut root = col()
        .w_full()
        .h_full()
        .fill(Color {
            r: 0.06,
            g: 0.08,
            b: 0.12,
            a: 1.0,
        })
        .child(
            // Upper band glyphs placed in rows < 256 of the R8 glyph atlas.
            el().w_full().h(40.0).child(
                text("TOP BAND 0123")
                    .font(TextStyle::new(22.0, 600.0))
                    .color(Color::WHITE),
            ),
        );

    let sample = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()_+-=[]{}";
    if state.phase >= 1 {
        // Rasterize large glyph sets so the shelf allocator grows past ATLAS_START_ROWS (256)
        // into rows 256..512+.
        for &sz in &[
            18.0_f32, 24.0, 28.0, 36.0, 42.0, 48.0, 54.0, 60.0, 66.0, 72.0,
        ] {
            root = root.child(
                el().w_full().h(10.0).child(
                    text(sample)
                        .font(TextStyle::new(sz, 400.0))
                        .color(Color::WHITE),
                ),
            );
        }
        // Lower visible marker rendered from glyphs allocated above row 256.
        root =
            root.child(
                el().w_full().h(48.0).child(
                    text("OMEGA-512")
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

fn grow_atlas(
    host: &mut MemfdPanelHost,
    panel_b: PanelId,
    rt_grown: &mut Runtime<GrownAtlasScene>,
    writer_b: &ShmRingWriter,
) -> FrameCommitMeta {
    // 1. Panel B initial frame (< 256 rows), then phase 1 growing past 256 rows.
    let commit_b1 = write_runtime_commit(rt_grown, writer_b, 0, 1);
    assert!(commit_b1.atlas_dirty_y_end <= ATLAS_START_ROWS);
    assert!(host.ingest_commit(panel_b, &commit_b1).expect("render B1"));

    let _ = rt_grown.update_if(|s, tx| {
        s.phase = 1;
        tx.settle();
        true
    });
    let _ = rt_grown.frame(0.016);
    let commit_b2 = write_runtime_commit(rt_grown, writer_b, 1, 2);
    assert!(
        commit_b2.atlas_height > ATLAS_START_ROWS && commit_b2.atlas_dirty_y_end > ATLAS_START_ROWS,
        "Panel B must grow glyph atlas past 256 rows, got height={} dirty={}..{}",
        commit_b2.atlas_height,
        commit_b2.atlas_dirty_y_start,
        commit_b2.atlas_dirty_y_end,
    );
    assert!(host.ingest_commit(panel_b, &commit_b2).expect("render B2"));
    commit_b2
}

fn grown_pixels(host: &MemfdPanelHost, panel_b: PanelId, width: u32, height: u32) -> Vec<u8> {
    let panel = host.panel(panel_b).expect("panel B");
    assert!(panel.atlas().gpu_atlas_height() >= 512);
    assert!(panel.atlas().max_seen_row() > ATLAS_START_ROWS);
    let rgba = panel
        .output()
        .and_then(PanelRenderOutput::as_pixels)
        .expect("B2 pixels")
        .to_vec();
    assert!(
        count_bright_pixels(&rgba, width, 0..40, 180) > 30,
        "expected bright glyphs in upper band (< 256 atlas rows)"
    );
    assert!(
        count_bright_pixels(&rgba, width, 140..height, 180) > 40,
        "expected bright glyphs in lower band (> 256 atlas rows)"
    );
    rgba
}

fn check_grown_replay(
    host: &mut MemfdPanelHost,
    panel_b: PanelId,
    commit_b2: FrameCommitMeta,
    expected_grown_rgba: &[u8],
) {
    // 3. Panel B renders a `0..0` dirty-row commit on that recycled Renderer: both upper
    //    (< 256) and lower (> 256) glyphs must match byte-for-byte with zero ALPHA bleed!
    let commit_b3 = clean_commit(commit_b2, 3);
    assert!(host.ingest_commit(panel_b, &commit_b3).expect("render B3"));
    let actual_b3_rgba = panel_pixels(host, panel_b, "B3 pixels");
    assert_eq!(
        actual_b3_rgba, expected_grown_rgba,
        "recycled Renderer must re-upload both <256 and >256 atlas rows cleanly on 0..0 dirty commit"
    );

    // 4. Also verify checking out a brand-new 256-row Renderer (empty idle pool) onto grown
    //    Panel B with `0..0` dirty rows grows the fresh Renderer's GPU atlas to >= 512 and
    //    reproduces every pixel byte-for-byte!
    host.set_max_idle_renderers(0);
    assert!(host.release_panel_renderer(panel_b));
    assert_eq!(host.memory_stats().idle_pooled_renderers, 0);
    let commit_b4 = clean_commit(commit_b2, 4);
    assert!(host.ingest_commit(panel_b, &commit_b4).expect("render B4"));
    let actual_b4_rgba = panel_pixels(host, panel_b, "B4 pixels");
    assert_eq!(
        actual_b4_rgba, expected_grown_rgba,
        "fresh 256-row Renderer checked out onto >256-row panel must grow and upload all rows cleanly on 0..0 dirty commit"
    );
}

#[test]
fn recycled_renderer_preserves_grown_atlas_past_256_rows_on_zero_dirty_commit() {
    let width = 380_u32;
    let height = 240_u32;

    // Panel B starts with rows < 256, then grows its glyph atlas past ATLAS_START_ROWS (256).
    let mut rt_grown = Runtime::new(
        GrownAtlasScene { phase: 0 },
        grown_atlas_scene_view,
        (width as f32, height as f32),
        Env::new(true, 1.0),
    );
    rt_grown.set_font_smoothing(FontSmoothing::Off);
    let _ = rt_grown.frame(0.0);

    let mut rt_alpha = label_runtime("ALPHA", [0.10, 0.45, 0.95], width, height);

    let (writer_a, reader_a) = make_ring_pair("kylver-grown-alpha");
    let (writer_b, reader_b) = make_ring_pair("kylver-grown-omega");

    let ctx = VulkanHostContext::new_headless_fallback().expect("init fallback Vulkan ctx");
    let mut host = MemfdPanelHost::new_offscreen(ctx);
    host.set_max_idle_renderers(1);

    let panel_a = PanelId(100);
    let panel_b = PanelId(200);
    host.register_panel(panel_a, "alpha-small", width, height)
        .expect("register A");
    host.register_panel(panel_b, "omega-grown", width, height)
        .expect("register B");
    host.attach_ring(panel_a, reader_a).expect("attach A");
    host.attach_ring(panel_b, reader_b).expect("attach B");

    let commit_b2 = grow_atlas(&mut host, panel_b, &mut rt_grown, &writer_b);
    let expected_grown_rgba = grown_pixels(&host, panel_b, width, height);

    // 2. Release Panel B's grown Renderer to the 1-slot idle pool, let Panel A render with
    //    that recycled Renderer (overwriting top GPU atlas rows with ALPHA), then release A.
    assert!(host.release_panel_renderer(panel_b));
    overwrite_glyphs_with_alpha(&mut host, panel_a, &mut rt_alpha, &writer_a);
    check_grown_replay(&mut host, panel_b, commit_b2, &expected_grown_rgba);
}

fn overwrite_glyphs_with_alpha(
    host: &mut MemfdPanelHost,
    panel_a: PanelId,
    rt_alpha: &mut Runtime<LabelScene>,
    writer_a: &ShmRingWriter,
) {
    let commit_a1 = write_runtime_commit(rt_alpha, writer_a, 0, 1);
    assert!(host.ingest_commit(panel_a, &commit_a1).expect("render A1"));
    assert_eq!(host.memory_stats().idle_pooled_renderers, 0);
    assert!(host.release_panel_renderer(panel_a));
    assert_eq!(host.memory_stats().idle_pooled_renderers, 1);
}

#[derive(Clone)]
struct ImgScene {
    pixels: Option<Pixels>,
}

fn img_view(s: &ImgScene, _: &mut Cx<ImgScene>) -> El {
    let mut root = el().w_full().h_full().fill(Color {
        r: 0.05,
        g: 0.05,
        b: 0.08,
        a: 1.0,
    });
    if let Some(px) = s.pixels.as_ref() {
        root = root.child(
            el().size(120.0, 68.0)
                .absolute(20.0, 11.0)
                .pixels_fit(px, SurfaceFit::Fill),
        );
    }
    root
}

fn image_runtime(rgba: [u8; 4], width: u32, height: u32) -> Runtime<ImgScene> {
    let mut buf = Vec::with_capacity(64 * 36 * 4);
    for _ in 0..(64 * 36) {
        buf.extend_from_slice(&rgba);
    }

    let mut rt = Runtime::new(
        ImgScene {
            pixels: Some(Pixels::from_rgba(64, 36, buf)),
        },
        img_view,
        (width as f32, height as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    rt.set_transparent(true);
    let _ = rt.frame(0.0);
    rt
}

fn attach_image_rings(
    host: &mut MemfdPanelHost,
    panel_a: PanelId,
    panel_b: PanelId,
) -> (ShmRingWriter, ShmRingWriter) {
    let layout = RingLayout::with_image_region(256, ATLAS_SIZE, 256, 4 * 1024 * 1024).expect("v2");
    let writer_a = ShmRingWriter::create("img-panel-a", layout).expect("writer A");
    let writer_b = ShmRingWriter::create("img-panel-b", layout).expect("writer B");
    host.attach_ring(
        panel_a,
        ShmRingReader::from_fd(writer_a.try_clone_fd().expect("fd A"), writer_a.byte_size())
            .expect("reader A"),
    )
    .expect("attach A");
    host.attach_ring(
        panel_b,
        ShmRingReader::from_fd(writer_b.try_clone_fd().expect("fd B"), writer_b.byte_size())
            .expect("reader B"),
    )
    .expect("attach B");
    (writer_a, writer_b)
}

fn write_img_commit(
    rt: &mut Runtime<ImgScene>,
    writer: &ShmRingWriter,
    (slot_idx, frame_seq): (usize, u32),
    send_full_images: bool,
) -> FrameCommitMeta {
    let meta = write_runtime_commit(rt, writer, slot_idx, frame_seq);
    let page_count = rt.images.pages.len() as u32;
    let updates: Vec<ImagePageUpdate<'_>> = if send_full_images {
        rt.images
            .pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.is_active())
            .map(|(idx, p)| ImagePageUpdate {
                page_idx: idx as u32,
                active: true,
                width: p.width,
                height: p.height,
                dirty_y_start: 0,
                dirty_y_end: p.height,
                rgba: p.data(),
            })
            .collect()
    } else {
        Vec::new()
    };
    writer
        .write_slot_image_delta(slot_idx, send_full_images, page_count, &updates)
        .expect("write image delta");
    meta
}

fn assert_magenta(a1_rgba: &[u8], center_idx: usize) {
    assert!(
        a1_rgba[center_idx] > 180
            && a1_rgba[center_idx + 1] < 80
            && a1_rgba[center_idx + 2] > 150
            && a1_rgba[center_idx + 3] > 240,
        "expected vivid magenta wallpaper pixels at center of Panel A, got {:?}",
        &a1_rgba[center_idx..center_idx + 4]
    );
}

fn assert_cyan(b1_rgba: &[u8], center_idx: usize) {
    assert!(
        b1_rgba[center_idx] < 80 && b1_rgba[center_idx + 1] > 170 && b1_rgba[center_idx + 2] > 180,
        "expected vivid cyan wallpaper pixels at center of Panel B, got {:?}",
        &b1_rgba[center_idx..center_idx + 4]
    );
}

#[test]
fn memfd_panel_host_renders_kind_image_textures_and_survives_renderer_recycling_and_gpu_reset() {
    let ctx = VulkanHostContext::new().expect("create VulkanHostContext");
    let mut host = MemfdPanelHost::new_offscreen(ctx);
    host.set_max_idle_renderers(1);

    let (width, height) = (160_u32, 90_u32);
    let panel_a = PanelId(201);
    let panel_b = PanelId(202);
    host.register_panel(panel_a, "wallpaper-a", width, height)
        .expect("register A");
    host.register_panel(panel_b, "wallpaper-b", width, height)
        .expect("register B");

    let mut rt_a = image_runtime([230, 35, 195, 255], width, height);
    let mut rt_b = image_runtime([25, 215, 235, 255], width, height);
    let (writer_a, writer_b) = attach_image_rings(&mut host, panel_a, panel_b);

    // 1. Render Panel A (magenta image): center pixel must be vivid magenta, NOT dark bg!
    let c_a1 = write_img_commit(&mut rt_a, &writer_a, (0, 1), true);
    assert!(host.ingest_commit(panel_a, &c_a1).expect("ingest A1"));
    let a1_rgba = panel_pixels(&host, panel_a, "A1 pixels").to_vec();
    let center_idx = ((height / 2) * width + (width / 2)) as usize * 4;
    assert_magenta(&a1_rgba, center_idx);

    // 2. Release Panel A's Renderer, let Panel B (cyan) borrow that recycled Renderer, then release B.
    assert!(host.release_panel_renderer(panel_a));
    let c_b1 = write_img_commit(&mut rt_b, &writer_b, (0, 1), true);
    assert!(host.ingest_commit(panel_b, &c_b1).expect("ingest B1"));
    let b1_rgba = panel_pixels(&host, panel_b, "B1 pixels").to_vec();
    assert_cyan(&b1_rgba, center_idx);
    assert!(host.release_panel_renderer(panel_b));

    // 3. Re-render Panel A with 0 incremental image updates on the recycled Renderer (which
    //    previously held Panel B's cyan texture): Panel A must still paint exact magenta!
    let c_a2 = write_img_commit(&mut rt_a, &writer_a, (1, 2), false);
    assert!(host.ingest_commit(panel_a, &c_a2).expect("ingest A2"));
    let a2_rgba = panel_pixels(&host, panel_a, "A2 pixels");
    assert_eq!(
        a2_rgba,
        a1_rgba.as_slice(),
        "recycled Renderer must re-upload Panel A's mirrored ImageAtlas pages with zero cyan bleed"
    );

    // 4. GPU reset recovery: re-rendering Panel A with 0 incremental image updates must
    //    reproduce the exact magenta image on the recreated VkDevice.
    host.handle_gpu_reset().expect("handle gpu reset");
    let c_a3 = write_img_commit(&mut rt_a, &writer_a, (0, 3), false);
    assert!(host.ingest_commit(panel_a, &c_a3).expect("ingest A3"));
    let a3_rgba = panel_pixels(&host, panel_a, "A3 pixels");
    assert_eq!(
        a3_rgba,
        a1_rgba.as_slice(),
        "GPU reset recovery must re-upload mirrored ImageAtlas pages cleanly"
    );
}

#[derive(Clone, Copy)]
struct HoverButtonScene {
    hovered: bool,
}

fn hover_scene_view(state: &HoverButtonScene, _: &mut Cx<HoverButtonScene>) -> El {
    let btn_color = if state.hovered {
        Color {
            r: 0.9,
            g: 0.3,
            b: 0.2,
            a: 1.0,
        }
    } else {
        Color {
            r: 0.2,
            g: 0.2,
            b: 0.25,
            a: 1.0,
        }
    };
    el().w_full()
        .h_full()
        .fill(Color {
            r: 0.08,
            g: 0.08,
            b: 0.1,
            a: 1.0,
        })
        .child(
            el().key("btn")
                .pin(Some(300.0), Some(200.0), None, None)
                .size(48.0, 28.0)
                .fill(btn_color),
        )
}

#[test]
fn memfd_panel_host_tracks_tight_partial_damage_for_button_updates() {
    let ctx = VulkanHostContext::new().expect("create VulkanHostContext");
    let mut host = MemfdPanelHost::new_internal_texture(ctx);
    let id = PanelId(301);
    let (width, height) = (640_u32, 360_u32);
    host.register_panel(id, "partial-hover", width, height)
        .expect("register");
    let (writer, reader) = make_ring_pair("kylver-partial-hover");
    host.attach_ring(id, reader).expect("attach ring");

    let mut rt = Runtime::new(
        HoverButtonScene { hovered: false },
        hover_scene_view,
        (width as f32, height as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    let c1 = write_runtime_commit(&mut rt, &writer, 0, 1);
    host.ingest_commit(id, &c1).expect("ingest 1");

    rt.update(|s, _| s.hovered = true);
    let _ = rt.frame(0.016);
    let c2 = write_runtime_commit(&mut rt, &writer, 1, 2);
    host.ingest_commit(id, &c2).expect("ingest 2");

    let surf = host.panel(id).expect("panel");
    let rects = surf
        .damage_since(1)
        .expect("small button hover must produce bounded partial damage");
    let [dmg] = rects.as_slice() else {
        panic!("expected single tight damage rect, got {rects:?}");
    };
    assert!(
        dmg.x <= 300
            && dmg.y <= 200
            && dmg.right() >= 348
            && dmg.bottom() >= 228
            && dmg.width <= 64
            && dmg.height <= 44,
        "damage rect must tightly bound button: {dmg:?}"
    );
    assert_eq!(surf.damage_since(2), Some(Vec::new()));
    assert_eq!(surf.damage_since(99), None);
}

#[test]
fn superseded_image_commit_and_glyph_overwrite_force_full_panel_damage() {
    let ctx = VulkanHostContext::new().expect("create VulkanHostContext");
    let mut host = MemfdPanelHost::new_internal_texture(ctx);
    let id = PanelId(302);
    let (width, height) = (160_u32, 90_u32);
    host.register_panel(id, "superseded-img", width, height)
        .expect("register");
    let layout = RingLayout::with_image_region(256, ATLAS_SIZE, 256, 4 * 1024 * 1024).expect("v2");
    let writer = ShmRingWriter::create("kylver-superseded-img", layout).expect("writer");
    let reader = ShmRingReader::from_fd(writer.try_clone_fd().expect("fd"), writer.byte_size())
        .expect("reader");
    host.attach_ring(id, reader).expect("attach ring");

    let mut rt = image_runtime([230, 35, 195, 255], width, height);
    let c1 = write_img_commit(&mut rt, &writer, (0, 1), true);
    host.ingest_commit(id, &c1).expect("ingest 1");

    // Queue commit 2 with an in-place image update, then supersede it with commit 3 carrying
    // no image delta before encoding: damage_since(1) must fail closed to full damage (`None`).
    let c2 = write_img_commit(&mut rt, &writer, (1, 2), true);
    let c3 = write_img_commit(&mut rt, &writer, (0, 3), false);
    host.queue_commit(id, c2).expect("queue 2");
    host.queue_commit(id, c3).expect("queue 3 supersedes 2");
    let mut encoder = host
        .context()
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    host.encode_dirty_panels(&mut encoder).expect("encode 3");
    drop(host.take_pending_submit_guards());
    assert_eq!(host.panel(id).expect("panel").damage_since(1), None);

    // A glyph atlas overwrite (`y0 < prev_max_seen_row`) must also fail closed to full damage.
    let rows = vec![0_u8; 16 * (ATLAS_SIZE as usize)];
    writer
        .write_slot_atlas_rows(c3.slot_idx as usize, 0, 16, &rows)
        .expect("write glyph rows");
    let mut c4 = c3;
    c4.frame_seq = 4;
    c4.atlas_height = 64;
    c4.atlas_dirty_y_start = 0;
    c4.atlas_dirty_y_end = 16;
    host.ingest_commit(id, &c4).expect("ingest 4");
    let mut c5 = c4;
    c5.frame_seq = 5;
    c5.atlas_dirty_y_start = 0;
    c5.atlas_dirty_y_end = 8;
    host.ingest_commit(id, &c5).expect("ingest 5 overwrite");
    assert_eq!(host.panel(id).expect("panel").damage_since(4), None);
}

#[test]
fn unregister_old_panel_does_not_erase_newer_key_owner() {
    let ctx = VulkanHostContext::new().expect("create VulkanHostContext");
    let mut host = MemfdPanelHost::new_internal_texture(ctx);
    let old_id = PanelId(401);
    let new_id = PanelId(402);

    host.register_panel(old_id, "luau-panel", 64, 64)
        .expect("register old panel");
    assert_eq!(host.panel_id_by_key("luau-panel"), Some(old_id));

    host.register_panel(new_id, "luau-panel", 64, 64)
        .expect("register replacement panel with same key");
    assert_eq!(host.panel_id_by_key("luau-panel"), Some(new_id));

    assert!(host.unregister_panel(old_id).is_some());
    assert_eq!(
        host.panel_id_by_key("luau-panel"),
        Some(new_id),
        "unregistering superseded PanelId must preserve the active key owner"
    );

    assert!(host.unregister_panel(new_id).is_some());
    assert_eq!(host.panel_id_by_key("luau-panel"), None);
}

#[test]
fn encode_desktop_panel_drains_superseded_pending_commit_before_encode_dirty_panels() {
    let width = 64_u32;
    let height = 64_u32;
    let ctx = VulkanHostContext::new_headless_fallback().expect("init fallback Vulkan ctx");
    let mut mesh_host = crate::desktop_mesh::DesktopMeshHost::new(&ctx).expect("desktop mesh host");
    let mut host = MemfdPanelHost::new_offscreen(ctx);
    let id = PanelId(403);
    host.register_panel(id, "desktop-superseded", width, height)
        .expect("register desktop panel");
    let (writer, reader) = make_ring_pair("kylver-desktop-superseded");
    host.attach_ring(id, reader).expect("attach ring");

    let mut rt = label_runtime("DESK", [0.9, 0.8, 0.2], width, height);
    let superseded = write_runtime_commit(&mut rt, &writer, 0, 1);
    host.queue_commit(id, superseded)
        .expect("queue superseded commit");
    assert!(host.panel(id).expect("panel").pending_commit.is_some());

    let plane = crate::desktop_mesh::RetainedDesktopPlane::from_revision(
        kylver_protocol::desktop_widgets::DesktopSceneRevision {
            header: kylver_protocol::desktop_widgets::DesktopSceneHeader {
                scene_seq: 1,
                generation: 1,
                resource_epoch: 1,
                widget_count: 0,
                mesh_count: 0,
                track_count: 0,
                draw_range_count: 0,
            },
            widgets: Vec::new(),
            meshes: Vec::new(),
            tracks: Vec::new(),
            draw_ranges: Vec::new(),
        },
    )
    .expect("empty retained plane");

    let mut encoder = host
        .context()
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    mesh_host.begin_frame();
    let ok = host
        .encode_desktop_panel(
            crate::DesktopPanelEncodeReq {
                panel_id: id,
                commit: None,
                plane: &plane,
            },
            &mut mesh_host,
            &mut encoder,
        )
        .expect("encode desktop panel");
    assert!(ok);
    assert!(host.panel(id).expect("panel").pending_commit.is_none());
    let encoded_dirty = host
        .encode_dirty_panels(&mut encoder)
        .expect("encode dirty panels");
    assert_eq!(encoded_dirty, 0);
}
