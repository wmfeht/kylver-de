// SPDX-License-Identifier: MIT

use super::*;
use kylver_gpu::wgpu;

// Suite 3: `SceneCompositor` Steady-State CPU Prepare + Encode (1920×1080)

pub(super) fn bench_suite_3_scene_compositor(rows: &mut Vec<BenchRow>) {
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
    upload_windows(&panel_host, &mut shm_cache, &specs);
    // 4 SsdOverlay windows (the 4 floating windows).
    let tokens = SemanticTokens::dark_default().normalized();
    let mut ssd_builder = SsdSceneBuilder::new();
    let ssd_instances = build_overlays(&mut ssd_builder, &specs, &tokens);
    // 2 InternalTexture MemfdPanelHost panels: top-bar (1920×34) + quick-settings (360×456).
    let top_bar_id = TOP_BAR.id;
    let qs_id = QUICK_SETTINGS.id;
    let _top_bar_ring = DirectPanelRing::register_and_seed(&mut panel_host, TOP_BAR);
    let _qs_ring = DirectPanelRing::register_and_seed(&mut panel_host, QUICK_SETTINGS);
    seed_panels(&mut panel_host);
    let items = scene_items(&specs, &ssd_instances, top_bar_id, qs_id);
    let frame = SceneFrame {
        output_width: out_w,
        output_height: out_h,
        clear_color: [0.06, 0.07, 0.10, 1.0],
        items: &items,
        ..SceneFrame::default()
    };

    let mut scene = SceneBench {
        panel_host: &panel_host,
        compositor: &mut compositor,
        shm_cache: &shm_cache,
        ssd_builder: &mut ssd_builder,
        target_view: &target_view,
    };
    scene.measure(&frame, rows);
}

fn upload_windows(
    panel_host: &MemfdPanelHost,
    shm_cache: &mut ShmTextureCache,
    specs: &[SsdWindowSpec],
) {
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
}

type Overlay = (WindowId, WindowPose, Vec<rune::render::Instance>, u64);

fn build_overlays(
    ssd_builder: &mut SsdSceneBuilder,
    specs: &[SsdWindowSpec],
    tokens: &SemanticTokens,
) -> Vec<Overlay> {
    let mut ssd_instances = Vec::with_capacity(4);
    for spec in specs.iter().skip(4) {
        let (inst, rev) = ssd_builder.sync_window_with_revision(spec, tokens, 1);
        ssd_instances.push((spec.window_id, spec.pose.clone(), inst.to_vec(), rev));
    }
    ssd_instances
}

const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r, g, b, a }
}

const TOP_BAR: DirectPanelSpec<'static> = DirectPanelSpec {
    id: PanelId(1),
    key: "top-bar",
    width: 1920,
    height: 34,
    bg: rgba(0.08, 0.10, 0.14, 0.72),
    accent: rgba(0.25, 0.62, 0.96, 1.0),
    label: "KYLVER BAR",
    glass: PanelGlassSpec {
        blur_px: 12,
        opacity_u8: 185,
    },
};

const QUICK_SETTINGS: DirectPanelSpec<'static> = DirectPanelSpec {
    id: PanelId(2),
    key: "quick-settings",
    width: 360,
    height: 456,
    bg: rgba(0.10, 0.12, 0.18, 0.78),
    accent: rgba(0.32, 0.78, 0.68, 1.0),
    label: "QUICK SETTINGS",
    glass: PanelGlassSpec {
        blur_px: 16,
        opacity_u8: 200,
    },
};

fn seed_panels(panel_host: &mut MemfdPanelHost) {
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
    let guards = panel_host.take_pending_submit_guards();
    panel_host
        .context()
        .queue()
        .submit(std::iter::once(init_enc.finish()));
    for guard in guards {
        guard.settle_submitted();
    }
    drain_gpu(panel_host.context());
}

fn scene_items<'a>(
    specs: &[SsdWindowSpec],
    ssd_instances: &'a [Overlay],
    top_bar_id: PanelId,
    qs_id: PanelId,
) -> Vec<SceneItem<'a>> {
    // Build reusable SceneItem slice: 8 SHM windows + 4 SSD overlays + 2 shell panels = 14 items.
    let mut items: Vec<SceneItem<'_>> = Vec::with_capacity(14);
    for (idx, spec) in specs.iter().enumerate() {
        let mut quad = SceneQuad::new(spec.pose.clone());
        quad.corner_radii_px = [8.0; 4];
        items.push(SceneItem::TexturedQuad {
            texture: SceneTextureKey::ShmBuffer(ClientBufferId((idx as u64) + 1)),
            quad,
        });
    }
    for (win_id, pose, inst, rev) in ssd_instances {
        items.push(SceneItem::SsdOverlay(SsdDrawItem {
            window_id: *win_id,
            pose: pose.clone(),
            instances: inst.as_slice(),
            content_revision: Some(*rev),
            color_uniforms: None,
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
    items
}

struct SceneBench<'a> {
    panel_host: &'a MemfdPanelHost,
    compositor: &'a mut SceneCompositor,
    shm_cache: &'a ShmTextureCache,
    ssd_builder: &'a mut SsdSceneBuilder,
    target_view: &'a wgpu::TextureView,
}
impl SceneBench<'_> {
    fn measure(&mut self, frame: &SceneFrame<'_>, rows: &mut Vec<BenchRow>) {
        let ctx_ref = self.panel_host.context();
        let mut encode_samples = Vec::with_capacity(MEASURED_ITERS);
        let mut submit_samples = Vec::with_capacity(MEASURED_ITERS);
        let mut max_bg_created = 0_usize;
        let mut max_slab_grows = 0_usize;
        let mut max_ssd_renders = 0_usize;
        let mut last_draws = 0_usize;

        for iter in 0..(WARMUP_ITERS + MEASURED_ITERS) {
            let (enc_ns, sub_ns) = self.encode_and_submit(frame);
            if iter >= WARMUP_ITERS {
                let stats = self.compositor.stats();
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
("3a", "SceneCompositor CPU encode (1080p: 8 SHM + 4 SSD + 2 panels)"),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        encode_samples,
        format!(
            "draws={last_draws}, bg_created={max_bg_created}, slab_grows={max_slab_grows}, ssd_renders={max_ssd_renders}"
        ),
    ));
        rows.push(BenchRow::from_samples(
            ("3b", "SceneCompositor queue.submit (1080p, no poll)"),
            format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
            submit_samples,
            "submit only (no poll(Wait))",
        ));
    }

    fn encode_and_submit(&mut self, frame: &SceneFrame<'_>) -> (f64, f64) {
        let ctx_ref = self.panel_host.context();
        let t_enc = Instant::now();
        self.compositor.begin_frame();
        let mut encoder =
            ctx_ref
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("bench-suite3-scene"),
                });
        let mut resources = SceneResources {
            dmabufs: None,
            shm: Some(self.shm_cache),
            single_pixel: None,
            panels: Some(self.panel_host),
            external_views: &[],
            backdrop_blur: None,
            ssd_atlas: Some(self.ssd_builder.atlas_mut()),
        };
        self.compositor
            .encode_pass(
                ctx_ref,
                &mut encoder,
                self.target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                frame,
                &mut resources,
                SceneLoadOp::Clear,
            )
            .expect("SceneCompositor::encode_pass");
        let guards = self.compositor.take_pending_submit_guards();
        let cmd = encoder.finish();
        let enc_ns = t_enc.elapsed().as_nanos() as f64;

        let t_sub = Instant::now();
        ctx_ref.queue().submit(std::iter::once(cmd));
        for guard in guards {
            guard.settle_submitted();
        }
        let sub_ns = t_sub.elapsed().as_nanos() as f64;
        (enc_ns, sub_ns)
    }
}
