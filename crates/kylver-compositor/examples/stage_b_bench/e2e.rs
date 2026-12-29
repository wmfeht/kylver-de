// SPDX-License-Identifier: MIT

use super::*;
use kylver_gpu::wgpu;
#[path = "clients.rs"]
mod clients;
use clients::{Peer, WindowGlobals};

// Suite 5: Full `StageBSceneHost` End-to-End Frame (1280×720 & 1920×1080)

pub(super) fn bench_suite_5_stage_b_e2e_for_resolution(
    out_w: u32,
    out_h: u32,
    rows: &mut Vec<BenchRow>,
) {
    let res_tag = format!("{out_w}×{out_h}");
    let temp_dir = tempfile::tempdir().expect("isolated bench tempdir");
    let layouts_dir = temp_dir.path().join("layouts");
    let workflows_dir = temp_dir.path().join("workflows");
    let grid_dir = layouts_dir.join("grid");
    write_layout(&grid_dir, &workflows_dir);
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

    let mut wl = Peer::<BenchWaylandClient>::connect(&mut display, &mut state);
    let globals = WindowGlobals::bind(&wl.data);
    let windows = globals.spawn_windows((&mut display, &mut state), &mut wl, (out_w, out_h));
    // Connect trusted mock shell and mount top-bar (blur_px=12) + quick-settings (blur_px=16).
    let mut shell = Peer::<BenchShellClient>::connect(&mut display, &mut state);
    let (mut top_bar, mut quick_settings) =
        mount_shell_panels(&mut display, &mut state, &mut shell, out_w);

    let mut bench = FrameBench::new(&mut state, (out_w, out_h), &res_tag);
    // Prime all caches with an initial end-to-end frame.
    let prime_report = bench.render("prime StageBSceneHost frame");
    assert_eq!(prime_report.dirty_panels_encoded, 2);
    assert!(prime_report.blur_stats.blur_passes_executed >= 4);
    drain_gpu(bench.panel_host.context());
    let scanout_caps = bench.cpu(rows);
    bench.idle(rows);

    // 5d. render_frame_into_view zero-blur fast path (blur_px = 0, idle panels).
    top_bar.commit_update(0, false, false);
    quick_settings.commit_update(0, false, false);
    shell.pump(&mut display, bench.state);
    // Render one settle frame to ingest the blur_px=0 commits so subsequent frames are idle.
    bench.settle("settle blur_px=0 frame");
    bench.zero_blur(rows);

    // Restore blur_px=12 / 16 for 5e and 5f.
    top_bar.commit_update(12, false, false);
    quick_settings.commit_update(16, false, false);
    shell.pump(&mut display, bench.state);
    bench.settle("restore blur_px=12/16 frame");
    bench.animate(rows, |state| {
        quick_settings.commit_update(16, true, true);
        shell.pump_once(&mut display, state);
    });
    // Settle animated panel back to idle before 5f.
    quick_settings.commit_update(16, false, false);
    shell.pump(&mut display, bench.state);
    bench.settle("settle panel before 5f");
    bench.gpu(rows);

    // Keep live client handles alive until resolution suite completes.
    drop(windows);
    drop(top_bar);
    drop(quick_settings);
    drop(scanout_caps);
}

fn write_layout(grid_dir: &std::path::Path, workflows_dir: &std::path::Path) {
    fs::create_dir_all(grid_dir).expect("create isolated layout dir");
    fs::create_dir_all(workflows_dir).expect("create isolated workflows dir");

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
    bg: Color,
    accent: Color,
    label: &'static str,
    glass: PanelGlassSpec,
}

fn mount_shell_panels(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    shell: &mut Peer<BenchShellClient>,
    out_w: u32,
) -> (MountedBenchPanel, MountedBenchPanel) {
    let top_bar = mount_bench_panel(
        (display, state),
        shell,
        BenchPanelConfig::TOP_BAR,
        (0, 0, out_w, 34),
    );
    let qs_x = (out_w as i32) - 360 - 16;
    let quick_settings = mount_bench_panel(
        (display, state),
        shell,
        BenchPanelConfig::SETTINGS,
        (qs_x.max(0), 46, 360, 456),
    );
    (top_bar, quick_settings)
}

fn mount_bench_panel(
    (display, state): (&mut Display<KylverState>, &mut KylverState),
    shell: &mut Peer<BenchShellClient>,
    cfg: BenchPanelConfig<'_>,
    geom: (i32, i32, u32, u32),
) -> MountedBenchPanel {
    let qh = shell.queue.handle();
    let compositor = shell.data.compositor.as_ref().expect("wl_compositor");
    let manager = shell
        .data
        .manager
        .as_ref()
        .expect("kylver_shell_manager_v1");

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
    panel.set_geometry(geom.0, geom.1, geom.2, geom.3);
    panel.set_exclusive_zone(Edge::None, 0);
    panel.set_keyboard_interactivity(KeyboardInteractivity::None);
    panel.set_visible(1);

    let mut runtime = panel_runtime(cfg.bg, cfg.accent, cfg.label, (geom.2, geom.3));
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
    shell.pump(display, state);

    MountedBenchPanel {
        _surface: surface,
        panel,
        writer,
        runtime,
        glass: cfg.glass,
        next_seq: 2,
    }
}

impl BenchPanelConfig<'static> {
    const TOP_BAR: Self = BenchPanelConfig {
        key: "top-bar",
        layer: PanelLayer::Bar,
        role: PanelRole::Bar,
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
    };
    const SETTINGS: Self = BenchPanelConfig {
        key: "quick-settings",
        layer: PanelLayer::Overlay,
        role: PanelRole::Panel,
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
    };
}

struct FrameBench<'a> {
    state: &'a mut KylverState,
    // Drop the view before its texture, then the scene before the panel host.
    out_view: wgpu::TextureView,
    out_tex: wgpu::Texture,
    scene_host: StageBSceneHost,
    panel_host: MemfdPanelHost,
    size: (u32, u32),
    display_opts: StageBRenderOptions,
    res_tag: &'a str,
}

impl<'a> FrameBench<'a> {
    fn new(state: &'a mut KylverState, (out_w, out_h): (u32, u32), res_tag: &'a str) -> Self {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext for Suite 5");
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        let (out_tex, out_view) =
            create_target_texture(panel_host.context(), "bench-stage-b-output", out_w, out_h);

        // Use a stable target_source_key matching production DRM scanout slot caching.
        let display_opts = StageBRenderOptions {
            target_source_key: Some((1, 1)),
            ..StageBRenderOptions::display()
        };

        Self {
            state,
            panel_host,
            scene_host,
            out_tex,
            out_view,
            size: (out_w, out_h),
            display_opts,
            res_tag,
        }
    }

    fn render(&mut self, message: &str) -> StageBFrameReport {
        self.scene_host
            .render_frame_into_view(
                self.state,
                &mut self.panel_host,
                &self.out_view,
                Some(&self.out_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                self.size,
                self.display_opts,
            )
            .expect(message)
    }

    fn settle(&mut self, message: &str) {
        let _ = self.render(message);
        drain_gpu(self.panel_host.context());
    }

    fn cpu(&mut self, rows: &mut Vec<BenchRow>) -> OutputScanoutCaps {
        let res_tag = self.res_tag;
        let (out_w, out_h) = self.size;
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
            hdr_enabled: false,
            output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
            output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
            has_output_hdr_shader_override: false,
            disallow_overlays_for_capture_tap: false,
        };
        let samples_5a = measure_samples(WARMUP_ITERS, MEASURED_ITERS, 1, || {
            let dec = self
                .scene_host
                .evaluate_output_scanout(black_box(&*self.state), black_box(&scanout_caps));
            black_box(dec);
        });
        rows.push(BenchRow::from_samples(
            (
                "5a",
                format!("StageB evaluate_output_scanout ({res_tag}, 4 wins + 2 panels)"),
            ),
            format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
            samples_5a,
            "CPU evaluation per frame",
        ));

        // 5b. sync_surface_buffers (CPU, steady state).
        let mut synced_count = 0_usize;
        let samples_5b = measure_samples(WARMUP_ITERS, MEASURED_ITERS, 1, || {
            let synced = self
                .scene_host
                .sync_surface_buffers(self.panel_host.context(), self.state);
            synced_count = synced.surfaces.len();
            black_box(synced);
        });
        assert_eq!(
            synced_count, 4,
            "all 4 live wl_shm client windows must sync"
        );
        rows.push(BenchRow::from_samples(
            (
                "5b",
                format!("StageB sync_surface_buffers ({res_tag}, steady state)"),
            ),
            format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
            samples_5b,
            format!("surfaces={synced_count}, 0 re-uploads"),
        ));

        scanout_caps
    }

    fn measure_to_submit(
        &mut self,
        message: &str,
        mut before_frame: impl FnMut(&mut KylverState),
        validate: impl Fn(&StageBFrameReport),
    ) -> (StageBFrameReport, usize, u64, Vec<f64>) {
        let mut last = StageBFrameReport::default();
        let mut max_bg = 0_usize;
        let mut samples = Vec::with_capacity(MEASURED_ITERS);
        let mut submits_before = 0_u64;
        for iter in 0..(WARMUP_ITERS + MEASURED_ITERS) {
            if iter == WARMUP_ITERS {
                submits_before = self.panel_host.context().queue().submitted_batch_count();
            }
            before_frame(self.state);
            let t0 = Instant::now();
            let rep = self.render(message);
            let elapsed_ns = t0.elapsed().as_nanos() as f64;
            if iter >= WARMUP_ITERS {
                validate(&rep);
                max_bg = max_bg.max(rep.compositor_stats.bind_groups_created_last_frame);
                last = rep;
                samples.push(elapsed_ns);
            }
        }
        let submits_delta = self
            .panel_host
            .context()
            .queue()
            .submitted_batch_count()
            .saturating_sub(submits_before);
        drain_gpu(self.panel_host.context());
        (last, max_bg, submits_delta, samples)
    }

    fn idle(&mut self, rows: &mut Vec<BenchRow>) {
        let res_tag = self.res_tag;
        // 5c. render_frame_into_view steady-state (blur enabled, idle panels, CPU-to-submit).
        let (last_5c, max_bg_5c, submits_5c, samples_5c) =
            self.measure_to_submit("5c render_frame_into_view", |_| {}, |_| {});
        rows.push(BenchRow::from_samples(
            (
                "5c",
                format!("StageB render_frame_into_view ({res_tag}, blur on, idle panels)"),
            ),
            format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
            samples_5c,
            format!(
                "submits={submits_5c}/{MEASURED_ITERS}, scene_passes={}, blur_passes={}, bg_created={}, src_bg_allocs={}, dirty_panels={}",
                last_5c.scene_passes_encoded,
                last_5c.blur_stats.blur_passes_executed,
                max_bg_5c,
                self.scene_host
                    .backdrop_blur
                    .source_bind_group_allocation_count(),
                last_5c.dirty_panels_encoded
            ),
        ));
    }

    fn zero_blur(&mut self, rows: &mut Vec<BenchRow>) {
        let res_tag = self.res_tag;
        let (last_5d, max_bg_5d, submits_5d, samples_5d) = self.measure_to_submit(
            "5d render_frame_into_view zero-blur",
            |_| {},
            |rep| {
                assert_eq!(
                    rep.blur_stats.blur_passes_executed, 0,
                    "zero-blur fast path must execute 0 blur passes"
                );
            },
        );
        rows.push(BenchRow::from_samples(
            (
                "5d",
                format!("StageB render_frame_into_view ({res_tag}, blur_px=0 fast path)"),
            ),
            format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
            samples_5d,
            format!(
                "submits={submits_5d}/{MEASURED_ITERS}, scene_passes={}, blur_passes={}, bg_created={}, dirty_panels={}",
                last_5d.scene_passes_encoded,
                last_5d.blur_stats.blur_passes_executed,
                max_bg_5d,
                last_5d.dirty_panels_encoded
            ),
        ));
    }

    fn animate(&mut self, rows: &mut Vec<BenchRow>, advance: impl FnMut(&mut KylverState)) {
        let res_tag = self.res_tag;
        // 5e. render_frame_into_view active panel animation (wants_next_frame=true, 1 panel committing
        //     new memfd frame every tick).
        let (last_5e, max_bg_5e, submits_5e, samples_5e) = self.measure_to_submit(
            "5e render_frame_into_view active animation",
            advance,
            |rep| {
                assert_eq!(
                    rep.dirty_panels_encoded, 1,
                    "active panel animation must encode 1 dirty panel per tick"
                );
            },
        );
        rows.push(BenchRow::from_samples(
            (
                "5e",
                format!("StageB render_frame_into_view ({res_tag}, 1 panel animating)"),
            ),
            format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
            samples_5e,
            format!(
                "submits={submits_5e}/{MEASURED_ITERS}, dirty_panels={}, scene_passes={}, blur_passes={}, bg_created={}",
                last_5e.dirty_panels_encoded,
                last_5e.scene_passes_encoded,
                last_5e.blur_stats.blur_passes_executed,
                max_bg_5e
            ),
        ));
    }

    fn gpu(&mut self, rows: &mut Vec<BenchRow>) {
        let res_tag = self.res_tag;
        // 5f. render_frame_into_view with poll(Wait) (llvmpipe end-to-end, 30 iterations).
        let mut last_5f = StageBFrameReport::default();
        let mut samples_5f = Vec::with_capacity(E2E_GPU_ITERS);
        let mut submits_before = 0_u64;
        for iter in 0..(WARMUP_ITERS + E2E_GPU_ITERS) {
            if iter == WARMUP_ITERS {
                submits_before = self.panel_host.context().queue().submitted_batch_count();
            }
            let t0 = Instant::now();
            let rep = self.render("5f render_frame_into_view");
            drain_gpu(self.panel_host.context());
            let elapsed_ns = t0.elapsed().as_nanos() as f64;
            if iter >= WARMUP_ITERS {
                last_5f = rep;
                samples_5f.push(elapsed_ns);
            }
        }
        let submits_5f = self
            .panel_host
            .context()
            .queue()
            .submitted_batch_count()
            .saturating_sub(submits_before);
        assert_eq!(
            self.scene_host
                .backdrop_blur
                .source_bind_group_allocation_count(),
            1,
            "StageBSceneHost must allocate cached blur source bind group exactly once"
        );
        rows.push(BenchRow::from_samples(
            (
                "5f",
                format!("StageB render_frame + poll(Wait) ({res_tag}, llvmpipe E2E)"),
            ),
            format!("{WARMUP_ITERS}w + {E2E_GPU_ITERS}"),
            samples_5f,
            format!(
                "submits={submits_5f}/{E2E_GPU_ITERS}, scene_passes={}, blur_passes={}, coverage={:.2}%",
                last_5f.scene_passes_encoded,
                last_5f.blur_stats.blur_passes_executed,
                last_5f.blur_stats.blur_coverage_ratio() * 100.0
            ),
        ));
    }
}
