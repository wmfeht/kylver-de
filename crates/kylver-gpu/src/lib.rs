//! Single-device Vulkan (`ash`) + `wgpu-hal` + `wgpu` GPU host, `memfd` glyph atlas mirror,
//! zero-copy DMA-BUF export bridge, and out-of-process Rune panel renderer host.

pub mod atlas_mirror;
pub mod backdrop_blur;
pub mod capture_readback;
pub mod client_import;
pub mod compositor;
pub mod decoration_host;
pub mod device;
pub mod direct_scanout;
pub mod dmabuf_bridge;
pub mod error;
pub mod explicit_sync;
pub mod format_table;
pub mod gradient_ring;
pub mod image_atlas_mirror;
pub mod panel_host;
pub mod scanout_target;

pub use atlas_mirror::{ATLAS_PAGE_MAX_HEIGHT, ATLAS_PAGE_WIDTH, ATLAS_START_ROWS, MirrorAtlas};
pub use backdrop_blur::{
    BackdropBlurPipeline, BackdropBlurRegion, BackdropCacheKey, BackdropContentFingerprint,
    BlurPassStats, CachedBackdropQuad, MAX_BLUR_RADIUS_PX, MAX_SHADOW_RADIUS_PX,
    backdrop_blur_halo_px, compute_scissor_rect, logical_rect_to_physical_transformed,
};
pub use capture_readback::{
    AsyncCaptureReadback, CAPTURE_BLIT_WGSL, CaptureBlitPlan, CaptureBlitReport,
    CaptureBlitStrategy, CaptureCropRect, CaptureDmabufFormat, CapturePixelFormat,
    CaptureReadbackResult, CaptureSlotTicket, DEFAULT_CAPTURE_SLOT_COUNT, DmabufCaptureBlitter,
    aligned_bytes_per_row, capture_dmabuf_formats_from_modifiers,
    is_supported_capture_dmabuf_fourcc, select_capture_blit_plan, validate_capture_dmabuf_desc,
};
pub use client_import::{
    ClientBufferId, ClientDmabufDesc, DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY, DmabufImportCache,
    DmabufPlaneDesc, ImportedClientTexture, MAX_DMABUF_PLANES, ShmTextureCache,
    SinglePixelTextureCache, encode_foreign_queue_acquire, encode_foreign_queue_release,
    foreign_queue_acquire_barrier, foreign_queue_release_barrier, record_foreign_queue_acquire,
    record_foreign_queue_release,
};
pub use compositor::{
    COLOR_MATRIX_WGSL, ColorMatrixPass, ColorMatrixUniforms, ExternalTextureRef, OutputNdcBasis,
    PhysicalRect, RoundedClipRect, SCENE_WGSL, SceneCompositor, SceneCompositorStats, SceneFrame,
    SceneItem, SceneLoadOp, SceneQuad, SceneQuadFlags, SceneResources, SceneTextureKey,
    SsdDrawItem, compute_output_ndc_basis, hidpi_ssd_surface_size, is_identity_color_matrix,
    readback_texture_rgba, sanitize_scissor_rects,
};
pub use decoration_host::{DecorationDrawOutput, DecorationRenderHost, DecorationSurfaceId};
pub use device::{
    DrmFormatModifier, DrmNodeId, VulkanHostCapabilities, VulkanHostContext, VulkanInteropHandles,
};
pub use direct_scanout::{
    DirectScanoutDecision, DirectScanoutFallbackReason, DirectScanoutStats,
    HardwareCursorCandidate, HardwareCursorCaps, MultiPlaneScanoutDecision, OutputScanoutCaps,
    OutputTransform, OverlayBlocker, OverlayBlockerKind, OverlayPlaneAssignment, OverlayPlaneCaps,
    OverlayPromotionCandidate, ScanoutCandidateSurface, ScanoutFormatModifier, TearingPolicy,
    evaluate_direct_scanout, evaluate_hardware_cursor, evaluate_multi_plane_scanout,
    fullscreen_tolerance_for_scale,
};
pub use dmabuf_bridge::{
    CaptureModifierCaps, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID,
    DRM_FORMAT_MOD_LINEAR, DmabufPanelTarget, ExportedDmabuf, PanelRenderOutput, PanelRenderTarget,
    capture_dst_acquire_barrier, capture_dst_release_barrier, validate_capture_modifier_props,
    wgpu_format_to_vk_and_drm,
};
pub use error::GpuError;
pub use explicit_sync::{
    AcquireSyncHandle, DEFAULT_MAX_SYNC_POOL_SIZE, ExplicitSyncPool, ReclaimReport,
    ReleaseSyncHandle, SyncMode, SyncPoolStats, WgpuSyncSubmitResult,
};
pub use format_table::{
    CLIENT_FORMAT_TABLE, ClientFormatInfo, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ARGB2101010,
    DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010,
    ShmPixelFormat, WL_SHM_FORMAT_ARGB8888, WL_SHM_FORMAT_XRGB8888, fourcc_to_client_format,
    vk_format_to_client_format, wgpu_format_to_client_format, wgpu_format_to_fourcc,
};
pub use gradient_ring::GradientRingDraw;
pub use image_atlas_mirror::MirrorImageAtlas;
pub use panel_host::{
    DEFAULT_MAX_IDLE_RENDERERS, MemfdPanelHost, MemfdPanelSurface, PanelHostMemoryStats, PanelId,
    PanelTargetMode,
};
pub use scanout_target::{
    ScanoutCpuFallback, ScanoutDmabufDesc, ScanoutModifierCaps, ScanoutSlot, ScanoutSwapchain,
    copy_packed_pixels_to_strided, encode_composited_acquire_barriers,
    encode_composited_release_barriers, encode_scanout_acquire, encode_scanout_release,
    record_composited_acquire_barriers, record_composited_release_barriers, record_scanout_acquire,
    record_scanout_release, scanout_acquire_barrier, scanout_release_barrier,
    validate_scanout_modifier_props,
};

#[cfg(test)]
mod tests {
    use std::mem::size_of;

    use ash::vk;
    use kylver_protocol::shm_ring::{
        FrameCommitMeta, INSTANCE_BYTE_SIZE, PanelGlassSpec, RingLayout, ShmRingReader,
        ShmRingWriter,
    };
    use rune::render::{Instance, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR};
    use rune::text::ATLAS_SIZE;
    use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text};

    use super::{
        ATLAS_START_ROWS, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, GpuError, MemfdPanelHost,
        MirrorAtlas, PanelId, PanelRenderOutput, VulkanHostContext, wgpu_format_to_vk_and_drm,
    };

    #[test]
    fn instance_size_matches_protocol_wire_abi() {
        const {
            assert!(size_of::<Instance>() == INSTANCE_BYTE_SIZE);
        }
        assert_eq!(size_of::<Instance>(), INSTANCE_BYTE_SIZE);
    }

    #[derive(Clone)]
    struct PanelScene {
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

        let sample =
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()_+-=[]{}";

        if state.phase >= 1 {
            // Phase 1: fill shelves within rows < 256 so earlier shelves are occupied.
            for &sz in &[18.0_f32, 24.0, 28.0] {
                root = root.child(
                    el().w_full().h(12.0).child(
                        text(sample)
                            .font(TextStyle::new(sz, 400.0))
                            .color(Color::WHITE),
                    ),
                );
            }
        }

        if state.phase >= 2 {
            // Phase 2: rasterize large new glyphs pushing Rune's shelf allocator past
            // ATLAS_START_ROWS (256) into rows 256..512+ without modifying ALPHA's rows (< 30).
            for &sz in &[36.0_f32, 42.0, 48.0, 54.0, 60.0, 66.0, 72.0] {
                root = root.child(
                    el().w_full().h(12.0).child(
                        text(sample)
                            .font(TextStyle::new(sz, 400.0))
                            .color(Color::WHITE),
                    ),
                );
            }
            // Dedicated visible marker line rendered below the upper bands.
            root =
                root.child(
                    el().w_full().h(48.0).child(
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

    /// Counts pixels inside `[x0..x1, y0..y1]` whose brightness exceeds `threshold`.
    fn count_bright_pixels(
        rgba: &[u8],
        width: u32,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        threshold: u8,
    ) -> usize {
        let mut count = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let idx = ((y * width + x) * 4) as usize;
                let r = rgba[idx];
                let g = rgba[idx + 1];
                let b = rgba[idx + 2];
                let a = rgba[idx + 3];
                if a > 200 && (r >= threshold || g >= threshold || b >= threshold) {
                    count += 1;
                }
            }
        }
        count
    }

    fn write_runtime_frame_to_ring<S: 'static>(
        rt: &mut Runtime<S>,
        writer: &ShmRingWriter,
        slot_idx: usize,
        frame_seq: u32,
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

    #[test]
    fn memfd_panel_host_end_to_end_renders_text_skips_unchanged_and_grows_atlas_past_256() {
        let width = 420_u32;
        let height = 320_u32;

        // Producer (GPU-free CPU-only Rune runtime with FontSmoothing::Off)
        let mut rt = Runtime::new(
            PanelScene { phase: 0 },
            panel_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);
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
        let commit_1 = write_runtime_frame_to_ring(&mut rt, &writer, 0, 1, glass_1);
        assert!(
            commit_1.atlas_dirty_y_end > 0 && commit_1.atlas_dirty_y_end <= ATLAS_START_ROWS,
            "initial simple label should fit within first 256 atlas rows, got {:?}",
            (commit_1.atlas_dirty_y_start, commit_1.atlas_dirty_y_end)
        );

        let rendered_1 = host
            .ingest_commit(panel_id, &commit_1)
            .expect("ingest frame 1");
        assert!(rendered_1, "first commit must execute GPU render");

        let alpha_band_pixels_frame1 = {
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
            let lit = count_bright_pixels(rgba, width, 0, 28, width, 68, 180);
            assert!(
                lit > 40,
                "expected visible white glyph pixels in ALPHA band, got {lit}"
            );
            lit
        };

        // --- Unchanged frame_seq: must skip ALL GPU work ---
        let rendered_dup = host
            .ingest_commit(panel_id, &commit_1)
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

        // --- Frame 2: fill shelves below row 256 so ALPHA's rows (< 30) are untouched next ---
        let _ = rt.update_if(|s, tx| {
            s.phase = 1;
            tx.settle();
            true
        });
        let _ = rt.frame(0.016);
        let commit_2 = write_runtime_frame_to_ring(&mut rt, &writer, 1, 2, glass_1);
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
        let _ = rt.update_if(|s, tx| {
            s.phase = 2;
            tx.settle();
            true
        });
        let _ = rt.frame(0.016);

        let commit_3 = write_runtime_frame_to_ring(&mut rt, &writer, 0, 3, glass_1);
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

        let rendered_3 = host
            .ingest_commit(panel_id, &commit_3)
            .expect("ingest grown-atlas frame 3");
        assert!(rendered_3, "frame 3 must render");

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
        let alpha_band_pixels_frame3 = count_bright_pixels(rgba_3, width, 0, 28, width, 68, 180);
        assert_eq!(
            alpha_band_pixels_frame3, alpha_band_pixels_frame1,
            "ALPHA glyphs from rows < 256 must survive atlas texture growth (256 -> 512+) without corruption"
        );
        // Verify newly added glyphs rendered below y = 68
        let grown_region_pixels = count_bright_pixels(rgba_3, width, 0, 68, width, height, 180);
        assert!(
            grown_region_pixels > 100,
            "expected visible glyphs from grown atlas rows > 256, got {grown_region_pixels}"
        );
    }

    #[test]
    fn gpu_lost_and_recreate_recovers_panels_and_reuploads_atlas() {
        let width = 160_u32;
        let height = 80_u32;

        let mut rt = Runtime::new(
            PanelScene { phase: 0 },
            panel_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);

        let layout = RingLayout::new(1024, ATLAS_SIZE, ATLAS_SIZE).expect("layout");
        let writer = ShmRingWriter::create("kylver-gpu-reset", layout).expect("writer");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
                .expect("reader");

        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        assert!(!ctx.supports_dmabuf_export());
        let mut host = MemfdPanelHost::new_offscreen(ctx);
        let id = PanelId(7);
        host.register_panel(id, "reset-panel", width, height)
            .expect("register");
        host.attach_ring(id, reader).expect("attach");

        let commit_1 =
            write_runtime_frame_to_ring(&mut rt, &writer, 0, 1, PanelGlassSpec::default());
        assert!(host.ingest_commit(id, &commit_1).expect("frame 1"));
        let before_lit = {
            let rgba = host
                .panel(id)
                .and_then(|p| p.output())
                .and_then(PanelRenderOutput::as_pixels)
                .expect("pixels before reset");
            count_bright_pixels(rgba, width, 0, 28, width, 68, 180)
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
            count_bright_pixels(rgba, width, 0, 28, width, 68, 180)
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

        let mut rt = Runtime::new(
            PanelScene { phase: 0 },
            panel_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);

        let layout = RingLayout::new(1024, ATLAS_SIZE, ATLAS_SIZE).expect("layout");
        let writer = ShmRingWriter::create("kylver-dmabuf-test", layout).expect("writer");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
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

        let commit = write_runtime_frame_to_ring(&mut rt, &writer, 0, 1, PanelGlassSpec::default());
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

    #[test]
    fn mirror_atlas_handles_narrow_rings_growth_steps_and_invalidate() {
        let layout = RingLayout::new(8, 1024, 1024).expect("narrow ring layout");
        let writer = ShmRingWriter::create("kylver-atlas-unit", layout).expect("writer");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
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
        assert_eq!(mirror.gpu_atlas_height(), 256);
        assert_eq!(mirror.max_seen_row(), 20);
        assert_eq!(mirror.atlas().dirty, Some((4, 20)));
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
        assert_eq!(mirror.gpu_atlas_height(), 512);
        assert_eq!(mirror.max_seen_row(), 280);
        // Critical: dirty must widen back to row 0 so rows 4..20 are uploaded into the new 512 texture!
        assert_eq!(mirror.atlas().dirty, Some((0, 280)));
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

    #[test]
    fn wgpu_format_to_vk_and_drm_maps_supported_formats_consistently() {
        assert_eq!(
            wgpu_format_to_vk_and_drm(wgpu::TextureFormat::Rgba8Unorm)
                .expect("Rgba8Unorm must map"),
            (vk::Format::R8G8B8A8_UNORM, DRM_FORMAT_ABGR8888)
        );
        assert_eq!(
            wgpu_format_to_vk_and_drm(wgpu::TextureFormat::Rgba8UnormSrgb)
                .expect("Rgba8UnormSrgb must map"),
            (vk::Format::R8G8B8A8_SRGB, DRM_FORMAT_ABGR8888)
        );
        assert_eq!(
            wgpu_format_to_vk_and_drm(wgpu::TextureFormat::Bgra8Unorm)
                .expect("Bgra8Unorm must map"),
            (vk::Format::B8G8R8A8_UNORM, DRM_FORMAT_ARGB8888)
        );
        assert_eq!(
            wgpu_format_to_vk_and_drm(wgpu::TextureFormat::Bgra8UnormSrgb)
                .expect("Bgra8UnormSrgb must map"),
            (vk::Format::B8G8R8A8_SRGB, DRM_FORMAT_ARGB8888)
        );

        // Verify Rune's active OFFSCREEN_FORMAT and OFFSCREEN_FORMAT_LINEAR both map cleanly.
        assert_eq!(OFFSCREEN_FORMAT, wgpu::TextureFormat::Rgba8Unorm);
        assert_eq!(
            wgpu_format_to_vk_and_drm(OFFSCREEN_FORMAT).expect("OFFSCREEN_FORMAT must map"),
            (vk::Format::R8G8B8A8_UNORM, DRM_FORMAT_ABGR8888)
        );
        assert_eq!(OFFSCREEN_FORMAT_LINEAR, wgpu::TextureFormat::Rgba8UnormSrgb);
        assert_eq!(
            wgpu_format_to_vk_and_drm(OFFSCREEN_FORMAT_LINEAR)
                .expect("OFFSCREEN_FORMAT_LINEAR must map"),
            (vk::Format::R8G8B8A8_SRGB, DRM_FORMAT_ABGR8888)
        );

        assert!(matches!(
            wgpu_format_to_vk_and_drm(wgpu::TextureFormat::Rgba16Float),
            Err(GpuError::DmabufExport(_))
        ));
    }

    #[test]
    fn memfd_panel_host_zero_instance_commit_clears_previous_frame() {
        let width = 128_u32;
        let height = 64_u32;

        let mut rt = Runtime::new(
            PanelScene { phase: 0 },
            panel_scene_view,
            (width as f32, height as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);

        let layout = RingLayout::new(1024, ATLAS_SIZE, ATLAS_SIZE).expect("layout");
        let writer = ShmRingWriter::create("kylver-zero-inst", layout).expect("writer");
        let reader =
            ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
                .expect("reader");

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host = MemfdPanelHost::new_offscreen(ctx);
        let id = PanelId(99);
        host.register_panel(id, "clear-panel", width, height)
            .expect("register");
        host.attach_ring(id, reader).expect("attach");

        // Frame 1: render visible content.
        let commit_1 =
            write_runtime_frame_to_ring(&mut rt, &writer, 0, 1, PanelGlassSpec::default());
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
    fn stage_b_gpu_error_variants_format_cleanly() {
        let cases = [
            (
                GpuError::DmabufImport("bad modifier".to_owned()),
                "DMA-BUF import failed: bad modifier",
            ),
            (
                GpuError::SyncObj("invalid timeline point".to_owned()),
                "explicit sync error: invalid timeline point",
            ),
            (
                GpuError::ShaderCompile("wgsl parse error".to_owned()),
                "shader compilation failed: wgsl parse error",
            ),
            (
                GpuError::SurfacePresent("surface outdated".to_owned()),
                "surface presentation failed: surface outdated",
            ),
            (
                GpuError::ScanoutTarget("unsupported modifier".to_owned()),
                "DRM scanout target error: unsupported modifier",
            ),
        ];

        for (err, expected) in cases {
            assert_eq!(err.to_string(), expected);
        }
    }

    #[test]
    fn memfd_panel_host_handle_gpu_reset_preserves_preferred_drm_node() {
        let target_node = super::DrmNodeId::new(226, 0);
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

    #[test]
    fn decoration_host_renders_nine_slice_shadow_and_border_with_clear_interior_and_caches() {
        use rune::render::{KIND_RECT, KIND_SHADOW, NO_CLIP};

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host = super::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");
        host.begin_frame();

        // 128x128 patch with a 64x64 window centered at (32, 32): punched-out outer glow + 4px blue border.
        let instances = vec![
            Instance {
                rect: [32.0, 32.0, 64.0, 64.0],
                radii: [8.0, 8.0, 8.0, 8.0],
                fill: [0.2, 0.5, 0.9, 0.7],
                border: [0.0; 4],
                params: [0.0, KIND_SHADOW, 6.0, 1.0],
                uv: [0.0, 0.0, 64.0, 64.0],
                clip: NO_CLIP,
                fade: [0; 4],
            },
            Instance {
                rect: [28.0, 28.0, 72.0, 72.0],
                radii: [12.0; 4],
                fill: [0.0; 4],
                border: [0.35, 0.65, 1.0, 1.0],
                params: [4.0, KIND_RECT, 0.5, 1.0],
                uv: [0.0; 4],
                clip: NO_CLIP,
                fade: [0; 4],
            },
        ];

        let (meta1, evicted) = host
            .ensure_nine_slice_patch(&ctx, 0xABCD, 128, 128, &instances, &[])
            .expect("render patch");
        assert!(meta1.rendered);
        assert!(evicted.is_empty());
        assert_eq!(host.render_count(), 1);

        let rgba = host
            .output(meta1.surface_id)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("offscreen pixels");
        // Center of window (64, 64) must remain completely transparent (punched-out shadow + hollow border)
        let center_idx = ((64 * 128 + 64) * 4) as usize;
        assert_eq!(
            rgba[center_idx + 3],
            0,
            "interior center must be clear for translucent windows"
        );
        // Top border edge (64, 30) must be bright blue opaque
        let border_idx = ((30 * 128 + 64) * 4) as usize;
        assert!(
            rgba[border_idx + 2] > 180 && rgba[border_idx + 3] > 200,
            "expected bright blue border pixel, got {:?}",
            &rgba[border_idx..border_idx + 4]
        );
        // Outer glow halo (64, 22) outside the border must have non-zero alpha
        let halo_idx = ((22 * 128 + 64) * 4) as usize;
        assert!(
            rgba[halo_idx + 3] > 5,
            "expected outer glow alpha outside border, got {:?}",
            &rgba[halo_idx..halo_idx + 4]
        );

        // Cache hit must skip GPU work completely
        let (meta2, _) = host
            .ensure_nine_slice_patch(&ctx, 0xABCD, 128, 128, &instances, &[])
            .expect("cache hit");
        assert!(!meta2.rendered);
        assert_eq!(host.render_count(), 1);
    }

    #[test]
    fn decoration_host_renders_conic_gradient_ring_via_effect_hook_with_clear_interior() {
        use kylver_core::{MAX_DECORATION_GRADIENT_STOPS, WindowId};
        use rune::render::{KIND_EFFECT, NO_CLIP};

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut host = super::DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

        let mut stops = [(0.0_f32, [0.0_f32; 4]); MAX_DECORATION_GRADIENT_STOPS];
        stops[0] = (0.0, [1.0, 0.2, 0.4, 1.0]);
        stops[1] = (0.5, [0.2, 0.9, 0.6, 1.0]);
        stops[2] = (1.0, [1.0, 0.2, 0.4, 1.0]);

        let effects = vec![super::GradientRingDraw {
            rect: [8.0, 8.0, 112.0, 112.0],
            radii: [-12.0; 4],
            widths: [4.0; 4],
            is_conic: true,
            angle_rad: 0.75,
            stop_count: 3,
            stops,
        }];
        let instances = vec![Instance {
            rect: [8.0, 8.0, 112.0, 112.0],
            radii: [-12.0; 4],
            fill: [0.0, 0.0, 0.0, 1.0],
            border: [0.0, 0.0, 0.0, 0.0],
            params: [0.0, KIND_EFFECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        }];

        let meta = host
            .render_window_full_frame(&ctx, WindowId(3), 1, 0x1234, 128, 128, &instances, &effects)
            .expect("render conic gradient ring");
        assert!(meta.rendered);
        assert_eq!(meta.target_width, 128);
        assert_eq!(meta.target_height, 128);

        let rgba = host
            .output(meta.surface_id)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("gradient pixels");
        // Center must be clear
        let center_idx = ((64 * 128 + 64) * 4) as usize;
        assert_eq!(
            rgba[center_idx + 3],
            0,
            "gradient ring center must be clear"
        );
        // Top border edge (64, 10) must be opaque colored
        let edge_idx = ((10 * 128 + 64) * 4) as usize;
        assert!(
            rgba[edge_idx + 3] > 200,
            "expected opaque gradient border pixel at (64, 10), got {:?}",
            &rgba[edge_idx..edge_idx + 4]
        );
    }
}
