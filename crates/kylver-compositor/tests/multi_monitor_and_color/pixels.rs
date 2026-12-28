// SPDX-License-Identifier: MIT

use super::*;
use kylver_gpu::wgpu;

#[derive(Clone)]
pub(super) struct FrostedPanelModel {
    bg: Color,
    label: &'static str,
}

fn frosted_panel_view(model: &FrostedPanelModel, _: &mut Cx<FrostedPanelModel>) -> El {
    col().w_full().h_full().fill(model.bg).child(
        el().w_full().h(24.0).child(
            text(model.label)
                .font(TextStyle::new(14.0, 700.0))
                .color(Color::WHITE),
        ),
    )
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y as usize) * (width as usize) + (x as usize)) * 4;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

const PHYSICAL_SIZE: (u32, u32) = (960, 720);
pub(super) fn configure_portrait(state: &mut KylverState) -> OutputId {
    let (phys_w, phys_h) = PHYSICAL_SIZE;
    let mut rotated_out = OutputSummary {
        name: "DP-1".to_owned(),
        width: phys_w,
        height: phys_h,
        refresh_mhz: 60_000,
        scale_120: 180, // 1.5x
        focused: true,
        transform: 1, // 90 deg CCW
        enabled: true,
        active_workspace: 1,
        ..OutputSummary::default()
    };
    rotated_out.available_modes.push(OutputModeSummary {
        width: phys_w,
        height: phys_h,
        refresh_mhz: 60_000,
    });
    state.configure_primary_output(rotated_out);
    state.primary_output().expect("primary output").id
}
pub(super) struct PortraitWindow {
    surface: WlSurface,
    qh: QueueHandle<FractionalAppClient>,
    _xdg: XdgSurface,
    _toplevel: XdgToplevel,
}
pub(super) fn create_windows(
    app: &Session<FractionalAppClient>,
) -> (PortraitWindow, PortraitWindow, WlShm) {
    let comp = app.data.compositor.as_ref().expect("wl_compositor").clone();
    let shm = app.data.shm.as_ref().expect("wl_shm").clone();
    let wm_base = app.data.wm_base.as_ref().expect("xdg_wm_base").clone();

    let create = || {
        let surface = comp.create_surface(&app.qh, ());
        let xdg = wm_base.get_xdg_surface(&surface, &app.qh, ());
        let toplevel = xdg.get_toplevel(&app.qh, ());
        surface.commit();
        PortraitWindow {
            qh: app.qh.clone(),
            surface,
            _xdg: xdg,
            _toplevel: toplevel,
        }
    };
    (create(), create(), shm)
}
impl PortraitWindow {
    pub(super) fn attach(
        &self,
        shm: &WlShm,
        (width, height): (i32, i32),
        bgra: [u8; 4],
    ) -> (WlShmPool, WlBuffer, File) {
        let backing = create_solid_shm_buffer(shm, &self.qh, (width, height), bgra);
        self.surface.attach(Some(&backing.1), 0, 0);
        self.surface.damage_buffer(0, 0, width, height);
        self.surface.commit();
        backing
    }
}
pub(super) fn place_windows(state: &mut KylverState) {
    let mut win_ids: Vec<_> = state.windows.keys().copied().collect();
    win_ids.sort_by_key(|id| id.0);
    assert_eq!(win_ids.len(), 2, "both test windows must be mapped");
    let top_id = win_ids[0];
    let bot_id = win_ids[1];

    float_window(state, top_id, Rect::new(20.0, 20.0, 440.0, 260.0));
    float_window(state, bot_id, Rect::new(20.0, 300.0, 440.0, 300.0));
    settle_layout(state);
}
pub(super) fn mount_panel(
    shell: &Session<MultiOutputShellClient>,
) -> (WlSurface, KylverShellPanelV1, ShmRingWriter, OwnedFd) {
    let panel_surf = shell
        .data
        .compositor
        .as_ref()
        .expect("shell wl_compositor")
        .create_surface(&shell.qh, ());
    let panel_proxy = shell
        .data
        .manager
        .as_ref()
        .expect("shell manager")
        .create_panel(
            &panel_surf,
            None,
            PanelRole::Panel,
            PanelLayer::Top,
            "frosted-test-panel".to_owned(),
            &shell.qh,
            "frosted-test-panel".to_owned(),
        );
    let ring_layout = RingLayout::new(1024, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer =
        ShmRingWriter::create("frosted-test-panel", ring_layout).expect("create ShmRingWriter");
    let ring_fd = writer.try_clone_fd().expect("clone ring fd");
    panel_proxy.attach_ring(
        ring_fd.as_fd(),
        u32::try_from(writer.byte_size()).expect("ring byte_size fits u32"),
    );
    panel_proxy.set_geometry(120, 240, 240, 120);
    panel_proxy.set_exclusive_zone(Edge::None, 0);
    panel_proxy.set_visible(1);

    (panel_surf, panel_proxy, writer, ring_fd)
}
pub(super) fn commit_frosted_frame(
    writer: &ShmRingWriter,
    panel_proxy: &KylverShellPanelV1,
) -> Runtime<FrostedPanelModel> {
    let mut panel_rt = Runtime::new(
        FrostedPanelModel {
            bg: Color::p3a(1.0, 1.0, 1.0, 0.35),
            label: "Frost",
        },
        frosted_panel_view,
        (240.0, 120.0),
        Env::new(true, 1.5),
    );
    panel_rt.set_font_smoothing(FontSmoothing::Off);
    panel_rt.set_transparent(true);
    let _ = panel_rt.frame(0.0);
    let inst_bytes: &[u8] = bytemuck::cast_slice(panel_rt.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write instances");
    let atlas_w = rune::text::ATLAS_SIZE;
    let atlas_h =
        u32::try_from(panel_rt.text.atlas.data.len() / (atlas_w as usize)).expect("atlas_h");
    writer
        .write_slot_atlas_rows(
            0,
            0,
            atlas_h,
            &panel_rt.text.atlas.data[..(atlas_h as usize * atlas_w as usize)],
        )
        .expect("write atlas");
    let glass = PanelGlassSpec {
        blur_px: 12,
        opacity_u8: 90,
    };
    panel_proxy.commit_frame(
        0,
        1,
        inst_count,
        0,
        atlas_h,
        atlas_w,
        atlas_h,
        glass.blur_px,
        u32::from(glass.opacity_u8),
        0,
    );

    panel_rt
}
pub(super) struct OffscreenScene {
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    scene: StageBSceneHost,
    host: MemfdPanelHost,
}
impl OffscreenScene {
    pub(super) fn new(vulkan_ctx: VulkanHostContext, state: &mut KylverState) -> Self {
        let (phys_w, phys_h) = PHYSICAL_SIZE;
        let panel_host = MemfdPanelHost::new_internal_texture(vulkan_ctx);
        let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        let _ = scene.sync_window_decorations(
            panel_host.context(),
            panel_host.context_generation(),
            state,
        );

        let target_tex = panel_host
            .context()
            .device()
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("wp03-8-rotated-scaled-ctm-target"),
                size: wgpu::Extent3d {
                    width: phys_w,
                    height: phys_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
        let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

        Self {
            view: target_view,
            texture: target_tex,
            scene,
            host: panel_host,
        }
    }
    pub(super) fn render(
        &mut self,
        state: &mut KylverState,
        spec: OutputRenderTargetSpec,
        context: &str,
    ) -> kylver_compositor::backend::scene::StageBFrameReport {
        self.scene
            .render_output_frame_into_view(
                state,
                &mut self.host,
                &self.view,
                Some(&self.texture),
                wgpu::TextureFormat::Rgba8Unorm,
                spec,
                StageBRenderOptions {
                    include_cursor: false,
                    exclude_capture_ui: false,
                    only_window: None,
                    target_source_key: None,
                },
            )
            .expect(context)
    }
    pub(super) fn readback(&self, context: &str) -> Vec<u8> {
        let (width, height) = PHYSICAL_SIZE;
        readback_texture_rgba(self.host.context(), &self.texture, width, height).expect(context)
    }
}
pub(super) fn neutral_target(state: &KylverState, output_id: OutputId) -> OutputRenderTargetSpec {
    let logical_rect = state.primary_output().expect("primary output").logical_rect;
    assert_eq!(logical_rect, Rect::new(0.0, 0.0, 480.0, 640.0));

    // Pass A: Neutral (no CTM) at Rotate90 + 1.5x scale.
    OutputRenderTargetSpec {
        output_id,
        logical_rect,
        physical_size: PHYSICAL_SIZE,
        scale: 1.5,
        transform: OutputTransform::Rotate90,
        mirror_source: None,
        color_matrix: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    }
}
pub(super) fn assert_neutral_pixels(neutral_rgba: &[u8]) -> [u8; 4] {
    let phys_w = PHYSICAL_SIZE.0;
    // Sample interior of top window at logical (100, 120):
    // CCW Rotate90 @ 1.5x -> px = 120 * 1.5 = 180, py = 720 - 100 * 1.5 = 570.
    let top_neutral = pixel_at(neutral_rgba, phys_w, 180, 570);
    assert!(
        top_neutral[2] > top_neutral[0] + 30 && top_neutral[2] > 235,
        "logical top window (cool blue-white) must land at rotated physical (180, 570), got {top_neutral:?}"
    );

    // Sample interior of bottom window at logical (100, 500):
    // CCW Rotate90 @ 1.5x -> px = 500 * 1.5 = 750, py = 720 - 100 * 1.5 = 570.
    let bot_neutral = pixel_at(neutral_rgba, phys_w, 750, 570);
    assert!(
        bot_neutral[1] > 190 && bot_neutral[0] < 80,
        "logical bottom window (bright emerald) must land at rotated physical (750, 570), got {bot_neutral:?}"
    );

    // Sample frosted-glass panel over the gap/boundary at logical (240, 290):
    // CCW Rotate90 @ 1.5x -> px = 290 * 1.5 = 435, py = 720 - 240 * 1.5 = 360.
    // Must be visibly composited (brighter than dark background, alpha=255).
    let panel_neutral = pixel_at(neutral_rgba, phys_w, 435, 360);
    assert_eq!(panel_neutral[3], 255);
    assert!(
        panel_neutral[0] > 40 || panel_neutral[1] > 40 || panel_neutral[2] > 40,
        "frosted panel at rotated physical (435, 360) must render blurred translucent backdrop, got {panel_neutral:?}"
    );

    top_neutral
}
pub(super) fn assert_warm_pixels(warm_rgba: &[u8], top_neutral: [u8; 4]) {
    let phys_w = PHYSICAL_SIZE.0;
    let top_warm = pixel_at(warm_rgba, phys_w, 180, 570);
    assert!(
        top_warm[0] >= top_neutral[0].saturating_sub(5),
        "3400K warm CTM must preserve red channel on top window: neutral={top_neutral:?}, warm={top_warm:?}"
    );
    assert!(
        top_warm[2] + 60 < top_neutral[2],
        "3400K warm CTM must strongly attenuate blue channel on top window: neutral={top_neutral:?}, warm={top_warm:?}"
    );
    assert!(
        top_warm[0] > top_warm[2],
        "cool blue-white window must become warm (R > B) under 3400K shader CTM: warm={top_warm:?}"
    );
}
