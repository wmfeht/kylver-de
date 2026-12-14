//! Comprehensive Stage B Vulkan/`wgpu` & CPU performance benchmark harness.
//!
//! Runs 100% headlessly on software Vulkan (`llvmpipe`) or hardware Vulkan without modifying
//! `WAYLAND_DISPLAY`, `DISPLAY`, `DBUS_SESSION_BUS_ADDRESS`, or host XDG directories. All Wayland
//! sockets, Luau layouts, and theme stores are strictly isolated in-memory or inside ephemeral
//! `tempfile` directories.
//!
//! Run at full `opt-level = 3` (reusing cached dev external dependencies):
//! ```text
//! CARGO_TARGET_DIR=/home/antigravity/wmfeht/kylver-de-target \
//!   cargo run --config 'profile.dev.opt-level=3' -p kylver-compositor --example stage_b_bench
//! ```

use std::{
    fs::{self, File},
    hint::black_box,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
    time::Instant,
};

use kylver_compositor::{
    backend::scene::{StageBFrameReport, StageBRenderOptions, StageBSceneHost},
    ctm::ColorTransformMatrix,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Anchor, DecorationStyle, Rect, Size, WindowId, WindowPose};
use kylver_gpu::{
    BackdropBlurPipeline, BackdropBlurRegion, BlurPassStats, ClientBufferId, DRM_FORMAT_ABGR8888,
    DRM_FORMAT_ARGB8888, DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888,
    MemfdPanelHost, OutputScanoutCaps, OutputTransform, OverlayBlocker, OverlayBlockerKind,
    OverlayPlaneCaps, OverlayPromotionCandidate, PanelId, ScanoutCandidateSurface,
    ScanoutFormatModifier, SceneCompositor, SceneFrame, SceneItem, SceneLoadOp, SceneQuad,
    SceneResources, SceneTextureKey, ShmPixelFormat, ShmTextureCache, SsdDrawItem,
    VulkanHostContext, evaluate_direct_scanout, evaluate_multi_plane_scanout,
};
use kylver_protocol::{
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{
            self, Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use kylver_ssd::{SsdSceneBuilder, SsdWindowSpec, SsdWindowState, hit_test_window};
use kylver_tokens::{SemanticTokens, ThemeStore};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, row, text};
use smithay::reexports::wayland_server::Display;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::{self, WlCompositor},
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::{self, WlShmPool},
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

const WARMUP_ITERS: usize = 15;
const MEASURED_ITERS: usize = 200;
const HEAVY_GPU_ITERS: usize = 60;
const E2E_GPU_ITERS: usize = 30;
const MICRO_BATCH: usize = 256;

/// Summary row printed into the Markdown benchmark report table.
struct BenchRow {
    suite: &'static str,
    name: String,
    iters: String,
    min_ns: f64,
    p50_ns: f64,
    p95_ns: f64,
    p99_ns: f64,
    notes: String,
}

impl BenchRow {
    fn from_samples(
        suite: &'static str,
        name: impl Into<String>,
        iters: impl Into<String>,
        mut samples_ns: Vec<f64>,
        notes: impl Into<String>,
    ) -> Self {
        assert!(!samples_ns.is_empty(), "benchmark must collect >= 1 sample");
        samples_ns.sort_by(f64::total_cmp);
        let min_ns = samples_ns[0];
        let p50_ns = percentile(&samples_ns, 0.50);
        let p95_ns = percentile(&samples_ns, 0.95);
        let p99_ns = percentile(&samples_ns, 0.99);
        Self {
            suite,
            name: name.into(),
            iters: iters.into(),
            min_ns,
            p50_ns,
            p95_ns,
            p99_ns,
            notes: notes.into(),
        }
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let max_idx = sorted.len().saturating_sub(1);
    let idx = ((max_idx as f64) * p).round() as usize;
    sorted[idx.min(max_idx)]
}

fn format_duration_ns(ns: f64) -> String {
    let us = ns / 1_000.0;
    if us >= 1_000.0 {
        format!("{:.2} ms", us / 1_000.0)
    } else if us >= 100.0 {
        format!("{us:.1} µs")
    } else if us >= 10.0 {
        format!("{us:.2} µs")
    } else {
        format!("{us:.3} µs")
    }
}

fn measure_samples<F>(warmup: usize, measured: usize, batch: usize, mut f: F) -> Vec<f64>
where
    F: FnMut(),
{
    for _ in 0..warmup {
        for _ in 0..batch {
            f();
        }
    }
    let mut samples = Vec::with_capacity(measured);
    for _ in 0..measured {
        let start = Instant::now();
        for _ in 0..batch {
            f();
        }
        let elapsed_ns = start.elapsed().as_nanos() as f64;
        samples.push(elapsed_ns / (batch as f64));
    }
    samples
}

fn drain_gpu(ctx: &VulkanHostContext) {
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        })
        .expect("drain VulkanHostContext GPU queue");
}

fn create_target_texture(
    ctx: &VulkanHostContext,
    label: &str,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

// ============================================================================
// Suite 1: Direct Scanout + Multi-Plane Evaluator (Pure CPU)
// ============================================================================

fn bench_suite_1_direct_scanout(rows: &mut Vec<BenchRow>) {
    let linear_xrgb = ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR);
    let linear_argb = ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR);
    let linear_abgr = ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR);
    let linear_ar30 = ScanoutFormatModifier::new(DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR);

    let caps_4k = OutputScanoutCaps {
        output_size: Size::new(3840, 2160),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: vec![linear_xrgb, linear_argb, linear_abgr],
        supports_explicit_sync: true,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: kylver_gpu::TearingPolicy::Off,
    };

    let candidates = [ScanoutCandidateSurface {
        window_id: WindowId(1),
        buffer_id: 101,
        rect: Rect::new(0.0, 0.0, 3840.0, 2160.0),
        scale: 1.0,
        rotation: 0.0,
        opacity: 1.0,
        is_opaque: true,
        fourcc: DRM_FORMAT_XRGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        buffer_transform: OutputTransform::Normal,
        has_ssd: false,
        has_subsurfaces_or_popups: false,
        has_active_animation_or_crossfade: false,
        requires_explicit_sync: true,
        wants_async_flip: false,
    }];
    let no_blockers: [OverlayBlocker; 0] = [];

    // 1a. Primary direct scanout (4K fullscreen opaque, 0 blockers).
    let verify = evaluate_direct_scanout(&caps_4k, &candidates, &no_blockers);
    assert!(
        verify.is_direct_scanout(),
        "expected DirectScanout for 4K fullscreen opaque candidate, got {verify:?}"
    );

    let samples_1a = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let decision = evaluate_direct_scanout(
            black_box(&caps_4k),
            black_box(&candidates),
            black_box(&no_blockers),
        );
        black_box(decision);
    });
    rows.push(BenchRow::from_samples(
        "1a",
        "evaluate_direct_scanout (4K fullscreen, 0 blockers)",
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_1a,
        "decision=DirectScanout, 0 GPU passes",
    ));

    // 1b. Multi-plane scanout (4K fullscreen + 2 promotable overlays across 4 heterogeneous planes).
    let overlay_planes = [
        OverlayPlaneCaps {
            plane_index: 0,
            formats: vec![linear_xrgb],
            supports_alpha: false,
        },
        OverlayPlaneCaps {
            plane_index: 1,
            formats: vec![linear_ar30],
            supports_alpha: true,
        },
        OverlayPlaneCaps {
            plane_index: 2,
            formats: vec![linear_argb],
            supports_alpha: true,
        },
        OverlayPlaneCaps {
            plane_index: 3,
            formats: vec![linear_argb, linear_abgr],
            supports_alpha: true,
        },
    ];

    let hud_rect = Rect::new(1720.0, 1940.0, 400.0, 84.0);
    let toast_rect = Rect::new(3420.0, 56.0, 380.0, 104.0);

    let blockers = [
        OverlayBlocker {
            kind: OverlayBlockerKind::HudOrOsd,
            rect: hud_rect,
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        },
        OverlayBlocker {
            kind: OverlayBlockerKind::NotificationToast,
            rect: toast_rect,
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        },
    ];

    let promotable = [
        OverlayPromotionCandidate {
            panel_id: 10,
            kind: OverlayBlockerKind::HudOrOsd,
            rect: hud_rect,
            blur_px: 0,
            opacity_u8: u8::MAX,
            format: linear_argb,
            has_dmabuf: true,
        },
        OverlayPromotionCandidate {
            panel_id: 11,
            kind: OverlayBlockerKind::NotificationToast,
            rect: toast_rect,
            blur_px: 0,
            opacity_u8: u8::MAX,
            format: linear_abgr,
            has_dmabuf: true,
        },
    ];

    let verify_mp = evaluate_multi_plane_scanout(
        &caps_4k,
        &overlay_planes,
        &candidates,
        &blockers,
        &promotable,
    );
    assert!(
        verify_mp.is_multi_plane(),
        "expected multi-plane DirectScanout promotion, got {verify_mp:?}"
    );

    let samples_1b = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let decision = evaluate_multi_plane_scanout(
            black_box(&caps_4k),
            black_box(&overlay_planes),
            black_box(&candidates),
            black_box(&blockers),
            black_box(&promotable),
        );
        black_box(decision);
    });
    rows.push(BenchRow::from_samples(
        "1b",
        "evaluate_multi_plane_scanout (4K + 2 overlays / 4 planes)",
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_1b,
        "decision=MultiPlane(2 promoted), 0 GPU passes",
    ));
}

// ============================================================================
// Suite 2: `kylver-ssd` Steady-State Sync & Hit-Testing (Pure CPU)
// ============================================================================

fn build_ssd_bench_specs() -> Vec<SsdWindowSpec> {
    let mut specs = Vec::with_capacity(8);

    // 4 tiled windows (2×2 grid on 1920×1080 below 34px bar).
    let tiled_rects = [
        Rect::new(8.0, 42.0, 948.0, 510.0),
        Rect::new(964.0, 42.0, 948.0, 510.0),
        Rect::new(8.0, 560.0, 948.0, 512.0),
        Rect::new(964.0, 560.0, 948.0, 512.0),
    ];
    for (idx, rect) in tiled_rects.into_iter().enumerate() {
        let id = WindowId((idx as u64) + 1);
        specs.push(SsdWindowSpec {
            window_id: id,
            title: format!("Terminal Tile {}", idx + 1),
            app_id: "org.kylver.terminal".to_owned(),
            style: DecorationStyle::TilingBorder,
            state: if idx == 0 {
                SsdWindowState::Focused
            } else {
                SsdWindowState::Normal
            },
            is_floating: false,
            is_maximized: false,
            pose: WindowPose {
                rect,
                scale: 1.0,
                anchor: Anchor::default(),
                rotation: 0.0,
                z_index: idx as i32,
                opacity: 1.0,
                decorations: DecorationStyle::TilingBorder,
                ..WindowPose::default()
            },
            tabs: Vec::new(),
            hovered_zone: None,
        });
    }

    // 4 floating windows (including rotated & scaled poses for inverse-transform hit-testing).
    let floating_configs = [
        (Rect::new(140.0, 120.0, 620.0, 420.0), 1.0_f32, 0.0_f32),
        (Rect::new(480.0, 180.0, 580.0, 390.0), 0.92_f32, 0.18_f32),
        (Rect::new(860.0, 240.0, 640.0, 440.0), 1.08_f32, -0.22_f32),
        (Rect::new(1120.0, 300.0, 560.0, 380.0), 0.85_f32, 0.35_f32),
    ];
    for (idx, (rect, scale, rotation)) in floating_configs.into_iter().enumerate() {
        let id = WindowId((idx as u64) + 5);
        specs.push(SsdWindowSpec {
            window_id: id,
            title: format!("Floating Inspector {}", idx + 1),
            app_id: "org.kylver.settings".to_owned(),
            style: DecorationStyle::FloatingTitlebar,
            state: if idx == 3 {
                SsdWindowState::Focused
            } else {
                SsdWindowState::Normal
            },
            is_floating: true,
            is_maximized: false,
            pose: WindowPose {
                rect,
                scale,
                anchor: Anchor::default(),
                rotation,
                z_index: (idx as i32) + 4,
                opacity: 1.0,
                decorations: DecorationStyle::FloatingTitlebar,
                ..WindowPose::default()
            },
            tabs: Vec::new(),
            hovered_zone: None,
        });
    }

    specs
}

fn bench_suite_2_kylver_ssd(rows: &mut Vec<BenchRow>) {
    let tokens = SemanticTokens::dark_default().normalized();
    let theme_revision = 1_u64;
    let specs = build_ssd_bench_specs();
    let mut builder = SsdSceneBuilder::new();

    // Prime all 8 windows into the per-window dirty cache.
    for spec in &specs {
        let inst = builder.sync_window(spec, &tokens, theme_revision);
        assert!(
            !inst.is_empty(),
            "SSD window {:?} should compile non-empty Rune instances",
            spec.window_id
        );
    }
    let misses_after_prime = builder.cache_misses();
    let hits_before_bench = builder.cache_hits();

    // 2a. Steady-state sync_window across 8 windows (4 tiled + 4 floating, 100% cache hit).
    let samples_2a = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let mut total_inst = 0_usize;
        for spec in &specs {
            total_inst += builder
                .sync_window(black_box(spec), black_box(&tokens), theme_revision)
                .len();
        }
        black_box(total_inst);
    });
    let new_misses = builder.cache_misses() - misses_after_prime;
    let new_hits = builder.cache_hits() - hits_before_bench;
    assert_eq!(
        new_misses, 0,
        "steady-state SSD sync must have 0 cache misses"
    );
    rows.push(BenchRow::from_samples(
        "2a",
        "SsdSceneBuilder::sync_window (8 windows: 4 tiled + 4 floating)",
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_2a,
        format!("cache_hits={new_hits}, cache_misses={new_misses}"),
    ));

    // 2b. hit_test_window across 8 windows (including rotated/scaled poses).
    // Pick a point near each window's center (guaranteed hit under any rotation around CENTER).
    let test_points: Vec<(f32, f32)> = specs
        .iter()
        .map(|s| {
            (
                s.pose.rect.x + s.pose.rect.width * 0.5,
                s.pose.rect.y + s.pose.rect.height * 0.5,
            )
        })
        .collect();
    let mut initial_hits = 0_usize;
    for (spec, &(px, py)) in specs.iter().zip(test_points.iter()) {
        if hit_test_window(spec, &tokens, px, py).is_some() {
            initial_hits += 1;
        }
    }
    assert_eq!(initial_hits, 8, "all 8 bench windows must register hits");

    let samples_2b = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let mut hit_count = 0_usize;
        for (spec, &(px, py)) in specs.iter().zip(test_points.iter()) {
            if hit_test_window(
                black_box(spec),
                black_box(&tokens),
                black_box(px),
                black_box(py),
            )
            .is_some()
            {
                hit_count += 1;
            }
        }
        black_box(hit_count);
    });
    rows.push(BenchRow::from_samples(
        "2b",
        "kylver_ssd::hit_test_window (8 windows incl. rotated/scaled)",
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_2b,
        "hits=8/8 (3 rotated/scaled poses)",
    ));
}

// ============================================================================
// Shared Rune Panel Model for Suites 3, 5, and 6
// ============================================================================

#[derive(Clone)]
struct BenchPanelModel {
    bg: Color,
    accent: Color,
    label: &'static str,
    tick: u32,
    width: f32,
}

fn bench_panel_view(model: &BenchPanelModel, _: &mut Cx<BenchPanelModel>) -> El {
    let digit_str = format!("{:02}", model.tick % 60);
    let progress_w = (24.0 + ((model.tick % 60) as f32) * 4.0).min((model.width - 32.0).max(24.0));
    col()
        .w_full()
        .h_full()
        .fill(model.bg)
        .child(
            row()
                .w_full()
                .h(26.0)
                .child(
                    el().w(140.0).h(24.0).child(
                        text(model.label)
                            .font(TextStyle::new(14.0, 600.0))
                            .color(Color::WHITE),
                    ),
                )
                .child(
                    el().w(44.0).h(24.0).child(
                        text(digit_str)
                            .font(TextStyle::new(14.0, 500.0))
                            .color(Color::WHITE),
                    ),
                ),
        )
        .child(el().w(progress_w).h(6.0).fill(model.accent))
}

struct DirectPanelRing {
    id: PanelId,
    writer: ShmRingWriter,
    runtime: Runtime<BenchPanelModel>,
    next_seq: u32,
    glass: PanelGlassSpec,
}

struct DirectPanelSpec<'a> {
    id: PanelId,
    key: &'a str,
    width: u32,
    height: u32,
    bg: Color,
    accent: Color,
    label: &'static str,
    glass: PanelGlassSpec,
}

impl DirectPanelRing {
    fn register_and_seed(host: &mut MemfdPanelHost, spec: DirectPanelSpec<'_>) -> Self {
        host.register_panel(spec.id, spec.key, spec.width, spec.height)
            .expect("register direct bench panel");

        let mut runtime = Runtime::new(
            BenchPanelModel {
                bg: spec.bg,
                accent: spec.accent,
                label: spec.label,
                tick: 0,
                width: spec.width as f32,
            },
            bench_panel_view,
            (spec.width as f32, spec.height as f32),
            Env::new(true, 1.0),
        );
        runtime.set_font_smoothing(FontSmoothing::Off);
        runtime.set_transparent(true);
        // Pre-warm digits 0..9 in the glyph atlas during setup so animations stay within rows < 256.
        for d in 0..10_u32 {
            runtime.state.tick = d * 11;
            let _ = runtime.frame(0.0);
        }
        runtime.state.tick = 0;
        let _ = runtime.frame(0.0);

        let layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
        let writer = ShmRingWriter::create(spec.key, layout).expect("create memfd ring");
        let reader = ShmRingReader::from_fd(
            writer.try_clone_fd().expect("clone ring fd"),
            writer.byte_size(),
        )
        .expect("open ShmRingReader");
        host.attach_ring(spec.id, reader).expect("attach ring");

        let mut ring = Self {
            id: spec.id,
            writer,
            runtime,
            next_seq: 1,
            glass: spec.glass,
        };
        let meta = ring.write_slot(0, true, false);
        host.queue_commit(spec.id, meta)
            .expect("queue initial commit");
        ring
    }

    fn write_slot(
        &mut self,
        slot_idx: u32,
        full_atlas: bool,
        wants_next_frame: bool,
    ) -> FrameCommitMeta {
        let _ = self.runtime.frame(0.0);
        let slot_usize = usize::try_from(slot_idx).expect("slot fits usize");
        let inst_bytes: &[u8] = bytemuck::cast_slice(self.runtime.instances.as_slice());
        let inst_count = self
            .writer
            .write_slot_instances(slot_usize, inst_bytes)
            .expect("write slot instances");
        let atlas_w = rune::text::ATLAS_SIZE;
        let atlas_h = u32::try_from(self.runtime.text.atlas.data.len() / (atlas_w as usize))
            .expect("atlas height");
        let (dirty_y0, dirty_y1) = if full_atlas {
            let _ = self.runtime.text.atlas.dirty.take();
            let end_bytes = (atlas_h as usize) * (atlas_w as usize);
            self.writer
                .write_slot_atlas_rows(
                    slot_usize,
                    0,
                    atlas_h,
                    &self.runtime.text.atlas.data[..end_bytes],
                )
                .expect("write full atlas rows");
            (0, atlas_h)
        } else if let Some((y0, y1)) = self.runtime.text.atlas.dirty.take() {
            let y1 = y1.min(atlas_h);
            let start = (y0 as usize) * (atlas_w as usize);
            let end = (y1 as usize) * (atlas_w as usize);
            self.writer
                .write_slot_atlas_rows(
                    slot_usize,
                    y0,
                    y1,
                    &self.runtime.text.atlas.data[start..end],
                )
                .expect("write dirty atlas rows");
            (y0, y1)
        } else {
            (0, 0)
        };

        let frame_seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        FrameCommitMeta {
            slot_idx,
            frame_seq,
            instance_count: inst_count,
            atlas_dirty_y_start: dirty_y0,
            atlas_dirty_y_end: dirty_y1,
            atlas_width: atlas_w,
            atlas_height: atlas_h,
            glass: self.glass,
            wants_next_frame,
        }
    }
}

// ============================================================================
// Suite 3: `SceneCompositor` Steady-State CPU Prepare + Encode (1920×1080)
// ============================================================================

fn bench_suite_3_scene_compositor(rows: &mut Vec<BenchRow>) {
    let out_w = 1920_u32;
    let out_h = 1080_u32;

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext for Suite 3");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut compositor = SceneCompositor::new(panel_host.context()).expect("init SceneCompositor");
    let (_target_tex, target_view) =
        create_target_texture(panel_host.context(), "bench-suite3-target", out_w, out_h);

    // 8 client wl_shm textures in ShmTextureCache.
    let mut shm_cache = ShmTextureCache::new();
    let specs = build_ssd_bench_specs();
    for (idx, spec) in specs.iter().enumerate() {
        let w = (spec.pose.rect.width as u32).max(16);
        let h = (spec.pose.rect.height as u32).max(16);
        let stride = w * 4;
        let mut pixels = vec![0_u8; (stride as usize) * (h as usize)];
        let color = [
            (idx as u8).wrapping_mul(29).wrapping_add(40),
            (idx as u8).wrapping_mul(53).wrapping_add(70),
            (idx as u8).wrapping_mul(71).wrapping_add(100),
            255,
        ];
        for px in pixels.as_chunks_mut::<4>().0 {
            *px = color;
        }
        shm_cache
            .upload_full(
                panel_host.context(),
                ClientBufferId((idx as u64) + 1),
                w,
                h,
                stride,
                ShmPixelFormat::Argb8888,
                &pixels,
            )
            .expect("upload shm texture");
    }

    // 4 SsdOverlay windows (the 4 floating windows).
    let tokens = SemanticTokens::dark_default().normalized();
    let mut ssd_builder = SsdSceneBuilder::new();
    let mut ssd_instances: Vec<(WindowId, WindowPose, Vec<rune::render::Instance>, u64)> =
        Vec::with_capacity(4);
    for spec in specs.iter().skip(4) {
        let (inst, rev) = ssd_builder.sync_window_with_revision(spec, &tokens, 1);
        ssd_instances.push((spec.window_id, spec.pose.clone(), inst.to_vec(), rev));
    }

    // 2 InternalTexture MemfdPanelHost panels: top-bar (1920×34) + quick-settings (360×456).
    let top_bar_id = PanelId(1);
    let qs_id = PanelId(2);
    let _top_bar_ring = DirectPanelRing::register_and_seed(
        &mut panel_host,
        DirectPanelSpec {
            id: top_bar_id,
            key: "top-bar",
            width: 1920,
            height: 34,
            bg: Color {
                r: 0.08,
                g: 0.10,
                b: 0.14,
                a: 0.72,
            },
            accent: Color {
                r: 0.25,
                g: 0.62,
                b: 0.96,
                a: 1.0,
            },
            label: "KYLVER BAR",
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 185,
            },
        },
    );
    let _qs_ring = DirectPanelRing::register_and_seed(
        &mut panel_host,
        DirectPanelSpec {
            id: qs_id,
            key: "quick-settings",
            width: 360,
            height: 456,
            bg: Color {
                r: 0.10,
                g: 0.12,
                b: 0.18,
                a: 0.78,
            },
            accent: Color {
                r: 0.32,
                g: 0.78,
                b: 0.68,
                a: 1.0,
            },
            label: "QUICK SETTINGS",
            glass: PanelGlassSpec {
                blur_px: 16,
                opacity_u8: 200,
            },
        },
    );
    {
        let mut init_enc =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("bench-suite3-panel-seed"),
                });
        let encoded = panel_host
            .encode_dirty_panels(&mut init_enc)
            .expect("encode initial bench panels");
        assert_eq!(encoded, 2);
        panel_host
            .context()
            .queue()
            .submit(std::iter::once(init_enc.finish()));
        drain_gpu(panel_host.context());
    }

    // Build reusable SceneItem slice: 8 SHM windows + 4 SSD overlays + 2 shell panels = 14 items.
    let mut items: Vec<SceneItem<'_>> = Vec::with_capacity(14);
    for (idx, spec) in specs.iter().enumerate() {
        let mut quad = SceneQuad::new(spec.pose.clone());
        quad.corner_radius_px = 8.0;
        items.push(SceneItem::TexturedQuad {
            texture: SceneTextureKey::ShmBuffer(ClientBufferId((idx as u64) + 1)),
            quad,
        });
    }
    for (win_id, pose, inst, rev) in &ssd_instances {
        items.push(SceneItem::SsdOverlay(SsdDrawItem {
            window_id: *win_id,
            pose: pose.clone(),
            instances: inst.as_slice(),
            content_revision: Some(*rev),
        }));
    }
    items.push(SceneItem::TexturedQuad {
        texture: SceneTextureKey::ShellPanel(top_bar_id),
        quad: SceneQuad::new(WindowPose {
            rect: Rect::new(0.0, 0.0, 1920.0, 34.0),
            scale: 1.0,
            anchor: Anchor::default(),
            rotation: 0.0,
            z_index: 100,
            opacity: 1.0,
            decorations: DecorationStyle::None,
            ..WindowPose::default()
        }),
    });
    items.push(SceneItem::TexturedQuad {
        texture: SceneTextureKey::ShellPanel(qs_id),
        quad: SceneQuad::new(WindowPose {
            rect: Rect::new(1544.0, 46.0, 360.0, 456.0),
            scale: 1.0,
            anchor: Anchor::default(),
            rotation: 0.0,
            z_index: 101,
            opacity: 1.0,
            decorations: DecorationStyle::None,
            ..WindowPose::default()
        }),
    });

    let frame = SceneFrame {
        output_width: out_w,
        output_height: out_h,
        clear_color: [0.06, 0.07, 0.10, 1.0],
        items: &items,
        ..SceneFrame::default()
    };

    let ctx_ref = panel_host.context();
    let mut encode_samples = Vec::with_capacity(MEASURED_ITERS);
    let mut submit_samples = Vec::with_capacity(MEASURED_ITERS);
    let mut max_bg_created = 0_usize;
    let mut max_slab_grows = 0_usize;
    let mut max_ssd_renders = 0_usize;
    let mut last_draws = 0_usize;

    for iter in 0..(WARMUP_ITERS + MEASURED_ITERS) {
        let t_enc = Instant::now();
        compositor.begin_frame();
        let mut encoder =
            ctx_ref
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("bench-suite3-scene"),
                });
        let mut resources = SceneResources {
            dmabufs: None,
            shm: Some(&shm_cache),
            single_pixel: None,
            panels: Some(&panel_host),
            external_views: &[],
            backdrop_blur: None,
            ssd_atlas: Some(ssd_builder.atlas_mut()),
        };
        compositor
            .encode_pass(
                ctx_ref,
                &mut encoder,
                &target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                &frame,
                &mut resources,
                SceneLoadOp::Clear,
            )
            .expect("SceneCompositor::encode_pass");
        let cmd = encoder.finish();
        let enc_ns = t_enc.elapsed().as_nanos() as f64;

        let t_sub = Instant::now();
        ctx_ref.queue().submit(std::iter::once(cmd));
        let sub_ns = t_sub.elapsed().as_nanos() as f64;

        if iter >= WARMUP_ITERS {
            let stats = compositor.stats();
            max_bg_created = max_bg_created.max(stats.bind_groups_created_last_frame);
            max_slab_grows = max_slab_grows.max(stats.uniform_slab_grows_last_frame);
            max_ssd_renders = max_ssd_renders.max(stats.ssd_renders_last_frame);
            last_draws = stats.draws_last_frame;
            encode_samples.push(enc_ns);
            submit_samples.push(sub_ns);
        }
    }
    drain_gpu(ctx_ref);

    rows.push(BenchRow::from_samples(
        "3a",
        "SceneCompositor CPU encode (1080p: 8 SHM + 4 SSD + 2 panels)",
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        encode_samples,
        format!(
            "draws={last_draws}, bg_created={max_bg_created}, slab_grows={max_slab_grows}, ssd_renders={max_ssd_renders}"
        ),
    ));
    rows.push(BenchRow::from_samples(
        "3b",
        "SceneCompositor queue.submit (1080p, no poll)",
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        submit_samples,
        "submit only (no poll(Wait))",
    ));
}

// ============================================================================
// Suite 4: `BackdropBlurPipeline` Scissor-Clipped Frosted Glass (1920×1080)
// ============================================================================

fn bench_suite_4_backdrop_blur(rows: &mut Vec<BenchRow>) {
    let out_w = 1920_u32;
    let out_h = 1080_u32;
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext for Suite 4");
    let mut blur = BackdropBlurPipeline::new();

    let (_src_tex, src_view) = create_target_texture(&ctx, "bench-blur-src", out_w, out_h);
    let (_dst_tex, dst_view) = create_target_texture(&ctx, "bench-blur-dst", out_w, out_h);

    let top_bar_region = BackdropBlurRegion {
        rect: Rect::new(0.0, 0.0, 1920.0, 34.0),
        corner_radius_px: 0.0,
        blur_px: 12,
        opacity_u8: 185,
        tint_rgba: [0.08, 0.10, 0.14, 0.55],
        shadow_radius_px: 0.0,
        shadow_offset: [0.0, 0.0],
        shadow_color: [0.0, 0.0, 0.0, 0.0],
    };
    let quick_settings_region = BackdropBlurRegion {
        rect: Rect::new(1544.0, 46.0, 360.0, 456.0),
        corner_radius_px: 14.0,
        blur_px: 16,
        opacity_u8: 200,
        tint_rgba: [0.09, 0.11, 0.16, 0.62],
        shadow_radius_px: 18.0,
        shadow_offset: [0.0, 6.0],
        shadow_color: [0.0, 0.0, 0.0, 0.35],
    };

    // Prime pipelines, half-res ping-pong scratch textures, and cached source bind group.
    let src_key = Some((1_u64, 1_u64));
    {
        blur.begin_frame();
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bench-blur-prime"),
            });
        let _ = blur
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc,
                &src_view,
                src_key,
                &dst_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                &top_bar_region,
            )
            .expect("prime top-bar blur");
        let _ = blur
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc,
                &src_view,
                src_key,
                &dst_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                &quick_settings_region,
            )
            .expect("prime quick-settings blur");
        ctx.queue().submit(std::iter::once(enc.finish()));
        drain_gpu(&ctx);
    }

    // 4a. Pure CPU encode (NO submit / NO poll).
    let mut last_stats_4a = BlurPassStats::default();
    let samples_4a = measure_samples(WARMUP_ITERS, MEASURED_ITERS, 1, || {
        blur.begin_frame();
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bench-blur-cpu-encode"),
            });
        let mut frame_stats = BlurPassStats::default();
        let s1 = blur
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc,
                &src_view,
                src_key,
                &dst_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                &top_bar_region,
            )
            .expect("encode top-bar blur");
        let s2 = blur
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc,
                &src_view,
                src_key,
                &dst_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                &quick_settings_region,
            )
            .expect("encode quick-settings blur");
        frame_stats.accumulate(s1);
        frame_stats.accumulate(s2);
        let cmd = enc.finish();
        black_box(cmd);
        last_stats_4a = frame_stats;
    });
    assert_eq!(
        blur.source_bind_group_allocation_count(),
        1,
        "cached source bind group must allocate exactly once across steady-state CPU encode"
    );
    rows.push(BenchRow::from_samples(
        "4a",
        "BackdropBlurPipeline CPU encode (1080p: top-bar + quick-settings)",
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        samples_4a,
        format!(
            "no submit/poll, blur_passes={}, shadow_passes={}, ubuf_allocs={}, src_bg_allocs={}",
            last_stats_4a.blur_passes_executed,
            last_stats_4a.shadow_passes_executed,
            blur.uniform_buffer_allocation_count(),
            blur.source_bind_group_allocation_count()
        ),
    ));

    // 4b. Full llvmpipe submit + poll(Wait) (60 iterations).
    let mut last_stats_4b = BlurPassStats::default();
    let samples_4b = measure_samples(WARMUP_ITERS, HEAVY_GPU_ITERS, 1, || {
        blur.begin_frame();
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bench-blur-gpu"),
            });
        let mut frame_stats = BlurPassStats::default();
        let s1 = blur
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc,
                &src_view,
                src_key,
                &dst_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                &top_bar_region,
            )
            .expect("encode top-bar blur gpu");
        let s2 = blur
            .encode_region_backdrop_cached(
                &ctx,
                &mut enc,
                &src_view,
                src_key,
                &dst_view,
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                &quick_settings_region,
            )
            .expect("encode quick-settings blur gpu");
        frame_stats.accumulate(s1);
        frame_stats.accumulate(s2);
        let sub = ctx.queue().submit(std::iter::once(enc.finish()));
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: None,
            })
            .expect("poll blur submit");
        last_stats_4b = frame_stats;
    });
    assert_eq!(
        blur.source_bind_group_allocation_count(),
        1,
        "cached source bind group must allocate exactly once across full Suite 4 benchmark"
    );
    rows.push(BenchRow::from_samples(
        "4b",
        "BackdropBlurPipeline submit + poll(Wait) (1080p llvmpipe)",
        format!("{WARMUP_ITERS}w + {HEAVY_GPU_ITERS}"),
        samples_4b,
        format!(
            "coverage={:.2}%, scratch_allocs={}, src_bg_allocs={}, blur_passes={}, shadow_passes={}",
            last_stats_4b.blur_coverage_ratio() * 100.0,
            blur.scratch_allocation_count(),
            blur.source_bind_group_allocation_count(),
            last_stats_4b.blur_passes_executed,
            last_stats_4b.shadow_passes_executed
        ),
    ));
}

// ============================================================================
// Suite 5: Full `StageBSceneHost` End-to-End Frame (1280×720 & 1920×1080)
// ============================================================================

#[derive(Default)]
struct BenchShellClient {
    compositor: Option<WlCompositor>,
    manager: Option<KylverShellManagerV1>,
    frame_done_count: u32,
}

impl Dispatch<WlRegistry, ()> for BenchShellClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_compositor" && state.compositor.is_none() {
                state.compositor =
                    Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
            } else if interface == "kylver_shell_manager_v1" && state.manager.is_none() {
                state.manager =
                    Some(registry.bind::<KylverShellManagerV1, _, _>(name, version.min(1), qh, ()));
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for BenchShellClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for BenchShellClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KylverShellManagerV1, ()> for BenchShellClient {
    fn event(
        _: &mut Self,
        _: &KylverShellManagerV1,
        _: kylver_shell_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<KylverShellPanelV1, ()> for BenchShellClient {
    fn event(
        state: &mut Self,
        _: &KylverShellPanelV1,
        event: kylver_shell_panel_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, kylver_shell_panel_v1::Event::FrameDone { .. }) {
            state.frame_done_count = state.frame_done_count.saturating_add(1);
        }
    }
}

#[derive(Default)]
struct BenchWaylandClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
}

impl Dispatch<WlRegistry, ()> for BenchWaylandClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(5), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" if state.wm_base.is_none() => {
                    state.wm_base =
                        Some(registry.bind::<XdgWmBase, _, _>(name, version.min(5), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for BenchWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShm, ()> for BenchWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for BenchWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for BenchWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for BenchWaylandClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for BenchWaylandClient {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for BenchWaylandClient {
    fn event(
        _: &mut Self,
        xdg_surf: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surf.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for BenchWaylandClient {
    fn event(
        _: &mut Self,
        _: &XdgToplevel,
        _: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn pump<D: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<D>,
    data: &mut D,
) {
    for _ in 0..6 {
        conn.flush().expect("client flush");
        display.dispatch_clients(state).expect("server dispatch");
        display.flush_clients().expect("server flush");
        let _ = queue.dispatch_pending(data);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(data);
    }
}

fn pump_once<D: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<D>,
    data: &mut D,
) {
    conn.flush().expect("client flush");
    display.dispatch_clients(state).expect("server dispatch");
    display.flush_clients().expect("server flush");
    let _ = queue.dispatch_pending(data);
}

fn settle_springs(state: &mut KylverState) {
    for _ in 0..240 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

struct SolidShmBuffer {
    _file: File,
    _pool: WlShmPool,
    buffer: WlBuffer,
}

fn create_solid_shm_buffer(
    shm: &WlShm,
    qh: &QueueHandle<BenchWaylandClient>,
    width: i32,
    height: i32,
    rgba: [u8; 4],
) -> SolidShmBuffer {
    let stride = width * 4;
    let total = (stride * height) as usize;
    let bgra = [rgba[2], rgba[1], rgba[0], rgba[3]];
    let mut pixels = vec![0_u8; total];
    for px in pixels.as_chunks_mut::<4>().0 {
        *px = bgra;
    }
    let mut file = tempfile::tempfile().expect("shm tempfile");
    file.write_all(&pixels).expect("write shm pixels");
    file.flush().expect("flush shm file");
    let pool = shm.create_pool(file.as_fd(), total as i32, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, ());
    SolidShmBuffer {
        _file: file,
        _pool: pool,
        buffer,
    }
}

struct MountedBenchPanel {
    _surface: WlSurface,
    panel: KylverShellPanelV1,
    writer: ShmRingWriter,
    runtime: Runtime<BenchPanelModel>,
    glass: PanelGlassSpec,
    next_seq: u32,
}

impl MountedBenchPanel {
    fn commit_update(&mut self, blur_px: u32, wants_next_frame: bool, advance_tick: bool) {
        if advance_tick {
            self.runtime.state.tick = self.runtime.state.tick.wrapping_add(1);
        }
        self.glass.blur_px = blur_px;
        let _ = self.runtime.frame(0.0);
        let slot_idx = self.next_seq & 1;
        let slot_usize = slot_idx as usize;
        let inst_bytes: &[u8] = bytemuck::cast_slice(self.runtime.instances.as_slice());
        let inst_count = self
            .writer
            .write_slot_instances(slot_usize, inst_bytes)
            .expect("write slot instances");
        let atlas_w = rune::text::ATLAS_SIZE;
        let atlas_h = u32::try_from(self.runtime.text.atlas.data.len() / (atlas_w as usize))
            .expect("atlas height");
        let (dirty_y0, dirty_y1) = if let Some((y0, y1)) = self.runtime.text.atlas.dirty.take() {
            let y1 = y1.min(atlas_h);
            let start = (y0 as usize) * (atlas_w as usize);
            let end = (y1 as usize) * (atlas_w as usize);
            self.writer
                .write_slot_atlas_rows(
                    slot_usize,
                    y0,
                    y1,
                    &self.runtime.text.atlas.data[start..end],
                )
                .expect("write dirty atlas rows");
            (y0, y1)
        } else {
            (0, 0)
        };
        let frame_seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.panel.commit_frame(
            slot_idx,
            frame_seq,
            inst_count,
            dirty_y0,
            dirty_y1,
            atlas_w,
            atlas_h,
            self.glass.blur_px,
            u32::from(self.glass.opacity_u8),
            u32::from(wants_next_frame),
        );
    }
}

struct BenchPanelConfig<'a> {
    key: &'a str,
    layer: PanelLayer,
    role: PanelRole,
    geom: (i32, i32, u32, u32),
    bg: Color,
    accent: Color,
    label: &'static str,
    glass: PanelGlassSpec,
}

fn mount_bench_panel(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<BenchShellClient>,
    client: &mut BenchShellClient,
    cfg: BenchPanelConfig<'_>,
) -> MountedBenchPanel {
    let qh = queue.handle();
    let compositor = client.compositor.as_ref().expect("wl_compositor");
    let manager = client.manager.as_ref().expect("kylver_shell_manager_v1");

    let surface = compositor.create_surface(&qh, ());
    let panel = manager.create_panel(
        &surface,
        None,
        cfg.role,
        cfg.layer,
        cfg.key.to_owned(),
        &qh,
        (),
    );
    panel.set_geometry(cfg.geom.0, cfg.geom.1, cfg.geom.2, cfg.geom.3);
    panel.set_exclusive_zone(Edge::None, 0);
    panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    panel.set_visible(1);

    let mut runtime = Runtime::new(
        BenchPanelModel {
            bg: cfg.bg,
            accent: cfg.accent,
            label: cfg.label,
            tick: 0,
            width: cfg.geom.2 as f32,
        },
        bench_panel_view,
        (cfg.geom.2 as f32, cfg.geom.3 as f32),
        Env::new(true, 1.0),
    );
    runtime.set_font_smoothing(FontSmoothing::Off);
    runtime.set_transparent(true);
    // Pre-populate digits 0..9 in the glyph atlas so animations touch zero new atlas rows.
    for d in 0..10_u32 {
        runtime.state.tick = d * 11;
        let _ = runtime.frame(0.0);
    }
    runtime.state.tick = 0;
    let _ = runtime.frame(0.0);

    let layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create(cfg.key, layout).expect("create memfd ring");
    let inst_bytes: &[u8] = bytemuck::cast_slice(runtime.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write instances");
    let atlas_w = rune::text::ATLAS_SIZE;
    let atlas_h =
        u32::try_from(runtime.text.atlas.data.len() / (atlas_w as usize)).expect("atlas height");
    let _ = runtime.text.atlas.dirty.take();
    let end_bytes = (atlas_h as usize) * (atlas_w as usize);
    writer
        .write_slot_atlas_rows(0, 0, atlas_h, &runtime.text.atlas.data[..end_bytes])
        .expect("write initial full atlas");

    let ring_fd = writer.try_clone_fd().expect("clone ring fd");
    panel.attach_ring(
        ring_fd.as_fd(),
        u32::try_from(writer.byte_size()).expect("ring byte size fits u32"),
    );
    panel.commit_frame(
        0,
        1,
        inst_count,
        0,
        atlas_h,
        atlas_w,
        atlas_h,
        cfg.glass.blur_px,
        u32::from(cfg.glass.opacity_u8),
        0,
    );
    pump(display, state, conn, queue, client);

    MountedBenchPanel {
        _surface: surface,
        panel,
        writer,
        runtime,
        glass: cfg.glass,
        next_seq: 2,
    }
}

struct WaylandBenchWindow {
    _surface: WlSurface,
    _xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _buffer: SolidShmBuffer,
}

fn bench_suite_5_stage_b_e2e_for_resolution(out_w: u32, out_h: u32, rows: &mut Vec<BenchRow>) {
    let res_tag = format!("{out_w}×{out_h}");
    let temp_dir = tempfile::tempdir().expect("isolated bench tempdir");
    let layouts_dir = temp_dir.path().join("layouts");
    let workflows_dir = temp_dir.path().join("workflows");
    let grid_dir = layouts_dir.join("grid");
    fs::create_dir_all(&grid_dir).expect("create isolated layout dir");
    fs::create_dir_all(&workflows_dir).expect("create isolated workflows dir");

    fs::write(
        grid_dir.join("manifest.toml"),
        "id = \"bench.grid\"\nname = \"Bench Grid\"\nversion = \"0.1.0\"\nkind = \"layout\"\nentry = \"layout.luau\"\n",
    )
    .expect("write bench manifest");
    fs::write(
        grid_dir.join("layout.luau"),
        r#"--!strict
local Layout = {}
function Layout.compute(ctx)
	local poses = {}
	local n = #ctx.windows
	if n == 0 then
		return poses
	end
	local top_margin = 42
	local gap = 8
	local usable_w = ctx.output.width - gap * (n + 1)
	local tile_w = math.floor(usable_w / n)
	local tile_h = ctx.output.height - top_margin - gap
	for i, win in ipairs(ctx.windows) do
		poses[win.id] = {
			rect = {
				x = gap + (i - 1) * (tile_w + gap),
				y = top_margin,
				width = tile_w,
				height = tile_h,
			},
			scale = 1.0,
			anchor = { x = 0.5, y = 0.5 },
			rotation = 0.0,
			z_index = i - 1,
			opacity = 1.0,
			decorations = "tiling_border",
		}
	end
	return poses
end
return Layout
"#,
    )
    .expect("write bench layout.luau");

    let socket_path = temp_dir.path().join("wayland-bench.sock");
    let mut display: Display<KylverState> = Display::new().expect("Wayland Display::new");
    let mut state = KylverState::new_with_config_paths(
        display.handle(),
        socket_path.to_string_lossy().into_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        Some(&layouts_dir),
        Some(&workflows_dir),
        Some("bench.grid"),
        ThemeStore::new(SemanticTokens::dark_default()),
        Some(temp_dir.path().join("keybinds.toml")),
        Some(temp_dir.path().join("kylver-settings.sock")),
    )
    .expect("init isolated KylverState");

    // Connect Wayland client via UnixStream::pair (zero host socket touched).
    let (wl_server_sock, wl_client_sock) = UnixStream::pair().expect("wl UnixStream::pair");
    let _wl_server_client = display
        .handle()
        .insert_client(wl_server_sock, Arc::new(ClientState::default()))
        .expect("insert Wayland client");
    let wl_conn = Connection::from_socket(wl_client_sock).expect("wl Connection");
    let mut wl_queue = wl_conn.new_event_queue::<BenchWaylandClient>();
    let wl_qh = wl_queue.handle();
    let _wl_reg = wl_conn.display().get_registry(&wl_qh, ());
    let mut wl_client = BenchWaylandClient::default();
    pump(
        &mut display,
        &mut state,
        &wl_conn,
        &mut wl_queue,
        &mut wl_client,
    );

    let comp = wl_client
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .clone();
    let shm = wl_client.shm.as_ref().expect("wl_shm").clone();
    let wm_base = wl_client.wm_base.as_ref().expect("xdg_wm_base").clone();

    // Spawn 4 live wl_shm client windows (2 tiled + 2 floating).
    let mut windows = Vec::with_capacity(4);
    let win_colors = [
        [235_u8, 110, 35, 255],
        [40, 175, 225, 255],
        [150, 88, 228, 255],
        [62, 196, 130, 255],
    ];
    let tile_w = ((out_w as i32) - 24) / 2;
    let tile_h = (out_h as i32) - 50;
    let float_rects = [
        Rect::new(
            (out_w as f32) * 0.14,
            (out_h as f32) * 0.16,
            (out_w as f32) * 0.34,
            (out_h as f32) * 0.42,
        ),
        Rect::new(
            (out_w as f32) * 0.44,
            (out_h as f32) * 0.24,
            (out_w as f32) * 0.34,
            (out_h as f32) * 0.42,
        ),
    ];

    for (idx, rgba) in win_colors.into_iter().enumerate() {
        let surface = comp.create_surface(&wl_qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &wl_qh, ());
        let toplevel = xdg_surface.get_toplevel(&wl_qh, ());
        toplevel.set_title(format!("Bench Window {}", idx + 1));
        surface.commit();
        pump(
            &mut display,
            &mut state,
            &wl_conn,
            &mut wl_queue,
            &mut wl_client,
        );

        let (buf_w, buf_h) = if idx >= 2 {
            let r = float_rects[idx - 2];
            let wid = *state
                .core
                .window_order()
                .last()
                .expect("floating window id");
            state.dispatch(Action::ToggleFloating { id: wid });
            state.dispatch(Action::SetFloatingRect { id: wid, rect: r });
            (r.width as i32, r.height as i32)
        } else {
            (tile_w, tile_h)
        };

        let buf = create_solid_shm_buffer(&shm, &wl_qh, buf_w.max(64), buf_h.max(64), rgba);
        surface.attach(Some(&buf.buffer), 0, 0);
        surface.damage_buffer(0, 0, buf_w.max(64), buf_h.max(64));
        surface.commit();
        pump(
            &mut display,
            &mut state,
            &wl_conn,
            &mut wl_queue,
            &mut wl_client,
        );

        windows.push(WaylandBenchWindow {
            _surface: surface,
            _xdg_surface: xdg_surface,
            _toplevel: toplevel,
            _buffer: buf,
        });
    }
    settle_springs(&mut state);

    // Connect trusted mock shell and mount top-bar (blur_px=12) + quick-settings (blur_px=16).
    let (sh_server_sock, sh_client_sock) = UnixStream::pair().expect("shell UnixStream::pair");
    let _sh_server_client = display
        .handle()
        .insert_client(sh_server_sock, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let sh_conn = Connection::from_socket(sh_client_sock).expect("shell Connection");
    let mut sh_queue = sh_conn.new_event_queue::<BenchShellClient>();
    let sh_qh = sh_queue.handle();
    let _sh_reg = sh_conn.display().get_registry(&sh_qh, ());
    let mut sh_client = BenchShellClient::default();
    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut sh_client,
    );

    let mut top_bar = mount_bench_panel(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut sh_client,
        BenchPanelConfig {
            key: "top-bar",
            layer: PanelLayer::Bar,
            role: PanelRole::Bar,
            geom: (0, 0, out_w, 34),
            bg: Color {
                r: 0.08,
                g: 0.10,
                b: 0.14,
                a: 0.55,
            },
            accent: Color {
                r: 0.28,
                g: 0.64,
                b: 0.98,
                a: 1.0,
            },
            label: "KYLVER BAR",
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 185,
            },
        },
    );
    let qs_x = (out_w as i32) - 360 - 16;
    let mut quick_settings = mount_bench_panel(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut sh_client,
        BenchPanelConfig {
            key: "quick-settings",
            layer: PanelLayer::Overlay,
            role: PanelRole::Panel,
            geom: (qs_x.max(0), 46, 360, 456),
            bg: Color {
                r: 0.10,
                g: 0.12,
                b: 0.18,
                a: 0.62,
            },
            accent: Color {
                r: 0.30,
                g: 0.80,
                b: 0.65,
                a: 1.0,
            },
            label: "QUICK SETTINGS",
            glass: PanelGlassSpec {
                blur_px: 16,
                opacity_u8: 200,
            },
        },
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext for Suite 5");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let (out_tex, out_view) =
        create_target_texture(panel_host.context(), "bench-stage-b-output", out_w, out_h);

    // Use a stable target_source_key matching production DRM scanout slot caching.
    let display_opts = StageBRenderOptions {
        target_source_key: Some((1, 1)),
        ..StageBRenderOptions::display()
    };

    // Prime all caches with an initial end-to-end frame.
    let prime_report = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            display_opts,
        )
        .expect("prime StageBSceneHost frame");
    assert_eq!(prime_report.dirty_panels_encoded, 2);
    assert!(prime_report.blur_stats.blur_passes_executed >= 4);
    drain_gpu(panel_host.context());

    // 5a. evaluate_output_scanout (CPU).
    let scanout_caps = OutputScanoutCaps {
        output_size: Size::new(out_w as i32, out_h as i32),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
        ],
        supports_explicit_sync: true,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: kylver_gpu::TearingPolicy::Off,
    };
    let samples_5a = measure_samples(WARMUP_ITERS, MEASURED_ITERS, 1, || {
        let dec = scene_host.evaluate_output_scanout(black_box(&state), black_box(&scanout_caps));
        black_box(dec);
    });
    rows.push(BenchRow::from_samples(
        "5a",
        format!("StageB evaluate_output_scanout ({res_tag}, 4 wins + 2 panels)"),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        samples_5a,
        "CPU evaluation per frame",
    ));

    // 5b. sync_surface_buffers (CPU, steady state).
    let mut synced_count = 0_usize;
    let samples_5b = measure_samples(WARMUP_ITERS, MEASURED_ITERS, 1, || {
        let synced = scene_host.sync_surface_buffers(panel_host.context(), &mut state);
        synced_count = synced.surfaces.len();
        black_box(synced);
    });
    assert_eq!(
        synced_count, 4,
        "all 4 live wl_shm client windows must sync"
    );
    rows.push(BenchRow::from_samples(
        "5b",
        format!("StageB sync_surface_buffers ({res_tag}, steady state)"),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        samples_5b,
        format!("surfaces={synced_count}, 0 re-uploads"),
    ));

    // 5c. render_frame_into_view steady-state (blur enabled, idle panels, CPU-to-submit).
    let mut last_5c = StageBFrameReport::default();
    let mut max_bg_5c = 0_usize;
    let mut samples_5c = Vec::with_capacity(MEASURED_ITERS);
    for iter in 0..(WARMUP_ITERS + MEASURED_ITERS) {
        let t0 = Instant::now();
        let rep = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &out_view,
                Some(&out_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                display_opts,
            )
            .expect("5c render_frame_into_view");
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        if iter >= WARMUP_ITERS {
            max_bg_5c = max_bg_5c.max(rep.compositor_stats.bind_groups_created_last_frame);
            last_5c = rep;
            samples_5c.push(elapsed_ns);
        }
    }
    drain_gpu(panel_host.context());
    rows.push(BenchRow::from_samples(
        "5c",
        format!("StageB render_frame_into_view ({res_tag}, blur on, idle panels)"),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        samples_5c,
        format!(
            "scene_passes={}, blur_passes={}, bg_created={}, src_bg_allocs={}, dirty_panels={}",
            last_5c.scene_passes_encoded,
            last_5c.blur_stats.blur_passes_executed,
            max_bg_5c,
            scene_host
                .backdrop_blur
                .source_bind_group_allocation_count(),
            last_5c.dirty_panels_encoded
        ),
    ));

    // 5d. render_frame_into_view zero-blur fast path (blur_px = 0, idle panels).
    top_bar.commit_update(0, false, false);
    quick_settings.commit_update(0, false, false);
    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut sh_client,
    );
    // Render one settle frame to ingest the blur_px=0 commits so subsequent frames are idle.
    let _ = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            display_opts,
        )
        .expect("settle blur_px=0 frame");
    drain_gpu(panel_host.context());

    let mut last_5d = StageBFrameReport::default();
    let mut max_bg_5d = 0_usize;
    let mut samples_5d = Vec::with_capacity(MEASURED_ITERS);
    for iter in 0..(WARMUP_ITERS + MEASURED_ITERS) {
        let t0 = Instant::now();
        let rep = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &out_view,
                Some(&out_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                display_opts,
            )
            .expect("5d render_frame_into_view zero-blur");
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        if iter >= WARMUP_ITERS {
            assert_eq!(
                rep.blur_stats.blur_passes_executed, 0,
                "zero-blur fast path must execute 0 blur passes"
            );
            max_bg_5d = max_bg_5d.max(rep.compositor_stats.bind_groups_created_last_frame);
            last_5d = rep;
            samples_5d.push(elapsed_ns);
        }
    }
    drain_gpu(panel_host.context());
    rows.push(BenchRow::from_samples(
        "5d",
        format!("StageB render_frame_into_view ({res_tag}, blur_px=0 fast path)"),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        samples_5d,
        format!(
            "scene_passes={}, blur_passes={}, bg_created={}, dirty_panels={}",
            last_5d.scene_passes_encoded,
            last_5d.blur_stats.blur_passes_executed,
            max_bg_5d,
            last_5d.dirty_panels_encoded
        ),
    ));

    // Restore blur_px=12 / 16 for 5e and 5f.
    top_bar.commit_update(12, false, false);
    quick_settings.commit_update(16, false, false);
    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut sh_client,
    );
    let _ = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            display_opts,
        )
        .expect("restore blur_px=12/16 frame");
    drain_gpu(panel_host.context());

    // 5e. render_frame_into_view active panel animation (wants_next_frame=true, 1 panel committing
    //     new memfd frame every tick).
    let mut last_5e = StageBFrameReport::default();
    let mut max_bg_5e = 0_usize;
    let mut samples_5e = Vec::with_capacity(MEASURED_ITERS);
    for iter in 0..(WARMUP_ITERS + MEASURED_ITERS) {
        quick_settings.commit_update(16, true, true);
        pump_once(
            &mut display,
            &mut state,
            &sh_conn,
            &mut sh_queue,
            &mut sh_client,
        );

        let t0 = Instant::now();
        let rep = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &out_view,
                Some(&out_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                display_opts,
            )
            .expect("5e render_frame_into_view active animation");
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        if iter >= WARMUP_ITERS {
            assert_eq!(
                rep.dirty_panels_encoded, 1,
                "active panel animation must encode 1 dirty panel per tick"
            );
            max_bg_5e = max_bg_5e.max(rep.compositor_stats.bind_groups_created_last_frame);
            last_5e = rep;
            samples_5e.push(elapsed_ns);
        }
    }
    drain_gpu(panel_host.context());
    rows.push(BenchRow::from_samples(
        "5e",
        format!("StageB render_frame_into_view ({res_tag}, 1 panel animating)"),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        samples_5e,
        format!(
            "dirty_panels={}, scene_passes={}, blur_passes={}, bg_created={}",
            last_5e.dirty_panels_encoded,
            last_5e.scene_passes_encoded,
            last_5e.blur_stats.blur_passes_executed,
            max_bg_5e
        ),
    ));

    // Settle animated panel back to idle before 5f.
    quick_settings.commit_update(16, false, false);
    pump(
        &mut display,
        &mut state,
        &sh_conn,
        &mut sh_queue,
        &mut sh_client,
    );
    let _ = scene_host
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &out_view,
            Some(&out_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            display_opts,
        )
        .expect("settle panel before 5f");
    drain_gpu(panel_host.context());

    // 5f. render_frame_into_view with poll(Wait) (llvmpipe end-to-end, 30 iterations).
    let mut last_5f = StageBFrameReport::default();
    let mut samples_5f = Vec::with_capacity(E2E_GPU_ITERS);
    for iter in 0..(WARMUP_ITERS + E2E_GPU_ITERS) {
        let t0 = Instant::now();
        let rep = scene_host
            .render_frame_into_view(
                &mut state,
                &mut panel_host,
                &out_view,
                Some(&out_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                display_opts,
            )
            .expect("5f render_frame_into_view");
        drain_gpu(panel_host.context());
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        if iter >= WARMUP_ITERS {
            last_5f = rep;
            samples_5f.push(elapsed_ns);
        }
    }
    assert_eq!(
        scene_host
            .backdrop_blur
            .source_bind_group_allocation_count(),
        1,
        "StageBSceneHost must allocate cached blur source bind group exactly once"
    );
    rows.push(BenchRow::from_samples(
        "5f",
        format!("StageB render_frame + poll(Wait) ({res_tag}, llvmpipe E2E)"),
        format!("{WARMUP_ITERS}w + {E2E_GPU_ITERS}"),
        samples_5f,
        format!(
            "scene_passes={}, blur_passes={}, coverage={:.2}%",
            last_5f.scene_passes_encoded,
            last_5f.blur_stats.blur_passes_executed,
            last_5f.blur_stats.blur_coverage_ratio() * 100.0
        ),
    ));

    // Keep live client handles alive until resolution suite completes.
    drop(windows);
    drop(top_bar);
    drop(quick_settings);
}

// ============================================================================
// Suite 6: `MemfdPanelHost` Idle Renderer Pool & `DrmCtmController` Encoding
// ============================================================================

fn bench_suite_6_pool_and_ctm(rows: &mut Vec<BenchRow>) {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext for Suite 6");
    let mut host = MemfdPanelHost::new_internal_texture(ctx);
    // Keep pool capped at 12 during active-reclaim benchmark so checkout reuses warm renderers.
    host.set_max_idle_renderers(12);

    let mut rings: Vec<DirectPanelRing> = Vec::with_capacity(12);
    for idx in 0..12_u64 {
        let key = format!("panel-{idx:02}");
        let ring = DirectPanelRing::register_and_seed(
            &mut host,
            DirectPanelSpec {
                id: PanelId(idx + 1),
                key: &key,
                width: 320,
                height: 64,
                bg: Color {
                    r: 0.08,
                    g: 0.10,
                    b: 0.14,
                    a: 0.85,
                },
                accent: Color {
                    r: 0.30,
                    g: 0.65,
                    b: 0.95,
                    a: 1.0,
                },
                label: "PANEL",
                glass: PanelGlassSpec {
                    blur_px: 0,
                    opacity_u8: 220,
                },
            },
        );
        rings.push(ring);
    }

    // Encode all 12 panels once so all 12 allocate & attach a Rune Renderer.
    {
        let mut enc =
            host.context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("bench-suite6-seed"),
                });
        let encoded = host
            .encode_dirty_panels(&mut enc)
            .expect("encode 12 initial panels");
        assert_eq!(encoded, 12);
        host.context().queue().submit(std::iter::once(enc.finish()));
        drain_gpu(host.context());
    }
    assert_eq!(host.memory_stats().attached_renderers, 12);

    // 6a-active: Reclaiming 12 attached renderers back into the idle pool.
    let mut active_reclaim_samples = Vec::with_capacity(HEAVY_GPU_ITERS);
    for iter in 0..(WARMUP_ITERS + HEAVY_GPU_ITERS) {
        // Re-attach renderers from warm pool via commit+encode before timing reclaim.
        if host.memory_stats().attached_renderers < 12 {
            host.advance_frame();
            for ring in &mut rings {
                let slot = ring.next_seq & 1;
                let meta = ring.write_slot(slot, false, false);
                host.queue_commit(ring.id, meta)
                    .expect("re-queue panel commit");
            }
            let mut enc =
                host.context()
                    .device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("bench-suite6-reattach"),
                    });
            let _ = host
                .encode_dirty_panels(&mut enc)
                .expect("re-attach 12 renderers");
            drop(enc.finish());
        }
        for _ in 0..120 {
            host.advance_frame();
        }
        let t0 = Instant::now();
        let reclaimed = host.reclaim_idle_renderers(120);
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        assert_eq!(reclaimed, 12, "all 12 idle panels must be reclaimed");
        if iter >= WARMUP_ITERS {
            active_reclaim_samples.push(elapsed_ns);
        }
    }
    let stats_after_reclaim = host.memory_stats();
    rows.push(BenchRow::from_samples(
        "6a",
        "MemfdPanelHost::reclaim_idle_renderers (12 active -> pool)",
        format!("{WARMUP_ITERS}w + {HEAVY_GPU_ITERS}"),
        active_reclaim_samples,
        format!(
            "reclaimed=12, attached={}, pooled={}",
            stats_after_reclaim.attached_renderers, stats_after_reclaim.idle_pooled_renderers
        ),
    ));

    // 6a-scan: Per-VSync steady-state scan across 12 registered panels (after capping pool to 4).
    host.set_max_idle_renderers(4);
    let samples_6a_scan = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let reclaimed = host.reclaim_idle_renderers(black_box(120));
        black_box(reclaimed);
    });
    let stats_steady = host.memory_stats();
    rows.push(BenchRow::from_samples(
        "6a'",
        "MemfdPanelHost::reclaim_idle_renderers (12 panels, steady scan)",
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_6a_scan,
        format!(
            "panels={}, attached={}, pooled={}/{}",
            stats_steady.panel_count,
            stats_steady.attached_renderers,
            stats_steady.idle_pooled_renderers,
            stats_steady.max_idle_renderers
        ),
    ));

    // 6b. ColorTransformMatrix::from_kelvin(3400).to_drm_ctm_blob().
    let verify_blob = ColorTransformMatrix::from_kelvin(3400).to_drm_ctm_blob();
    assert_eq!(verify_blob.len(), 72);
    let samples_6b = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let blob = ColorTransformMatrix::from_kelvin(black_box(3400)).to_drm_ctm_blob();
        black_box(blob);
    });
    rows.push(BenchRow::from_samples(
        "6b",
        "ColorTransformMatrix::from_kelvin(3400).to_drm_ctm_blob()",
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_6b,
        "72-byte Linux DRM S31.32 CTM blob",
    ));
}

fn print_markdown_table(
    adapter_name: &str,
    backend: wgpu::Backend,
    is_sw: bool,
    rows: &[BenchRow],
) {
    println!("# Stage B Performance Benchmark Results");
    println!();
    println!("- **Adapter:** `{adapter_name}` (`{backend:?}`, software_rasterizer=`{is_sw}`)");
    println!(
        "- **Build:** `opt-level = 3`, 100% safe Rust, headless isolated (zero host display/D-Bus/XDG)"
    );
    println!();
    println!("| Suite | Benchmark | Iterations | min | p50 | p95 | p99 | Counters / Notes |");
    println!("| :--- | :--- | :--- | ---: | ---: | ---: | ---: | :--- |");
    for row in rows {
        println!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |",
            row.suite,
            row.name,
            row.iters,
            format_duration_ns(row.min_ns),
            format_duration_ns(row.p50_ns),
            format_duration_ns(row.p95_ns),
            format_duration_ns(row.p99_ns),
            row.notes,
        );
    }
}

fn main() {
    let probe_ctx = VulkanHostContext::new().expect("probe VulkanHostContext");
    let caps = probe_ctx.capabilities().clone();
    drop(probe_ctx);

    let mut rows = Vec::with_capacity(24);
    bench_suite_1_direct_scanout(&mut rows);
    bench_suite_2_kylver_ssd(&mut rows);
    bench_suite_3_scene_compositor(&mut rows);
    bench_suite_4_backdrop_blur(&mut rows);
    bench_suite_5_stage_b_e2e_for_resolution(1280, 720, &mut rows);
    bench_suite_5_stage_b_e2e_for_resolution(1920, 1080, &mut rows);
    bench_suite_6_pool_and_ctm(&mut rows);

    print_markdown_table(
        &caps.adapter_name,
        caps.backend,
        caps.is_software_rasterizer,
        &rows,
    );
}
