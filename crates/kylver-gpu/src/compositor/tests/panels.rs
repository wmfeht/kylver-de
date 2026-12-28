// SPDX-License-Identifier: MIT

use super::*;
use crate::wgpu;

#[derive(Clone)]
struct TestPanelModel {
    label: &'static str,
}

fn test_panel_view(state: &TestPanelModel, _: &mut Cx<TestPanelModel>) -> El {
    col()
        .w_full()
        .h_full()
        .fill(Color {
            r: 0.06,
            g: 0.08,
            b: 0.12,
            a: 1.0,
        })
        .child(el().w_full().h(20.0).fill(Color {
            r: 0.10,
            g: 0.55,
            b: 0.95,
            a: 1.0,
        }))
        .child(
            el().w_full().h(40.0).child(
                text(state.label)
                    .font(TextStyle::new(22.0, 600.0))
                    .color(Color::WHITE),
            ),
        )
}

fn write_panel_to_ring<S: 'static>(
    rt: &mut Runtime<S>,
    writer: &ShmRingWriter,
    slot_idx: usize,
    frame_seq: u32,
) -> FrameCommitMeta {
    let instance_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let instance_count = writer
        .write_slot_instances(slot_idx, instance_bytes)
        .expect("write instances");
    let atlas_height = u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize))
        .expect("atlas height fits u32");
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
        slot_idx: u32::try_from(slot_idx).expect("slot fits u32"),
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

fn setup_panel(
    panel_id: PanelId,
    (panel_w, panel_h): (u32, u32),
) -> (Runtime<TestPanelModel>, ShmRingWriter, MemfdPanelHost) {
    // CPU-only Rune runtime (`FontSmoothing::Off`, 0 GPU memory).
    let mut rt = Runtime::new(
        TestPanelModel {
            label: "KYLVER STAGE B",
        },
        test_panel_view,
        (panel_w as f32, panel_h as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);

    let layout = RingLayout::new(4096, ATLAS_SIZE, ATLAS_SIZE).expect("valid ring layout");
    let writer = ShmRingWriter::create("kylver-internal-tex-e2e", layout).expect("writer");
    let reader = ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
        .expect("reader");

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    assert_eq!(panel_host.target_mode(), PanelTargetMode::InternalTexture);

    panel_host
        .register_panel(panel_id, "top-bar", panel_w, panel_h)
        .expect("register panel");
    panel_host
        .attach_ring(panel_id, reader)
        .expect("attach ring");
    assert!(
        panel_host
            .panel(panel_id)
            .expect("panel")
            .is_internal_texture()
    );
    assert!(
        panel_host
            .panel(panel_id)
            .expect("panel")
            .texture_view()
            .is_some()
    );

    (rt, writer, panel_host)
}

#[test]
fn internal_texture_panel_host_composites_in_single_encoder_and_reuses_bind_groups() {
    let panel_w = 240_u32;
    let panel_h = 64_u32;
    let out_w = 300_u32;
    let out_h = 120_u32;

    let panel_id = PanelId(11);

    let (mut rt, writer, mut panel_host) = setup_panel(panel_id, (panel_w, panel_h));
    let mut compositor = SceneCompositor::new(panel_host.context()).expect("init SceneCompositor");

    let target = render_target(
        panel_host.context(),
        "kylver-single-encoder-output",
        (out_w, out_h),
        wgpu::TextureFormat::Rgba8Unorm,
    );
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let commit_1 = write_panel_to_ring(&mut rt, &writer, 0, 1);
    panel_host
        .queue_commit(panel_id, commit_1)
        .expect("queue commit 1");

    let encoder = encode_dirty_panel(&mut panel_host);
    let panel_pose = WindowPose {
        rect: Rect::new(20.0, 24.0, panel_w as f32, panel_h as f32),
        ..WindowPose::default()
    };
    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ShellPanel(panel_id),
        quad: SceneQuad::new(panel_pose),
    }];
    let frame = unscaled((out_w, out_h), [0.0, 0.0, 0.0, 1.0], &items);

    let mut scene = PanelScene {
        compositor: &mut compositor,
        target_view: &target_view,
        frame,
    };
    scene.composite(&panel_host, encoder, "encode scene pass 1");
    for guard in panel_host.take_pending_submit_guards() {
        guard.settle_submitted();
    }
    scene.check_first_frame(&panel_host, panel_id);
    let rgba_1 = readback_texture_rgba(panel_host.context(), &target, out_w, out_h)
        .expect("readback frame 1");

    check_panel_pixels(&rgba_1, out_w, panel_w);
    panel_host
        .queue_commit(panel_id, commit_1)
        .expect("queue duplicate commit");

    let encoder_2 = encode_unchanged_panel(&mut panel_host, panel_id);
    scene.composite(&panel_host, encoder_2, "encode scene pass 2");
    assert_eq!(
        compositor.stats().bind_groups_created_last_frame,
        0,
        "steady-state frame must create zero new bind groups"
    );
    assert_eq!(
        compositor.stats().uniform_slab_grows_last_frame,
        0,
        "steady-state frame must not reallocate uniform slab"
    );

    let rgba_2 = readback_texture_rgba(panel_host.context(), &target, out_w, out_h)
        .expect("readback frame 2");
    assert_eq!(
        rgba_1, rgba_2,
        "cached panel texture must composite identically on steady-state frame 2"
    );
}

fn encode_dirty_panel(panel_host: &mut MemfdPanelHost) -> wgpu::CommandEncoder {
    let mut encoder =
        panel_host
            .context()
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-single-submit-frame-1"),
            });
    let encoded_count = panel_host
        .encode_dirty_panels(&mut encoder)
        .expect("encode dirty panels");
    assert_eq!(encoded_count, 1, "frame 1 must rasterize dirty panel");

    encoder
}

fn encode_unchanged_panel(
    panel_host: &mut MemfdPanelHost,
    panel_id: PanelId,
) -> wgpu::CommandEncoder {
    let mut encoder_2 =
        panel_host
            .context()
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-single-submit-frame-2"),
            });
    let encoded_count_2 = panel_host
        .encode_dirty_panels(&mut encoder_2)
        .expect("encode unchanged panel");
    assert_eq!(
        encoded_count_2, 0,
        "unchanged frame_seq must skip all panel GPU work"
    );
    assert_eq!(panel_host.panel(panel_id).expect("panel").render_count(), 1);

    encoder_2
}

struct PanelScene<'a> {
    compositor: &'a mut SceneCompositor,
    target_view: &'a wgpu::TextureView,
    frame: SceneFrame<'a>,
}

impl PanelScene<'_> {
    fn composite(
        &mut self,
        panel_host: &MemfdPanelHost,
        mut encoder: wgpu::CommandEncoder,
        label: &str,
    ) {
        let mut resources = SceneResources {
            panels: Some(panel_host),
            ..SceneResources::default()
        };
        self.compositor
            .encode_scene_pass(
                panel_host.context(),
                &mut encoder,
                self.target_view,
                wgpu::TextureFormat::Rgba8Unorm,
                &self.frame,
                &mut resources,
            )
            .expect(label);
        let _sub = panel_host.context().queue().submit([encoder.finish()]);
    }

    fn check_first_frame(&self, panel_host: &MemfdPanelHost, panel_id: PanelId) {
        assert_eq!(self.compositor.stats().draws_last_frame, 1);
        assert_eq!(self.compositor.stats().bind_groups_created_last_frame, 1);
        assert_eq!(self.compositor.stats().uniform_slab_grows_last_frame, 0);
        assert_eq!(panel_host.panel(panel_id).expect("panel").render_count(), 1);
    }
}

fn check_panel_pixels(rgba_1: &[u8], out_w: u32, panel_w: u32) {
    // Top blue banner of the panel at screen (30, 30) (panel local (10, 6))
    let banner_px = pixel_at(rgba_1, out_w, 30, 30);
    assert!(
        banner_px[2] > 180 && banner_px[3] == 255,
        "expected bright blue panel banner composited at (30, 30), got {banner_px:?}"
    );
    // White text glyphs inside panel band y = 44..84 (panel local y = 20..60)
    let bright_glyph_pixels = count_white_glyph_pixels(rgba_1, out_w, 20..(20 + panel_w), 44..84);
    assert!(
        bright_glyph_pixels > 40,
        "expected visible white Rune text glyphs composited onto scene, got {bright_glyph_pixels}"
    );
    // Outside panel stays opaque black clear color
    assert_eq!(pixel_at(rgba_1, out_w, 5, 5), [0, 0, 0, 255]);
}

#[test]
fn internal_texture_ingest_commit_into_encoder_and_gpu_reset_preserve_mode() {
    let mut rt = Runtime::new(
        TestPanelModel { label: "DIRECT" },
        test_panel_view,
        (120.0, 48.0),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);

    let layout = RingLayout::new(2048, ATLAS_SIZE, ATLAS_SIZE).expect("layout");
    let writer = ShmRingWriter::create("kylver-direct-ingest", layout).expect("writer");
    let reader = ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
        .expect("reader");

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = MemfdPanelHost::new_internal_texture(ctx);
    let panel_id = PanelId(77);
    host.register_panel(panel_id, "direct-panel", 120, 48)
        .expect("register");
    host.attach_ring(panel_id, reader).expect("attach");
    let gen_before = host.panel(panel_id).expect("panel").target_generation();

    let commit = write_panel_to_ring(&mut rt, &writer, 0, 1);
    let mut enc = host
        .context()
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("direct-ingest-enc"),
        });
    assert!(
        host.ingest_commit_into_encoder(panel_id, &commit, &mut enc)
            .expect("first direct ingest must encode")
    );
    assert!(
        !host
            .ingest_commit_into_encoder(panel_id, &commit, &mut enc)
            .expect("duplicate frame_seq must skip")
    );
    let _sub = host.context().queue().submit([enc.finish()]);

    // GPU reset must preserve PanelTargetMode::InternalTexture and advance target_generation.
    host.context().mark_lost();
    host.handle_gpu_reset().expect("gpu reset");
    assert_eq!(host.target_mode(), PanelTargetMode::InternalTexture);
    let panel_after = host.panel(panel_id).expect("panel after reset");

    assert_panel_recreated(panel_after, gen_before);
}

fn assert_panel_recreated(panel_after: &crate::MemfdPanelSurface, gen_before: u64) {
    assert!(panel_after.is_internal_texture());
    assert!(panel_after.texture_view().is_some());
    assert_eq!(panel_after.texture_format(), rune::render::OFFSCREEN_FORMAT);
    assert!(panel_after.target_generation() > gen_before);
}

fn queue_superseding_commit(
    (panel_w, panel_h): (u32, u32),
) -> (
    Runtime<TestPanelModel>,
    ShmRingWriter,
    MemfdPanelHost,
    PanelId,
) {
    let mut rt = Runtime::new(
        TestPanelModel {
            label: "COALESCED GLYPHS",
        },
        test_panel_view,
        (panel_w as f32, panel_h as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);

    let layout = RingLayout::new(4096, ATLAS_SIZE, ATLAS_SIZE).expect("ring layout");
    let writer = ShmRingWriter::create("kylver-coalesced-atlas", layout).expect("writer");
    let reader = ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
        .expect("reader");

    // Commit 1 (slot 0): carries newly rasterized dirty R8 glyph rows.
    let commit_1 = write_panel_to_ring(&mut rt, &writer, 0, 1);
    assert!(
        commit_1.atlas_dirty_y_end > commit_1.atlas_dirty_y_start,
        "commit_1 must carry dirty atlas rows"
    );

    // Commit 2 (slot 1): references the exact same glyphs with 0..0 dirty rows!
    let _ = rt.frame(0.016);
    let commit_2 = write_panel_to_ring(&mut rt, &writer, 1, 2);
    assert_eq!(
        (commit_2.atlas_dirty_y_start, commit_2.atlas_dirty_y_end),
        (0, 0),
        "commit_2 must have zero new dirty atlas rows"
    );

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let panel_id = PanelId(55);
    panel_host
        .register_panel(panel_id, "coalesced-panel", panel_w, panel_h)
        .expect("register");
    panel_host
        .attach_ring(panel_id, reader)
        .expect("attach ring");

    // Queue commit_1 and immediately supersede it with commit_2 BEFORE encode_dirty_panels.
    panel_host
        .queue_commit(panel_id, commit_1)
        .expect("queue commit 1");
    panel_host
        .queue_commit(panel_id, commit_2)
        .expect("queue commit 2 superseding commit 1");

    (rt, writer, panel_host, panel_id)
}

#[test]
fn coalesced_queue_commit_preserves_superseded_dirty_atlas_rows() {
    let panel_w = 220_u32;
    let panel_h = 64_u32;

    let (_rt, _writer, mut panel_host, panel_id) = queue_superseding_commit((panel_w, panel_h));
    let mut compositor = SceneCompositor::new(panel_host.context()).expect("init SceneCompositor");
    let target = render_target(
        panel_host.context(),
        "kylver-coalesced-out",
        (panel_w, panel_h),
        wgpu::TextureFormat::Rgba8Unorm,
    );
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let mut encoder =
        panel_host
            .context()
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-coalesced-enc"),
            });
    let encoded = panel_host
        .encode_dirty_panels(&mut encoder)
        .expect("encode coalesced commit");
    assert_eq!(
        encoded, 1,
        "coalesced commits must execute 1 GPU panel pass"
    );

    let items = [SceneItem::TexturedQuad {
        texture: SceneTextureKey::ShellPanel(panel_id),
        quad: SceneQuad::new(WindowPose {
            rect: Rect::new(0.0, 0.0, panel_w as f32, panel_h as f32),
            ..WindowPose::default()
        }),
    }];
    let frame = unscaled((panel_w, panel_h), [0.0, 0.0, 0.0, 1.0], &items);

    PanelScene {
        compositor: &mut compositor,
        target_view: &target_view,
        frame,
    }
    .composite(&panel_host, encoder, "encode scene pass");
    for guard in panel_host.take_pending_submit_guards() {
        guard.settle_submitted();
    }
    let rgba = readback_texture_rgba(panel_host.context(), &target, panel_w, panel_h)
        .expect("readback coalesced panel");
    let lit = count_white_glyph_pixels(&rgba, panel_w, 0..panel_w, 20..panel_h);
    assert!(
        lit > 40,
        "glyphs rasterized in superseded commit_1 must survive coalescing into commit_2, got {lit}"
    );
}
