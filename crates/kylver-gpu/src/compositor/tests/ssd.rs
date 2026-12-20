// SPDX-License-Identifier: MIT

use super::*;
use rune::render::Instance;

#[derive(Clone)]
struct SsdBannerModel {
    label: &'static str,
    banner: Color,
}

fn ssd_banner_view(state: &SsdBannerModel, _: &mut Cx<SsdBannerModel>) -> El {
    col()
        .w_full()
        .h_full()
        .fill(Color {
            r: 0.05,
            g: 0.06,
            b: 0.08,
            a: 1.0,
        })
        .child(el().w_full().h(20.0).fill(state.banner))
        .child(
            el().w_full().h(36.0).child(
                text(state.label)
                    .font(TextStyle::new(22.0, 600.0))
                    .color(Color::WHITE),
            ),
        )
}

fn windows<'a>(a: &'a [Instance], b: &'a [Instance]) -> [SceneItem<'a>; 2] {
    [
        SceneItem::SsdOverlay(SsdDrawItem {
            window_id: WindowId(1),
            pose: WindowPose {
                rect: Rect::new(10.0, 10.0, 140.0, 56.0),
                ..WindowPose::default()
            },
            instances: a,
            content_revision: None,
            color_uniforms: None,
        }),
        SceneItem::SsdOverlay(SsdDrawItem {
            window_id: WindowId(2),
            pose: WindowPose {
                rect: Rect::new(160.0, 10.0, 110.0, 56.0),
                ..WindowPose::default()
            },
            instances: b,
            content_revision: None,
            color_uniforms: None,
        }),
    ]
}

struct BannerScene {
    ctx: VulkanHostContext,
    compositor: SceneCompositor,
    rt: Runtime<SsdBannerModel>,
}

impl BannerScene {
    fn render(&mut self, items: &[SceneItem<'_>], label: &str) -> Vec<u8> {
        let frame = SceneFrame {
            output_width: 280,
            output_height: 80,
            clear_color: [0.0, 0.0, 0.0, 1.0],
            items,
            ..SceneFrame::default()
        };

        let mut resources = SceneResources {
            ssd_atlas: Some(&mut self.rt.text.atlas),
            ..SceneResources::default()
        };
        self.compositor
            .render_offscreen_rgba(&self.ctx, &frame, &mut resources)
            .expect(label)
    }

    fn check_initial_frames(&mut self, items: &[SceneItem<'_>]) {
        // Frame 1: both distinct SSD overlays rasterize in ONE CommandEncoder with zero
        // cross-contamination of colors, viewports, or text glyphs.
        let rgba_1 = self.render(items, "render multi-window SSD frame 1");
        assert_eq!(self.compositor.stats().ssd_renders_last_frame, 2);
        assert_eq!(self.compositor.stats().bind_groups_created_last_frame, 2);

        assert_banners(&rgba_1);
        // Frame 2: unchanged SSD instances -> 0 Rune SSD passes and 0 bind-group allocations.
        let rgba_2 = self.render(items, "render cached SSD frame 2");
        assert_eq!(self.compositor.stats().ssd_renders_last_frame, 0);
        assert_eq!(self.compositor.stats().bind_groups_created_last_frame, 0);
        assert_eq!(rgba_1, rgba_2);
    }

    fn quartz(&mut self, banner: Color, width: f32, time: f64) -> Vec<Instance> {
        let rt = &mut self.rt;
        let _ = rt.update_if(|s, tx| {
            s.label = "QUARTZ";
            s.banner = banner;
            tx.settle();
            true
        });
        rt.set_viewport((width, 56.0), 1.0);
        let _ = rt.frame(time);

        rt.instances.clone()
    }

    fn check_recovery(&mut self, items: &[SceneItem<'_>], rgba_4: Vec<u8>) {
        // Simulate GPU_LOST and recover cleanly with ZERO manual `atlas.dirty` workaround!
        assert_eq!(
            self.rt.text.atlas.dirty, None,
            "atlas.dirty must be None before GPU_LOST recovery test"
        );
        self.ctx.mark_lost();
        assert!(self.ctx.gpu_lost());
        self.ctx.recreate().expect("recreate VulkanHostContext");
        self.compositor
            .reset_for_gpu_lost(&self.ctx)
            .expect("reset SceneCompositor after GPU_LOST");

        let rgba_5 = self.render(
            items,
            "render after GPU_LOST recovery with atlas.dirty == None",
        );
        assert_eq!(self.compositor.stats().ssd_renders_last_frame, 2);
        assert_eq!(
            rgba_4, rgba_5,
            "SSD surfaces (including all glyphs) must recover identically after GPU_LOST without manual atlas.dirty intervention"
        );
    }

    fn check_duplicate(&mut self, instances_a: &[Instance], instances_a_quartz: &[Instance]) {
        // Duplicate `WindowId` in the same CommandEncoder must only encode one Rune SSD pass.
        let dup_items = [
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(9),
                pose: WindowPose {
                    rect: Rect::new(10.0, 10.0, 140.0, 56.0),
                    ..WindowPose::default()
                },
                instances: instances_a,
                content_revision: None,
                color_uniforms: None,
            }),
            SceneItem::SsdOverlay(SsdDrawItem {
                window_id: WindowId(9),
                pose: WindowPose {
                    rect: Rect::new(10.0, 10.0, 140.0, 56.0),
                    ..WindowPose::default()
                },
                instances: instances_a_quartz,
                content_revision: None,
                color_uniforms: None,
            }),
        ];

        let _ = self.render(&dup_items, "render duplicate WindowId safely");
        assert_eq!(
            self.compositor.stats().ssd_renders_last_frame,
            1,
            "duplicate WindowId in one CommandEncoder must not overwrite its Renderer twice"
        );
    }
}

fn assert_banners(rgba_1: &[u8]) {
    // Window A banner at (25, 18) must be bright RED (no green bleed from Window B).
    let win_a_px = pixel_at(rgba_1, 280, 25, 18);
    assert!(
        win_a_px[0] > 200 && win_a_px[1] < 60 && win_a_px[2] < 60 && win_a_px[3] == 255,
        "window A SSD must have distinct bright red banner, got {win_a_px:?}"
    );
    // Window B banner at (175, 18) must be bright GREEN (no red bleed from Window A).
    let win_b_px = pixel_at(rgba_1, 280, 175, 18);
    assert!(
        win_b_px[1] > 190 && win_b_px[0] < 60 && win_b_px[2] < 80 && win_b_px[3] == 255,
        "window B SSD must have distinct bright green banner, got {win_b_px:?}"
    );
    // Both "ALPHA" (Window A) and "OMEGA" (Window B) glyphs must render cleanly.
    let glyphs_a = count_white_glyph_pixels(rgba_1, 280, 10..150, 30..66);
    let glyphs_b = count_white_glyph_pixels(rgba_1, 280, 160..270, 30..66);
    assert!(
        glyphs_a > 25,
        "expected visible 'ALPHA' glyphs in window A, got {glyphs_a}"
    );
    assert!(
        glyphs_b > 25,
        "expected visible 'OMEGA' glyphs in window B, got {glyphs_b}"
    );
}

fn initial_banners(
    red: Color,
    green: Color,
) -> (Runtime<SsdBannerModel>, Vec<Instance>, Vec<Instance>) {
    // Build two distinct CPU-only Rune SSD instance streams sharing ONE atlas:
    // Window A: 140x56, bright red banner + "ALPHA"
    // Window B: 110x56, bright green banner + "OMEGA"
    let mut rt = Runtime::new(
        SsdBannerModel {
            label: "ALPHA",
            banner: red,
        },
        ssd_banner_view,
        (140.0, 56.0),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    let instances_a = rt.instances.clone();

    let _ = rt.update_if(|s, tx| {
        s.label = "OMEGA";
        s.banner = green;
        tx.settle();
        true
    });
    rt.set_viewport((110.0, 56.0), 1.0);
    let _ = rt.frame(0.016);
    let instances_b = rt.instances.clone();

    (rt, instances_a, instances_b)
}

#[test]
fn ssd_overlays_render_multi_window_in_single_encoder_cache_and_recover_gpu_lost() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    let red = Color {
        r: 1.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    };
    let green = Color {
        r: 0.0,
        g: 1.0,
        b: 0.0,
        a: 1.0,
    };

    let (rt, instances_a, instances_b) = initial_banners(red, green);
    let mut scene = BannerScene {
        ctx,
        compositor,
        rt,
    };
    scene.check_initial_frames(&windows(&instances_a, &instances_b));
    // Frame 3 & 4: verify incremental atlas dirty fan-out across windows!
    // Rasterize brand-new glyphs "QUARTZ" while ONLY Window A changes on Frame 3;
    // then switch Window B to "QUARTZ" on Frame 4 when `atlas.dirty` is already `None`.
    let instances_a_quartz = scene.quartz(red, 140.0, 0.032);
    assert!(
        scene.rt.text.atlas.dirty.is_some(),
        "new glyphs 'QUARTZ' must mark shared CPU atlas dirty"
    );

    let _rgba_3 = scene.render(
        &windows(&instances_a_quartz, &instances_b),
        "render frame 3 (window A dirty)",
    );
    assert_eq!(scene.compositor.stats().ssd_renders_last_frame, 1);

    // Now build Window B using "QUARTZ" (already in CPU atlas -> atlas.dirty == None!).
    let instances_b_quartz = scene.quartz(green, 110.0, 0.048);
    assert_eq!(
        scene.rt.text.atlas.dirty, None,
        "reusing already-rasterized 'QUARTZ' glyphs leaves atlas.dirty == None"
    );

    let items_frame4 = windows(&instances_a_quartz, &instances_b_quartz);
    let rgba_4 = scene.render(
        &items_frame4,
        "render frame 4 (window B picks up fanned-out QUARTZ glyphs)",
    );
    assert_eq!(scene.compositor.stats().ssd_renders_last_frame, 1);
    let glyphs_b_quartz = count_white_glyph_pixels(&rgba_4, 280, 160..270, 30..66);
    assert!(
        glyphs_b_quartz > 25,
        "window B must render fanned-out 'QUARTZ' glyphs even when atlas.dirty == None, got {glyphs_b_quartz}"
    );

    scene.check_recovery(&items_frame4, rgba_4);
    scene.check_duplicate(&instances_a, &instances_a_quartz);
}

#[derive(Clone)]
struct RevSsd {
    color: rune::Color,
}

fn rev_ssd_view(state: &RevSsd, _: &mut rune::Cx<RevSsd>) -> rune::El {
    rune::el().w_full().h_full().fill(state.color)
}

fn revision_streams() -> (Runtime<RevSsd>, Vec<Instance>, Vec<Instance>) {
    let red = rune::Color {
        r: 0.92,
        g: 0.02,
        b: 0.02,
        a: 1.0,
    };
    let blue = rune::Color {
        r: 0.02,
        g: 0.02,
        b: 0.94,
        a: 1.0,
    };
    let mut rt = rune::Runtime::new(
        RevSsd { color: red },
        rev_ssd_view,
        (80.0, 40.0),
        rune::Env::new(true, 1.0),
    );
    rt.set_font_smoothing(rune::FontSmoothing::Off);
    rt.set_transparent(true);
    let _ = rt.frame(0.0);
    let inst_red = rt.instances.clone();

    let _ = rt.update_if(|s, tx| {
        s.color = blue;
        tx.settle();
        true
    });
    let _ = rt.frame(0.016);
    let inst_blue = rt.instances.clone();

    (rt, inst_red, inst_blue)
}

fn revision(instances: &[Instance], revision: u64, (width, height): (f32, f32)) -> SceneItem<'_> {
    SceneItem::SsdOverlay(SsdDrawItem {
        window_id: WindowId(77),
        pose: WindowPose {
            rect: Rect::new(4.0, 4.0, width, height),
            ..WindowPose::default()
        },
        instances,
        content_revision: Some(revision),
        color_uniforms: None,
    })
}

#[test]
fn ssd_content_revision_skips_rerender_and_rebuilds_on_bump_or_resize() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut compositor = SceneCompositor::new(&ctx).expect("init SceneCompositor");

    let (mut rt, inst_red, inst_blue) = revision_streams();
    // Frame 1: initial render at revision 1 -> renders red.
    let items_1 = [revision(&inst_red, 1, (80.0, 40.0))];
    let frame_1 = unscaled((96, 64), [0.0, 0.0, 0.0, 1.0], &items_1);
    let mut res = SceneResources {
        ssd_atlas: Some(&mut rt.text.atlas),
        ..SceneResources::default()
    };
    let rgba_1 = compositor
        .render_offscreen_rgba(&ctx, &frame_1, &mut res)
        .expect("frame 1");
    assert_eq!(compositor.stats().ssd_renders_last_frame, 1);
    let px_1 = pixel_at(&rgba_1, 96, 20, 20);
    assert!(px_1[0] > 200 && px_1[2] < 60, "expected red, got {px_1:?}");

    // Frame 2: same revision 1 -> skips SSD re-render even without memcmp.
    let mut res_2 = SceneResources {
        ssd_atlas: Some(&mut rt.text.atlas),
        ..SceneResources::default()
    };
    let _ = compositor
        .render_offscreen_rgba(&ctx, &frame_1, &mut res_2)
        .expect("frame 2");
    assert_eq!(compositor.stats().ssd_renders_last_frame, 0);

    // Frame 3: bump revision to 2 with blue instances -> re-renders blue.
    let items_3 = [revision(&inst_blue, 2, (80.0, 40.0))];
    let frame_3 = SceneFrame {
        items: &items_3,
        ..frame_1
    };
    let mut res_3 = SceneResources {
        ssd_atlas: Some(&mut rt.text.atlas),
        ..SceneResources::default()
    };
    let rgba_3 = compositor
        .render_offscreen_rgba(&ctx, &frame_3, &mut res_3)
        .expect("frame 3");
    assert_eq!(compositor.stats().ssd_renders_last_frame, 1);
    let px_3 = pixel_at(&rgba_3, 96, 20, 20);
    assert!(px_3[2] > 200 && px_3[0] < 60, "expected blue, got {px_3:?}");

    // Frame 4: resize at same revision 2 -> forces rebuild cleanly.
    let items_4 = [revision(&inst_blue, 2, (88.0, 48.0))];
    let frame_4 = SceneFrame {
        items: &items_4,
        ..frame_1
    };
    let mut res_4 = SceneResources {
        ssd_atlas: Some(&mut rt.text.atlas),
        ..SceneResources::default()
    };
    let _ = compositor
        .render_offscreen_rgba(&ctx, &frame_4, &mut res_4)
        .expect("frame 4 resize");
    assert_eq!(compositor.stats().ssd_renders_last_frame, 1);
}
