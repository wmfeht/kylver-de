// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{
    io::{Seek as _, Write as _},
    os::fd::AsFd as _,
    path::Path,
};

use kylver_tokens::ThemeStore;
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::wl_shm::Format as ShmFormat;

use super::*;

pub(super) fn render_no_cursor_frame(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target: (&wgpu::Texture, &wgpu::TextureView, (u32, u32)),
    target_source_key: Option<(u64, u64)>,
) -> (StageBFrameReport, Vec<u8>) {
    let (host, state, panel_host) = hosts;
    let (tex, view, dims) = target;
    let report = host
        .render_frame_into_view(
            state,
            panel_host,
            view,
            Some(tex),
            wgpu::TextureFormat::Rgba8Unorm,
            dims,
            StageBRenderOptions {
                include_cursor: false,
                target_source_key,
                ..StageBRenderOptions::display()
            },
        )
        .expect("render backdrop frame");
    let rgba = readback_texture_rgba(panel_host.context(), tex, dims.0, dims.1).expect("readback");
    (report, rgba)
}

fn setup_blur_key_isolation_state(
    display: &mut Display<KylverState>,
    dims: (u32, u32),
) -> (
    KylverState,
    SemanticTokens,
    Connection,
    EventQueue<MockShellClient>,
    MockShellClient,
    MountedMockPanel,
) {
    let mut red_tokens = SemanticTokens::dark_default();
    red_tokens.surface.base = Rgba::from_rgb8(242, 12, 12);
    red_tokens.transparency.frosted_glass = true;
    red_tokens.transparency.raised_opacity = 0.0;
    red_tokens.effects.shadow_blur = 0.0;

    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-blur-key-isolation-test".to_owned(),
        Size::new(dims.0 as i32, dims.1 as i32),
        true,
        None,
        None,
        None,
        ThemeStore::new(red_tokens.clone()),
    )
    .expect("init isolated KylverState");
    let (conn, queue, client) = connect_mock_shell(display, &mut state);
    let qh = queue.handle();
    let frosted = mount_mock_shell_panel(
        (display, &mut state),
        (&conn, &qh, &client),
        MockPanelSpec {
            panel_key: "clear-glass",
            layer: PanelLayer::Overlay,
            role: PanelRole::Panel,
            geom: (40, 40, 120, 80),
            bg: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
            label: "",
            glass: PanelGlassSpec {
                blur_px: 12,
                opacity_u8: 0,
            },
        },
    );
    (state, red_tokens, conn, queue, client, frosted)
}

#[test]
fn target_source_key_never_aliases_internal_intermediate_blur_target() {
    let _gpu = scene_gpu_guard();
    let dims = (200_u32, 160_u32);
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let (mut state, red_tokens, _conn, _queue, _client, _frosted) =
        setup_blur_key_isolation_state(&mut display, dims);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let (non_sample_tex, non_sample_view) = create_offscreen_target(
        panel_host.context(),
        dims.0,
        dims.1,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let (rep_1, rgba_1) = render_no_cursor_frame(
        (&mut scene_host, &mut state, &mut panel_host),
        (&non_sample_tex, &non_sample_view, dims),
        None,
    );
    assert!(rep_1.used_intermediate_blur_target && rep_1.blur_stats.blur_passes_executed >= 2);
    let px_1 = pixel_at(&rgba_1, dims.0, 100, 80);
    assert!(
        px_1[0] > 180 && px_1[2] < 60,
        "Frame 1 frosted panel over red must be red, got {px_1:?}"
    );

    let mut blue_tokens = red_tokens.clone();
    blue_tokens.surface.base = Rgba::from_rgb8(12, 12, 242);
    let _ = state.theme_store.replace(blue_tokens);
    let (sample_tex, sample_view) = create_offscreen_target(
        panel_host.context(),
        dims.0,
        dims.1,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
    );
    let (rep_2, rgba_2) = render_no_cursor_frame(
        (&mut scene_host, &mut state, &mut panel_host),
        (&sample_tex, &sample_view, dims),
        Some((1, 1)),
    );
    assert!(!rep_2.used_intermediate_blur_target);
    let px_2 = pixel_at(&rgba_2, dims.0, 100, 80);
    assert!(
        px_2[2] > 180 && px_2[0] < 60,
        "Frame 2 key=(1,1) must blur BLUE target, got {px_2:?}"
    );

    let mut green_tokens = red_tokens;
    green_tokens.surface.base = Rgba::from_rgb8(12, 242, 12);
    let _ = state.theme_store.replace(green_tokens);
    let (rep_3, rgba_3) = render_no_cursor_frame(
        (&mut scene_host, &mut state, &mut panel_host),
        (&sample_tex, &sample_view, dims),
        Some((u64::MAX, 1)),
    );
    assert!(!rep_3.used_intermediate_blur_target);
    let px_3 = pixel_at(&rgba_3, dims.0, 100, 80);
    assert!(
        px_3[1] > 180 && px_3[0] < 60 && px_3[2] < 60,
        "Frame 3 u64::MAX must blur GREEN target, got {px_3:?}"
    );
}

fn max_channel_diff(
    actual: &[u8],
    expected: &[u8],
    w: u32,
    h: u32,
) -> (u8, (u32, u32, [u8; 4], [u8; 4])) {
    let mut max_diff = 0_u8;
    let mut worst = (0_u32, 0_u32, [0_u8; 4], [0_u8; 4]);
    for y in 0..h {
        for x in 0..w {
            let a = pixel_at(actual, w, x, y);
            let b = pixel_at(expected, w, x, y);
            let d = (0..4).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0);
            if d > max_diff {
                max_diff = d;
                worst = (x, y, a, b);
            }
        }
    }
    (max_diff, worst)
}

fn assert_pixels_close(actual: &[u8], expected: &[u8], dims: (u32, u32), label: &str) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{label}: buffer length mismatch"
    );
    let (max_diff, worst) = max_channel_diff(actual, expected, dims.0, dims.1);
    assert!(
        max_diff <= 1,
        "{label}: pixel diverged by {max_diff} LSB at ({}, {}): actual={:?} vs fresh_uncached={:?}",
        worst.0,
        worst.1,
        worst.2,
        worst.3,
    );
}

fn force_window_csd_mode(state: &KylverState, win_id: WindowId) {
    let Some(ManagedWindow::Wayland(tl)) = state.windows.get(&win_id) else {
        return;
    };
    with_states(tl.wl_surface(), |states| {
        if let Some(mutex) = states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            && let Ok(mut data) = mutex.lock()
        {
            data.current.decoration_mode = Some(
                smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode::ClientSide,
            );
        }
    });
}

struct DisjointShmWindow {
    _w_srv: smithay::reexports::wayland_server::Client,
    w_conn: Connection,
    w_eq: EventQueue<BasicXdgShmClient>,
    w_client: BasicXdgShmClient,
    win_surf: WlSurface,
    _win_xdg: XdgSurface,
    _win_toplevel: XdgToplevel,
    _pool: ClientWlShmPool,
    buf: ClientWlBuffer,
    pool_file: std::fs::File,
    win_id: WindowId,
}

impl DisjointShmWindow {
    fn spawn(display: &mut Display<KylverState>, state: &mut KylverState) -> Self {
        let (s_sock, c_sock) = UnixStream::pair().expect("socketpair");
        let w_srv = display
            .handle()
            .insert_client(s_sock, Arc::new(ClientState::default()))
            .expect("insert wl_shm client");
        let w_conn = Connection::from_socket(c_sock).expect("client conn");
        let mut w_eq = w_conn.new_event_queue::<BasicXdgShmClient>();
        let w_qh = w_eq.handle();
        let mut w_client = BasicXdgShmClient::default();
        let _reg = w_conn.display().get_registry(&w_qh, ());
        pump_wayland_client((display, state), (&w_conn, &mut w_eq, &mut w_client), 4);

        let (win_w, win_h) = (140_i32, 70_i32);
        let bytes_len = (win_w * win_h * 4) as usize;
        let memfd = memfd_create(c"kylver-cache-win-shm", MemfdFlags::CLOEXEC).expect("memfd");
        let mut pool_file = std::fs::File::from(memfd);
        pool_file
            .write_all(&Self::argb_fill(20, 40, 230))
            .expect("write red");
        let pool = w_client.shm.as_ref().expect("shm").create_pool(
            pool_file.as_fd(),
            bytes_len as i32,
            &w_qh,
            (),
        );
        let buf = pool.create_buffer(0, win_w, win_h, win_w * 4, ShmFormat::Argb8888, &w_qh, ());

        let win_surf = w_client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&w_qh, ());
        let win_xdg = w_client
            .wm_base
            .as_ref()
            .expect("wm")
            .get_xdg_surface(&win_surf, &w_qh, ());
        let win_toplevel = win_xdg.get_toplevel(&w_qh, ());
        win_surf.commit();
        pump_wayland_client((display, state), (&w_conn, &mut w_eq, &mut w_client), 4);
        assert!(w_client.configured);
        win_surf.attach(Some(&buf), 0, 0);
        win_surf.damage_buffer(0, 0, win_w, win_h);
        win_surf.commit();
        pump_wayland_client((display, state), (&w_conn, &mut w_eq, &mut w_client), 4);

        let win_id = state.core.window_order()[0];
        force_window_csd_mode(state, win_id);
        state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(40.0, 130.0, 140.0, 70.0),
        });
        settle_springs(state, 180);

        Self {
            _w_srv: w_srv,
            w_conn,
            w_eq,
            w_client,
            win_surf,
            _win_xdg: win_xdg,
            _win_toplevel: win_toplevel,
            _pool: pool,
            buf,
            pool_file,
            win_id,
        }
    }

    fn argb_fill(b: u8, g: u8, r: u8) -> Vec<u8> {
        let mut v = Vec::with_capacity(140 * 70 * 4);
        for _ in 0..(140 * 70) {
            v.extend_from_slice(&[b, g, r, 255]);
        }
        v
    }
}

struct BackdropCacheHarness {
    display: Display<KylverState>,
    state: KylverState,
    panel_host: MemfdPanelHost,
    scene_host: StageBSceneHost,
    shell_conn: Connection,
    shell_queue: EventQueue<MockShellClient>,
    shell_client: MockShellClient,
    _bar_panel: MountedMockPanel,
    win: DisjointShmWindow,
    target_tex: wgpu::Texture,
    target_view: wgpu::TextureView,
    non_sample_tex: wgpu::Texture,
    non_sample_view: wgpu::TextureView,
}

impl BackdropCacheHarness {
    fn mount_backdrop_bar(
        server: (&mut Display<KylverState>, &mut KylverState),
        shell: (&Connection, &QueueHandle<MockShellClient>, &MockShellClient),
    ) -> MountedMockPanel {
        mount_mock_shell_panel(
            server,
            shell,
            MockPanelSpec {
                panel_key: "bar:DP-1",
                layer: PanelLayer::Bar,
                role: PanelRole::Bar,
                geom: (0, 0, 320, 24),
                bg: Color {
                    r: 0.08,
                    g: 0.12,
                    b: 0.18,
                    a: 0.35,
                },
                label: "BAR",
                glass: PanelGlassSpec {
                    blur_px: 12,
                    opacity_u8: 200,
                },
            },
        )
    }

    fn setup() -> Self {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
        let mut tokens = SemanticTokens::dark_default();
        tokens.transparency.frosted_glass = true;
        tokens.transparency.surface_opacity = 0.72;
        let mut state = KylverState::new_with_theme_store(
            display.handle(),
            "kylver-backdrop-cache-e2e".to_owned(),
            Size::new(320, 240),
            true,
            Some(&layouts_dir),
            None,
            Some("kylver.master"),
            ThemeStore::new(tokens),
        )
        .expect("init KylverState");

        let (shell_conn, shell_queue, shell_client) = connect_mock_shell(&mut display, &mut state);
        let shell_qh = shell_queue.handle();
        let bar_panel = Self::mount_backdrop_bar(
            (&mut display, &mut state),
            (&shell_conn, &shell_qh, &shell_client),
        );
        let win = DisjointShmWindow::spawn(&mut display, &mut state);

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let mut scene_host =
            StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
        scene_host.set_ssd_negotiation(SsdNegotiationPolicy::new(
            kylver_ssd::SsdNegotiationMode::AllowCsd,
        ));
        let (target_tex, target_view) = create_offscreen_target(
            panel_host.context(),
            320,
            240,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let (non_sample_tex, non_sample_view) = create_offscreen_target(
            panel_host.context(),
            320,
            240,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        Self {
            display,
            state,
            panel_host,
            scene_host,
            shell_conn,
            shell_queue,
            shell_client,
            _bar_panel: bar_panel,
            win,
            target_tex,
            target_view,
            non_sample_tex,
            non_sample_view,
        }
    }

    fn place_window(&mut self, rect: Rect) {
        self.state.dispatch(Action::SetFloatingRect {
            id: self.win.win_id,
            rect,
        });
        settle_springs(&mut self.state, 180);
    }

    fn commit_window_color(&mut self, bgr: (u8, u8, u8)) {
        self.win.pool_file.rewind().expect("rewind shm");
        self.win
            .pool_file
            .write_all(&DisjointShmWindow::argb_fill(bgr.0, bgr.1, bgr.2))
            .expect("write shm color");
        self.win.win_surf.attach(Some(&self.win.buf), 0, 0);
        self.win.win_surf.damage_buffer(0, 0, 140, 70);
        self.win.win_surf.commit();
        pump_wayland_client(
            (&mut self.display, &mut self.state),
            (&self.win.w_conn, &mut self.win.w_eq, &mut self.win.w_client),
            4,
        );
    }

    fn render_sampleable(&mut self) -> (StageBFrameReport, Vec<u8>) {
        force_window_csd_mode(&self.state, self.win.win_id);
        render_no_cursor_frame(
            (&mut self.scene_host, &mut self.state, &mut self.panel_host),
            (&self.target_tex, &self.target_view, (320, 240)),
            None,
        )
    }

    fn render_non_sampleable(&mut self) -> (StageBFrameReport, Vec<u8>) {
        force_window_csd_mode(&self.state, self.win.win_id);
        render_no_cursor_frame(
            (&mut self.scene_host, &mut self.state, &mut self.panel_host),
            (&self.non_sample_tex, &self.non_sample_view, (320, 240)),
            None,
        )
    }

    fn verify_cold_and_disjoint_hit(&mut self) {
        let (r_cold, _) = self.render_sampleable();
        assert_eq!(
            (
                r_cold.blur_stats.blur_passes_executed,
                r_cold.blur_stats.backdrop_cache_misses,
                r_cold.blur_stats.backdrop_cache_hits,
                r_cold.scene_passes_encoded,
                self.scene_host.backdrop_blur.cached_backdrop_count(),
            ),
            (2, 1, 0, 2, 1)
        );

        self.commit_window_color((230, 220, 20));
        self.place_window(Rect::new(90.0, 110.0, 140.0, 70.0));
        let (r_hit, rgba_hit) = self.render_non_sampleable();
        assert_eq!(
            (
                r_hit.blur_stats.blur_passes_executed,
                r_hit.blur_stats.backdrop_cache_hits,
                r_hit.blur_stats.backdrop_cache_misses,
                r_hit.scene_passes_encoded,
                r_hit.used_intermediate_blur_target,
            ),
            (0, 1, 0, 1, false)
        );

        self.scene_host.backdrop_blur.invalidate();
        let (r_ref, rgba_ref) = self.render_sampleable();
        assert_eq!(r_ref.blur_stats.backdrop_cache_misses, 1);
        assert_pixels_close(
            &rgba_hit,
            &rgba_ref,
            (320, 240),
            "disjoint_window_cache_hit_vs_uncached",
        );
    }

    fn verify_halo_and_theme_invalidation(&mut self) {
        self.place_window(Rect::new(40.0, 32.0, 140.0, 70.0));
        let (r_move, rgba_move) = self.render_sampleable();
        assert_eq!(
            (
                r_move.blur_stats.backdrop_cache_misses,
                r_move.blur_stats.blur_passes_executed
            ),
            (1, 2)
        );

        self.commit_window_color((20, 245, 30));
        let (r_commit, rgba_commit) = self.render_sampleable();
        assert_eq!(
            (
                r_commit.blur_stats.backdrop_cache_misses,
                r_commit.blur_stats.blur_passes_executed
            ),
            (1, 2)
        );
        assert_ne!(
            rgba_move, rgba_commit,
            "halo commit must visually update blurred bar edge"
        );

        let mut updated = self.state.theme_store.snapshot().tokens.clone();
        updated.surface.base = Rgba {
            r: 0.75,
            g: 0.15,
            b: 0.55,
            a: 1.0,
        };
        let _ = self.state.theme_store.replace(updated);
        let (r_theme, rgba_theme) = self.render_sampleable();
        assert_eq!(r_theme.blur_stats.backdrop_cache_misses, 1);
        self.scene_host.backdrop_blur.invalidate();
        let (_, rgba_ref) = self.render_sampleable();
        assert_pixels_close(
            &rgba_theme,
            &rgba_ref,
            (320, 240),
            "theme_change_cache_miss_vs_fresh",
        );
    }

    fn verify_two_panel_partial_hit_and_eviction(&mut self) {
        self.place_window(Rect::new(40.0, 120.0, 140.0, 70.0));
        let qh = self.shell_queue.handle();
        let floating_panel = mount_mock_shell_panel(
            (&mut self.display, &mut self.state),
            (&self.shell_conn, &qh, &self.shell_client),
            MockPanelSpec {
                panel_key: "quick-settings",
                layer: PanelLayer::Top,
                role: PanelRole::Panel,
                geom: (80, 110, 140, 80),
                bg: Color {
                    r: 0.12,
                    g: 0.16,
                    b: 0.24,
                    a: 0.40,
                },
                label: "QS",
                glass: PanelGlassSpec {
                    blur_px: 12,
                    opacity_u8: 210,
                },
            },
        );
        let (r_warm, _) = self.render_sampleable();
        assert_eq!(
            (
                r_warm.blur_stats.backdrop_cache_misses,
                self.scene_host.backdrop_blur.cached_backdrop_count()
            ),
            (2, 2)
        );

        self.commit_window_color((230, 30, 240));
        let (r_partial, rgba_partial) = self.render_sampleable();
        assert_eq!(
            (
                r_partial.blur_stats.backdrop_cache_hits,
                r_partial.blur_stats.backdrop_cache_misses,
                r_partial.blur_stats.blur_passes_executed,
                r_partial.scene_passes_encoded,
            ),
            (1, 1, 2, 2)
        );
        self.scene_host.backdrop_blur.invalidate();
        let (_, rgba_ref) = self.render_sampleable();
        assert_pixels_close(
            &rgba_partial,
            &rgba_ref,
            (320, 240),
            "partial_hit_two_panels_vs_fresh",
        );

        floating_panel._panel.set_visible(0);
        let _ = self.shell_conn.flush();
        self.display
            .dispatch_clients(&mut self.state)
            .expect("dispatch hide");
        self.display.flush_clients().expect("flush hide");
        let (r_after_hide, _) = self.render_sampleable();
        assert_eq!(
            (
                self.scene_host.backdrop_blur.cached_backdrop_count(),
                r_after_hide.blur_stats.backdrop_cache_hits,
                r_after_hide.blur_stats.blur_passes_executed,
                r_after_hide.scene_passes_encoded,
            ),
            (1, 1, 0, 1)
        );
    }

    fn render_custom_target(
        &mut self,
        target: (&wgpu::Texture, &wgpu::TextureView),
        spec: OutputRenderTargetSpec,
    ) -> StageBFrameReport {
        let opts = StageBRenderOptions {
            include_cursor: false,
            ..StageBRenderOptions::display()
        };
        self.scene_host
            .render_output_frame_into_view(
                &mut self.state,
                &mut self.panel_host,
                target.1,
                Some(target.0),
                wgpu::TextureFormat::Rgba8Unorm,
                spec,
                opts,
            )
            .expect("render custom backdrop target")
    }

    fn verify_rotated_fractional_cache_hit(&mut self) {
        let rot_phys = (360_u32, 480_u32);
        let rot_spec = OutputRenderTargetSpec {
            output_id: OutputId(7),
            logical_rect: Rect::new(0.0, 0.0, 320.0, 240.0),
            physical_size: rot_phys,
            scale: 1.5,
            transform: OutputTransform::Rotate90,
            mirror_source: None,
            color_matrix: None,
            target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
            hdr_swap_rb: false,
        };
        let (rot_tex, rot_view) = create_offscreen_target(
            self.panel_host.context(),
            rot_phys.0,
            rot_phys.1,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let r_cold = self.render_custom_target((&rot_tex, &rot_view), rot_spec);
        assert_eq!(r_cold.blur_stats.backdrop_cache_misses, 1);

        self.commit_window_color((25, 190, 250));
        let r_hit = self.render_custom_target((&rot_tex, &rot_view), rot_spec);
        assert_eq!(
            (
                r_hit.blur_stats.backdrop_cache_hits,
                r_hit.blur_stats.blur_passes_executed,
                r_hit.scene_passes_encoded
            ),
            (1, 0, 1)
        );
        let rgba_hit =
            readback_texture_rgba(self.panel_host.context(), &rot_tex, rot_phys.0, rot_phys.1)
                .expect("readback hit");

        self.scene_host.backdrop_blur.invalidate();
        let r_ref = self.render_custom_target((&rot_tex, &rot_view), rot_spec);
        assert_eq!(r_ref.blur_stats.backdrop_cache_misses, 1);
        let rgba_ref =
            readback_texture_rgba(self.panel_host.context(), &rot_tex, rot_phys.0, rot_phys.1)
                .expect("readback ref");
        assert_pixels_close(
            &rgba_hit,
            &rgba_ref,
            rot_phys,
            "rotate90_1_5x_cached_hit_vs_fresh",
        );
    }
}

#[test]
fn stage_b_frosted_panel_backdrop_blur_dirty_region_cache_hits_misses_partial_eviction_and_transforms()
 {
    let _gpu = scene_gpu_guard();
    let mut h = BackdropCacheHarness::setup();
    h.verify_cold_and_disjoint_hit();
    h.verify_halo_and_theme_invalidation();
    h.verify_two_panel_partial_hit_and_eviction();
    h.verify_rotated_fractional_cache_hit();
}
