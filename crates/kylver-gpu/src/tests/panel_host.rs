// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::{
    FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader, ShmRingWriter,
};
use rune::text::ATLAS_SIZE;

use super::panel::{self, count_bright_pixels, runtime, write_runtime_frame_to_ring};
use crate::{
    ATLAS_START_ROWS, DRM_FORMAT_ABGR8888, GpuError, MemfdPanelHost, PanelId, PanelRenderOutput,
    VulkanHostContext,
};

#[test]
fn memfd_panel_host_end_to_end_renders_text_skips_unchanged_and_grows_atlas_past_256() {
    let width = 420_u32;
    let height = 320_u32;

    // Producer (GPU-free CPU-only Rune runtime with FontSmoothing::Off)
    let mut rt = runtime(width, height);
    assert!(
        !rt.instances.is_empty(),
        "CPU-only Rune runtime must emit instances"
    );
    assert!(
        rt.text.atlas.dirty.is_some(),
        "FontSmoothing::Off must rasterize glyphs into CPU atlas.data"
    );

    // Shared double-buffered memfd ring sized for full 2048x2048 R8 glyph atlas
    let layout = RingLayout::new(8192, ATLAS_SIZE, ATLAS_SIZE).expect("valid ring layout");
    let writer = ShmRingWriter::create("kylver-gpu-e2e", layout).expect("create memfd ring");
    let reader = ShmRingReader::from_fd(
        writer.try_clone_fd().expect("clone memfd"),
        writer.byte_size(),
    )
    .expect("open ShmRingReader");

    // Consumer (host GPU context + MemfdPanelHost in deterministic offscreen RGBA8 mode)
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = MemfdPanelHost::new_offscreen(ctx);
    let panel_id = PanelId(1);
    host.register_panel(panel_id, "e2e-panel", width, height)
        .expect("register panel");
    assert_eq!(host.panel_id_by_key("e2e-panel"), Some(panel_id));
    host.attach_ring(panel_id, reader).expect("attach ring");

    // --- Frame 1: initial text + banner rect (atlas height <= 256) ---
    let glass_1 = PanelGlassSpec {
        blur_px: 14,
        opacity_u8: 230,
    };
    let commit_1 = write_runtime_frame_to_ring(&mut rt, &writer, (0, 1), glass_1);
    assert!(
        commit_1.atlas_dirty_y_end > 0 && commit_1.atlas_dirty_y_end <= ATLAS_START_ROWS,
        "initial simple label should fit within first 256 atlas rows, got {:?}",
        (commit_1.atlas_dirty_y_start, commit_1.atlas_dirty_y_end)
    );

    let rendered_1 = host
        .ingest_commit(panel_id, &commit_1)
        .expect("ingest frame 1");
    assert!(rendered_1, "first commit must execute GPU render");

    let alpha_band_pixels_frame1 =
        panel::initial_label_pixels(&host, panel_id, glass_1, (width, height));
    panel::check_duplicate(&mut host, panel_id, &commit_1);

    // --- Frame 2: fill shelves below row 256 so ALPHA's rows (< 30) are untouched next ---
    panel::advance_phase(&mut rt, 1);
    let commit_2 = write_runtime_frame_to_ring(&mut rt, &writer, (1, 2), glass_1);
    assert!(
        commit_2.atlas_height <= ATLAS_START_ROWS,
        "phase 1 should still fit within 256 rows, got {}",
        commit_2.atlas_height
    );
    assert!(
        host.ingest_commit(panel_id, &commit_2)
            .expect("ingest frame 2")
    );

    // --- Frame 3: grow glyph atlas past 256 rows (256 -> 512+) ---
    // Mutate state so Rune rasterizes many new large glyphs strictly past ALPHA's rows while
    // keeping the original "ALPHA KYLVER 12:34" glyphs from rows < 30 live. Notice
    // `commit_3.atlas_dirty_y_start >= commit_1.atlas_dirty_y_end`, so the memfd commit does
    // NOT resend ALPHA's rows — MirrorAtlas MUST widen dirty to `0..upload_end` when growing
    // past `ATLAS_START_ROWS` (256) so ALPHA's rows in `0..256` are NOT lost!
    panel::advance_phase(&mut rt, 2);

    let commit_3 = write_runtime_frame_to_ring(&mut rt, &writer, (0, 3), glass_1);
    panel::check_growth(&commit_1, &commit_3);

    let rendered_3 = host
        .ingest_commit(panel_id, &commit_3)
        .expect("ingest grown-atlas frame 3");
    assert!(rendered_3, "frame 3 must render");

    panel::check_grown_label(&host, panel_id, (width, height), alpha_band_pixels_frame1);
}

#[test]
fn gpu_lost_and_recreate_recovers_panels_and_reuploads_atlas() {
    let width = 160_u32;
    let height = 80_u32;

    let mut rt = runtime(width, height);

    let layout = RingLayout::new(1024, ATLAS_SIZE, ATLAS_SIZE).expect("layout");
    let writer = ShmRingWriter::create("kylver-gpu-reset", layout).expect("writer");
    let reader = ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
        .expect("reader");

    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    assert!(!ctx.supports_dmabuf_export());
    let mut host = MemfdPanelHost::new_offscreen(ctx);
    let id = PanelId(7);
    host.register_panel(id, "reset-panel", width, height)
        .expect("register");
    host.attach_ring(id, reader).expect("attach");

    let commit_1 = write_runtime_frame_to_ring(&mut rt, &writer, (0, 1), PanelGlassSpec::default());
    assert!(host.ingest_commit(id, &commit_1).expect("frame 1"));
    let before_lit = {
        let rgba = host
            .panel(id)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("pixels before reset");
        count_bright_pixels(rgba, width, 28..68, 180)
    };
    assert!(before_lit > 20);

    // Simulate GPU_LOST
    host.context().mark_lost();
    assert!(host.gpu_lost());
    assert!(matches!(
        host.ingest_commit(id, &commit_1),
        Err(GpuError::DeviceLost)
    ));

    // Recover via handle_gpu_reset() — even a commit with ZERO new dirty atlas rows must still
    // re-upload the cached MirrorAtlas rows (0..max_seen_row) onto the recreated GPU texture!
    host.handle_gpu_reset().expect("GPU reset recovery");
    assert!(!host.gpu_lost());

    let commit_after_reset = FrameCommitMeta {
        atlas_dirty_y_start: 0,
        atlas_dirty_y_end: 0,
        frame_seq: 2,
        ..commit_1
    };
    assert!(
        host.ingest_commit(id, &commit_after_reset)
            .expect("frame after reset")
    );
    let after_lit = {
        let rgba = host
            .panel(id)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("pixels after reset");
        count_bright_pixels(rgba, width, 28..68, 180)
    };
    assert_eq!(
        after_lit, before_lit,
        "glyphs must render identically after GPU_LOST recovery"
    );
}

#[test]
fn host_default_mode_exports_dmabuf_when_supported_or_falls_back_to_pixels() {
    let width = 128_u32;
    let height = 64_u32;

    let mut rt = runtime(width, height);

    let layout = RingLayout::new(1024, ATLAS_SIZE, ATLAS_SIZE).expect("layout");
    let writer = ShmRingWriter::create("kylver-dmabuf-test", layout).expect("writer");
    let reader = ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
        .expect("reader");

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = MemfdPanelHost::new(ctx);
    let id = PanelId(42);
    host.register_panel(id, "dmabuf-panel", width, height)
        .expect("register");
    host.attach_ring(id, reader).expect("attach");

    let initial_gen = host
        .panel(id)
        .expect("panel registered")
        .target_generation();
    assert_eq!(initial_gen, 1);

    let commit = write_runtime_frame_to_ring(&mut rt, &writer, (0, 1), PanelGlassSpec::default());
    assert!(host.ingest_commit(id, &commit).expect("render frame"));

    // Second commit at identical dimensions must keep the same `target_generation` so the
    // compositor reuses its cached EGLImage / GlesTexture without re-importing the DMA-BUF.
    let commit_2 = FrameCommitMeta {
        frame_seq: 2,
        atlas_dirty_y_start: 0,
        atlas_dirty_y_end: 0,
        ..commit
    };
    assert!(host.ingest_commit(id, &commit_2).expect("render frame 2"));
    assert_eq!(
        host.panel(id).expect("panel exists").target_generation(),
        initial_gen,
        "unchanged target allocation must keep target_generation stable"
    );

    let output = host
        .panel(id)
        .and_then(|p| p.output())
        .expect("panel output");
    check_panel_output(output, width, height);

    // Exercise resize + clean drop to verify target_generation advances and zero FD/Vulkan
    // teardown issues occur.
    host.resize(id, 200, 96).expect("resize panel");
    assert_eq!(
        host.panel(id)
            .expect("panel after resize")
            .target_generation(),
        initial_gen + 1,
        "resize must advance target_generation so compositor re-imports the new DMA-BUF"
    );
    let _ = host.unregister_panel(id);
}

fn check_panel_output(output: &PanelRenderOutput, width: u32, height: u32) {
    match output {
        PanelRenderOutput::Dmabuf(dmabuf) => {
            assert_eq!(dmabuf.width, width);
            assert_eq!(dmabuf.height, height);
            assert_eq!(dmabuf.fourcc, DRM_FORMAT_ABGR8888);
            assert!(dmabuf.stride >= width * 4);
            let cloned = dmabuf.try_clone().expect("dup DMA-BUF fd");
            assert_eq!(cloned.stride, dmabuf.stride);
        }
        PanelRenderOutput::Pixels {
            width: pw,
            height: ph,
            rgba,
        } => {
            assert_eq!(*pw, width);
            assert_eq!(*ph, height);
            assert_eq!(rgba.len(), (width * height * 4) as usize);
        }
    }
}

#[test]
fn memfd_panel_host_zero_instance_commit_clears_previous_frame() {
    let width = 128_u32;
    let height = 64_u32;

    let mut rt = runtime(width, height);

    let layout = RingLayout::new(1024, ATLAS_SIZE, ATLAS_SIZE).expect("layout");
    let writer = ShmRingWriter::create("kylver-zero-inst", layout).expect("writer");
    let reader = ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
        .expect("reader");

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = MemfdPanelHost::new_offscreen(ctx);
    let id = PanelId(99);
    host.register_panel(id, "clear-panel", width, height)
        .expect("register");
    host.attach_ring(id, reader).expect("attach");

    // Frame 1: render visible content.
    let commit_1 = write_runtime_frame_to_ring(&mut rt, &writer, (0, 1), PanelGlassSpec::default());
    assert!(host.ingest_commit(id, &commit_1).expect("render frame 1"));
    let rgba_1 = host
        .panel(id)
        .and_then(|p| p.output())
        .and_then(PanelRenderOutput::as_pixels)
        .expect("frame 1 pixels");
    assert!(
        rgba_1.iter().any(|&b| b != 0),
        "frame 1 must contain non-zero rendered pixels"
    );

    // Frame 2: zero-instance commit must clear the previously rendered panel cleanly to the
    // panel's clear color (transparent black [0, 0, 0, 0]).
    let commit_empty = FrameCommitMeta {
        slot_idx: 1,
        frame_seq: 2,
        instance_count: 0,
        atlas_dirty_y_start: 0,
        atlas_dirty_y_end: 0,
        atlas_width: ATLAS_SIZE,
        atlas_height: commit_1.atlas_height,
        glass: PanelGlassSpec::default(),
        wants_next_frame: false,
    };
    assert!(
        host.ingest_commit(id, &commit_empty)
            .expect("render zero-instance frame 2")
    );
    let rgba_2 = host
        .panel(id)
        .and_then(|p| p.output())
        .and_then(PanelRenderOutput::as_pixels)
        .expect("frame 2 pixels");
    assert_eq!(rgba_2.len(), (width * height * 4) as usize);
    assert!(
        rgba_2.iter().all(|&b| b == 0),
        "zero-instance commit must clear all pixels to transparent black"
    );
}

#[test]
fn memfd_panel_host_handle_gpu_reset_preserves_preferred_drm_node() {
    let target_node = crate::DrmNodeId::new(226, 0);
    let ctx = VulkanHostContext::new_for_drm_node(Some(target_node))
        .expect("init VulkanHostContext for DRM node");
    assert_eq!(ctx.preferred_drm_node(), Some(target_node));

    let mut host = MemfdPanelHost::new_offscreen(ctx);
    host.register_panel(PanelId(55), "drm-node-reset-panel", 64, 64)
        .expect("register panel");

    host.context().mark_lost();
    assert!(host.gpu_lost());

    host.handle_gpu_reset()
        .expect("handle_gpu_reset must succeed");
    assert!(!host.gpu_lost());
    assert_eq!(
        host.context().preferred_drm_node(),
        Some(target_node),
        "handle_gpu_reset must preserve preferred_drm_node on the recreated context"
    );
}
