// SPDX-License-Identifier: MIT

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

#[path = "stage_b_bench/blur.rs"]
mod blur;
#[path = "stage_b_bench/cpu.rs"]
mod cpu;
#[path = "stage_b_bench/e2e.rs"]
mod e2e;
#[path = "stage_b_bench/pool.rs"]
mod pool;
#[path = "stage_b_bench/scene.rs"]
mod scene;
use cpu::build_ssd_bench_specs;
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
            Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use kylver_ssd::{SsdSceneBuilder, SsdWindowSpec, SsdWindowState, hit_test_window};
use kylver_tokens::{SemanticTokens, ThemeStore};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, row, text};
use smithay::reexports::wayland_server::Display;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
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
        (suite, name): (&'static str, impl Into<String>),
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
    let mut run_batch = || {
        for _ in 0..batch {
            f();
        }
    };
    for _ in 0..warmup {
        run_batch();
    }
    let mut samples = Vec::with_capacity(measured);
    for _ in 0..measured {
        let start = Instant::now();
        run_batch();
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

fn panel_runtime(
    bg: Color,
    accent: Color,
    label: &'static str,
    (width, height): (u32, u32),
) -> Runtime<BenchPanelModel> {
    let mut runtime = Runtime::new(
        BenchPanelModel {
            bg,
            accent,
            label,
            tick: 0,
            width: width as f32,
        },
        bench_panel_view,
        (width as f32, height as f32),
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

    runtime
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

        let runtime = panel_runtime(spec.bg, spec.accent, spec.label, (spec.width, spec.height));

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

// Stateless interfaces either ignore events or reply directly on the proxy.
trait ProxyEvents<I: Proxy> {
    fn handle(_: &I, _: I::Event) {}
}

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

impl ProxyEvents<WlCompositor> for BenchShellClient {}
impl ProxyEvents<WlSurface> for BenchShellClient {}
impl ProxyEvents<KylverShellManagerV1> for BenchShellClient {}

impl<I: Proxy> Dispatch<I, ()> for BenchShellClient
where
    Self: ProxyEvents<I>,
{
    fn event(
        _: &mut Self,
        proxy: &I,
        event: I::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        Self::handle(proxy, event);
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

impl ProxyEvents<WlCompositor> for BenchWaylandClient {}
impl ProxyEvents<WlShm> for BenchWaylandClient {}
impl ProxyEvents<WlShmPool> for BenchWaylandClient {}
impl ProxyEvents<WlBuffer> for BenchWaylandClient {}
impl ProxyEvents<WlSurface> for BenchWaylandClient {}
impl ProxyEvents<XdgToplevel> for BenchWaylandClient {}

impl<I: Proxy> Dispatch<I, ()> for BenchWaylandClient
where
    Self: ProxyEvents<I>,
{
    fn event(
        _: &mut Self,
        proxy: &I,
        event: I::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        Self::handle(proxy, event);
    }
}

impl ProxyEvents<XdgWmBase> for BenchWaylandClient {
    fn handle(wm: &XdgWmBase, event: xdg_wm_base::Event) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl ProxyEvents<XdgSurface> for BenchWaylandClient {
    fn handle(xdg_surf: &XdgSurface, event: xdg_surface::Event) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surf.ack_configure(serial);
        }
    }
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
    cpu::bench_suite_1_direct_scanout(&mut rows);
    cpu::bench_suite_2_kylver_ssd(&mut rows);
    scene::bench_suite_3_scene_compositor(&mut rows);
    blur::bench_suite_4_backdrop_blur(&mut rows);
    e2e::bench_suite_5_stage_b_e2e_for_resolution(1280, 720, &mut rows);
    e2e::bench_suite_5_stage_b_e2e_for_resolution(1920, 1080, &mut rows);
    pool::bench_suite_6_pool_and_ctm(&mut rows);

    print_markdown_table(
        &caps.adapter_name,
        caps.backend,
        caps.is_software_rasterizer,
        &rows,
    );
}
