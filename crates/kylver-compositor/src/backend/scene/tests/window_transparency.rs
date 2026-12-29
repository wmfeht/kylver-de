// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{io::Write as _, os::fd::AsFd as _};

use kylver_core::rules::NativeTransparencySource;
use kylver_tokens::{
    RuleMeta, RuleSourceLayer, ThemeStore, TransparencyMode, TransparencyRuleSection, WindowRule,
    WindowRuleConfig, WindowRuleMatch, WindowRuleStore, hdr::MatchPattern,
};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::protocol::wl_shm::Format as ShmFormat;

use super::*;
use crate::state::parse_active_opacity_sync_plugins;

pub(super) fn argb_solid(size: (i32, i32), bgra: [u8; 4]) -> Vec<u8> {
    let count = (size.0 * size.1) as usize;
    let mut bytes = Vec::with_capacity(count * 4);
    for _ in 0..count {
        bytes.extend_from_slice(&bgra);
    }
    bytes
}

fn force_csd(state: &KylverState, win_id: WindowId) {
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

pub(super) struct TestShmWindow {
    _srv: smithay::reexports::wayland_server::Client,
    _conn: Connection,
    _eq: EventQueue<BasicXdgShmClient>,
    _client: BasicXdgShmClient,
    _surf: WlSurface,
    _xdg: XdgSurface,
    _toplevel: XdgToplevel,
    _pool: ClientWlShmPool,
    _buf: ClientWlBuffer,
    pub(super) win_id: WindowId,
}

impl TestShmWindow {
    pub(super) fn spawn(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        app_id: &str,
        size: (i32, i32),
        pixels: &[u8],
    ) -> Self {
        let (s_sock, c_sock) = UnixStream::pair().expect("socketpair");
        let srv = display
            .handle()
            .insert_client(s_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(c_sock).expect("conn");
        let mut eq = conn.new_event_queue::<BasicXdgShmClient>();
        let qh = eq.handle();
        let mut client = BasicXdgShmClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        pump_wayland_client((display, state), (&conn, &mut eq, &mut client), 4);

        let memfd = memfd_create(c"kylver-trans-win", MemfdFlags::CLOEXEC).expect("memfd");
        let mut file = std::fs::File::from(memfd);
        file.write_all(pixels).expect("write shm");
        let pool = client.shm.as_ref().expect("shm").create_pool(
            file.as_fd(),
            pixels.len() as i32,
            &qh,
            (),
        );
        let buf = pool.create_buffer(0, size.0, size.1, size.0 * 4, ShmFormat::Argb8888, &qh, ());

        let surf = client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let xdg = client
            .wm_base
            .as_ref()
            .expect("wm")
            .get_xdg_surface(&surf, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_owned());
        surf.commit();
        pump_wayland_client((display, state), (&conn, &mut eq, &mut client), 4);

        surf.attach(Some(&buf), 0, 0);
        surf.damage_buffer(0, 0, size.0, size.1);
        surf.commit();
        pump_wayland_client((display, state), (&conn, &mut eq, &mut client), 4);

        let win_id = *state.core.window_order().last().expect("mapped window");
        force_csd(state, win_id);
        settle_springs(state, 180);

        Self {
            _srv: srv,
            _conn: conn,
            _eq: eq,
            _client: client,
            _surf: surf,
            _xdg: xdg,
            _toplevel: toplevel,
            _pool: pool,
            _buf: buf,
            win_id,
        }
    }
}

pub(super) fn make_trans_rule(
    id: &str,
    app_id: &str,
    section: TransparencyRuleSection,
) -> WindowRule {
    WindowRule {
        filename: format!("{id}.toml"),
        path: std::path::PathBuf::from(format!("/mem/{id}.toml")),
        layer: RuleSourceLayer::User,
        config: WindowRuleConfig {
            rule: RuleMeta {
                id: id.to_owned(),
                label: id.to_owned(),
                enabled: true,
                priority: 0,
            },
            matcher: WindowRuleMatch {
                app_id: Some(MatchPattern::Exact(app_id.to_owned())),
                ..WindowRuleMatch::default()
            },
            placement: None,
            transparency: Some(section),
            hdr: None,
        },
    }
}

pub(super) fn render_frame_readback(
    scene_host: &mut StageBSceneHost,
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    dims: (u32, u32),
) -> (StageBFrameReport, Vec<u8>) {
    let (tex, view) = create_offscreen_target(
        panel_host.context(),
        dims.0,
        dims.1,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC,
    );
    let report = scene_host
        .render_frame_into_view(
            state,
            panel_host,
            &view,
            Some(&tex),
            wgpu::TextureFormat::Rgba8Unorm,
            dims,
            StageBRenderOptions {
                include_cursor: false,
                ..StageBRenderOptions::display()
            },
        )
        .expect("render frame");
    let rgba = readback_texture_rgba(panel_host.context(), &tex, dims.0, dims.1).expect("readback");
    (report, rgba)
}

fn new_red_backdrop_state(
    display: &mut Display<KylverState>,
    dims: (u32, u32),
    blur_px: f32,
) -> KylverState {
    let mut tokens = SemanticTokens::dark_default();
    tokens.surface.base = Rgba::from_rgb8(240, 0, 0);
    tokens.space.inner_gap = 0.0;
    tokens.space.outer_gap = 0.0;
    tokens.transparency.backdrop_blur = blur_px;
    tokens.transparency.frosted_glass = blur_px > 0.0;
    tokens.effects.shadow_blur = 0.0;
    tokens.border.base = Rgba::from_rgba8(0, 0, 0, 0);
    tokens.border.accent = Rgba::from_rgba8(0, 0, 0, 0);
    tokens.roundness = 0.0;

    KylverState::new_with_theme_store(
        display.handle(),
        "kylver-win-trans-test".to_owned(),
        Size::new(dims.0 as i32, dims.1 as i32),
        true,
        None,
        None,
        None,
        ThemeStore::new(tokens),
    )
    .expect("state")
}

#[test]
fn parses_active_opacity_sync_plugins_from_config_and_ledger() {
    let ledger = r#"{
        "schema_version": 1,
        "targets": {
            "kylver.foot": { "last_status": "ok", "owned_files": { "/a": {} } },
            "kylver.kitty": { "last_status": "ok", "owned_files": { "/b": {} } },
            "kylver.ghostty": { "last_status": "conflict", "owned_files": { "/c": {} } },
            "kylver.alacritty": { "last_status": "ok", "owned_files": {} },
            "kylver.strata": { "last_status": "ok", "owned_files": { "/d": {} } }
        }
    }"#;
    // Defaults: foot & kitty active (sync_opacity defaults true), strata inactive (defaults false),
    // ghostty skipped (not ok), alacritty skipped (no owned files).
    let active = parse_active_opacity_sync_plugins(None, Some(ledger));
    assert_eq!(active, vec!["kylver.foot", "kylver.kitty"]);

    // Enable strata sync_transparency, disable kitty sync_opacity, disable foot target.
    let cfg = r#"
enabled = true
[targets."kylver.foot"]
mode = "disabled"
[targets."kylver.kitty".settings]
sync_opacity = false
[targets."kylver.strata".settings]
sync_transparency = true
"#;
    let active = parse_active_opacity_sync_plugins(Some(cfg), Some(ledger));
    assert_eq!(active, vec!["kylver.strata"]);

    // Master enabled = false clears all active opacity sync plugins.
    let disabled_cfg = "enabled = false\n";
    assert!(parse_active_opacity_sync_plugins(Some(disabled_cfg), Some(ledger)).is_empty());
}

#[test]
fn unruled_stays_opaque_and_ruled_applies_active_and_unfocused_opacity() {
    let _gpu = scene_gpu_guard();
    let dims = (200_u32, 160_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = new_red_backdrop_state(&mut display, dims, 0.0);
    let ctx = VulkanHostContext::new().expect("ctx");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("scene_host");

    let blue = argb_solid((100, 100), [255, 0, 0, 255]);
    let w_unruled =
        TestShmWindow::spawn(&mut display, &mut state, "unruled-app", (100, 100), &blue);
    state.dispatch(Action::SetFloatingRect {
        id: w_unruled.win_id,
        rect: Rect::new(20.0, 20.0, 100.0, 100.0),
    });
    settle_springs(&mut state, 120);

    let (rep, rgba) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    assert_eq!(rep.blur_stats.blur_passes_executed, 0);
    let px = pixel_at(&rgba, dims.0, 70, 70);
    assert!(
        px[0] < 10 && px[2] > 240,
        "unruled window must stay opaque blue: {px:?}"
    );

    // Now add an explicit [transparency] rule for a new window with opacity=0.5, unfocused=0.5.
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "glass-app",
        "glass-app",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(0.5),
            unfocused_multiplier: Some(0.5),
            blur: Some(false),
            fullscreen_exempt: true,
        },
    )]));
    let w_ruled = TestShmWindow::spawn(&mut display, &mut state, "glass-app", (100, 100), &blue);
    state.dispatch(Action::SetFloatingRect {
        id: w_ruled.win_id,
        rect: Rect::new(60.0, 20.0, 100.0, 100.0),
    });
    state.dispatch(Action::FocusWindow { id: w_ruled.win_id });
    settle_springs(&mut state, 120);

    let (_, rgba_focused) =
        render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    let px_focused = pixel_at(&rgba_focused, dims.0, 140, 70);
    assert!(
        px_focused[0] > 90 && px_focused[0] < 155 && px_focused[2] > 95 && px_focused[2] < 160,
        "focused 0.5 blue over red should blend ~purple: {px_focused:?}"
    );

    // Focus unruled window -> glass-app becomes unfocused (0.5 * 0.5 = 0.25 blue over red).
    state.dispatch(Action::FocusWindow {
        id: w_unruled.win_id,
    });
    settle_springs(&mut state, 120);
    let (_, rgba_unfocused) =
        render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    let px_unfocused = pixel_at(&rgba_unfocused, dims.0, 140, 70);
    assert!(
        px_unfocused[0] > px_focused[0] + 35 && px_unfocused[2] + 35 < px_focused[2],
        "unfocused multiplier must make glass-app more transparent: focused={px_focused:?} unfocused={px_unfocused:?}"
    );
}

#[test]
fn native_sync_skips_opacity_unless_overridden_and_fullscreen_exempt_preserves_scanout() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let dims = (200_u32, 160_u32);
    let mut state = new_red_backdrop_state(&mut display, dims, 16.0);
    let pixels = argb_solid((100, 100), [255, 0, 0, 255]);
    let foot = TestShmWindow::spawn(&mut display, &mut state, "foot", (100, 100), &pixels);

    state.set_active_opacity_sync_plugins(["kylver.foot".to_owned()]);
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "foot-auto",
        "foot",
        TransparencyRuleSection {
            mode: None,
            opacity: Some(0.5),
            unfocused_multiplier: Some(0.8),
            blur: Some(true),
            fullscreen_exempt: true,
        },
    )]));

    let eff_auto = state.resolve_window_transparency(foot.win_id, true, false);
    assert_eq!(
        eff_auto.native_source,
        NativeTransparencySource::SyncPlugin("kylver.foot")
    );
    assert!((eff_auto.opacity_multiplier - 1.0).abs() < 1e-6);
    assert!(eff_auto.blur_enabled);

    let eff_fs_exempt = state.resolve_window_transparency(foot.win_id, true, true);
    assert!(eff_fs_exempt.fullscreen_exempted);
    assert!(!eff_fs_exempt.forces_compositing());
    assert!((eff_fs_exempt.opacity_multiplier - 1.0).abs() < 1e-6);

    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "foot-comp",
        "foot",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Compositor),
            opacity: Some(0.5),
            unfocused_multiplier: Some(0.8),
            blur: Some(true),
            fullscreen_exempt: false,
        },
    )]));
    let eff_forced = state.resolve_window_transparency(foot.win_id, true, true);
    assert!(!eff_forced.fullscreen_exempted);
    assert!(eff_forced.forces_compositing());
    assert!((eff_forced.opacity_multiplier - 0.5).abs() < 1e-6);
}

#[test]
fn tier1_tiled_windows_share_single_cached_blurred_wallpaper() {
    let _gpu = scene_gpu_guard();
    let dims = (200_u32, 160_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = new_red_backdrop_state(&mut display, dims, 20.0);

    let tmp = tempfile::tempdir().expect("tempdir");
    let wp_path = tmp.path().join("split.png");
    let img = image::RgbaImage::from_fn(dims.0, dims.1, |x, _| {
        if x < dims.0 / 2 {
            image::Rgba([255, 0, 0, 255])
        } else {
            image::Rgba([0, 0, 255, 255])
        }
    });
    img.save(&wp_path).expect("save wallpaper");

    let mut tokens = state.theme_store.snapshot().tokens.clone();
    tokens.wallpaper = Some(wp_path.to_string_lossy().into_owned());
    state.theme_store = ThemeStore::new(tokens);

    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "tiled-glass",
        "tiled-glass",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Native),
            opacity: None,
            unfocused_multiplier: None,
            blur: Some(true),
            fullscreen_exempt: true,
        },
    )]));
    let clear = argb_solid((100, 160), [0, 0, 0, 0]);
    let _w1 = TestShmWindow::spawn(&mut display, &mut state, "tiled-glass", (100, 160), &clear);
    let _w2 = TestShmWindow::spawn(&mut display, &mut state, "tiled-glass", (100, 160), &clear);
    settle_springs(&mut state, 120);

    let ctx = VulkanHostContext::new().expect("ctx");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("scene_host");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let _ = scene_host.sync_wallpaper(&state);
    while scene_host.has_active_wallpaper_animation() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let _ = scene_host.sync_wallpaper(&state);
    }

    let (rep1, rgba1) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    assert_eq!(
        rep1.blur_stats.blur_passes_executed, 2,
        "two tiled blurred windows must share one cached blurred wallpaper (exact 2 passes total)"
    );
    let out_id = state.core.focused_output();
    assert!(scene_host.wallpaper_blurs.has_output(out_id));
    let seam_px = pixel_at(&rgba1, dims.0, dims.0 / 2, dims.1 / 2);
    assert!(
        seam_px[0] > 40 && seam_px[2] > 40,
        "seam pixel through tiled blurred window must blend red & blue: {seam_px:?}"
    );

    let (rep2, _) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    assert_eq!(
        rep2.blur_stats.blur_passes_executed, 0,
        "steady-state frame must reuse cached blurred wallpaper with 0 passes"
    );
}

#[test]
fn tier2_floating_window_blurs_underlying_window_and_caches() {
    let _gpu = scene_gpu_guard();
    let dims = (200_u32, 160_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = new_red_backdrop_state(&mut display, dims, 20.0);
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "float-glass",
        "float-glass",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Native),
            opacity: None,
            unfocused_multiplier: None,
            blur: Some(true),
            fullscreen_exempt: true,
        },
    )]));

    let mut split_pixels = Vec::with_capacity((dims.0 * dims.1 * 4) as usize);
    for _y in 0..dims.1 {
        for x in 0..dims.0 {
            if x < dims.0 / 2 {
                split_pixels.extend_from_slice(&[0, 255, 0, 255]); // green left
            } else {
                split_pixels.extend_from_slice(&[255, 0, 0, 255]); // blue right
            }
        }
    }
    let _bg_win = TestShmWindow::spawn(
        &mut display,
        &mut state,
        "opaque-bg",
        (dims.0 as i32, dims.1 as i32),
        &split_pixels,
    );
    let clear = argb_solid((100, 80), [0, 0, 0, 0]);
    let flt = TestShmWindow::spawn(&mut display, &mut state, "float-glass", (100, 80), &clear);
    state.dispatch(Action::SetFloatingRect {
        id: flt.win_id,
        rect: Rect::new(50.0, 40.0, 100.0, 80.0),
    });
    settle_springs(&mut state, 120);

    let ctx = VulkanHostContext::new().expect("ctx");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("scene_host");

    let (rep1, rgba1) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    assert!(
        rep1.blur_stats.blur_passes_executed >= 2,
        "floating blurred window must run BackdropBlurPipeline on cold frame"
    );
    let seam_px = pixel_at(&rgba1, dims.0, dims.0 / 2, dims.1 / 2);
    assert!(
        seam_px[1] > 40 && seam_px[2] > 40,
        "floating blur must sample and blend underlying green/blue window: {seam_px:?}"
    );

    let (rep2, _) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    assert_eq!(
        rep2.blur_stats.blur_passes_executed, 0,
        "steady-state floating blur must hit BackdropBlurPipeline cache (0 passes)"
    );
    assert!(rep2.blur_stats.backdrop_cache_hits >= 1);
}

#[test]
fn floating_backdrop_cache_invalidates_when_tiled_wallpaper_blur_updates_and_evicts_unused() {
    let _gpu = scene_gpu_guard();
    let dims = (200_u32, 160_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = new_red_backdrop_state(&mut display, dims, 20.0);

    let tmp = tempfile::tempdir().expect("tempdir");
    let wp_red = tmp.path().join("red.png");
    let wp_green = tmp.path().join("green.png");
    image::RgbaImage::from_pixel(dims.0, dims.1, image::Rgba([240, 0, 0, 255]))
        .save(&wp_red)
        .expect("save red");
    image::RgbaImage::from_pixel(dims.0, dims.1, image::Rgba([0, 240, 0, 255]))
        .save(&wp_green)
        .expect("save green");

    let mut tokens = state.theme_store.snapshot().tokens.clone();
    tokens.wallpaper = Some(wp_red.to_string_lossy().into_owned());
    state.theme_store = ThemeStore::new(tokens);

    state.set_rules_store(WindowRuleStore::in_memory(vec![
        make_trans_rule(
            "tiled-glass",
            "tiled-glass",
            TransparencyRuleSection {
                mode: Some(TransparencyMode::Native),
                opacity: None,
                unfocused_multiplier: None,
                blur: Some(true),
                fullscreen_exempt: true,
            },
        ),
        make_trans_rule(
            "float-glass",
            "float-glass",
            TransparencyRuleSection {
                mode: Some(TransparencyMode::Native),
                opacity: None,
                unfocused_multiplier: None,
                blur: Some(true),
                fullscreen_exempt: true,
            },
        ),
    ]));

    let clear = argb_solid((dims.0 as i32, dims.1 as i32), [0, 0, 0, 0]);
    let _tiled = TestShmWindow::spawn(
        &mut display,
        &mut state,
        "tiled-glass",
        (dims.0 as i32, dims.1 as i32),
        &clear,
    );
    let flt_clear = argb_solid((100, 80), [0, 0, 0, 0]);
    let flt = TestShmWindow::spawn(
        &mut display,
        &mut state,
        "float-glass",
        (100, 80),
        &flt_clear,
    );
    state.dispatch(Action::SetFloatingRect {
        id: flt.win_id,
        rect: Rect::new(50.0, 40.0, 100.0, 80.0),
    });
    settle_springs(&mut state, 120);

    let ctx = VulkanHostContext::new().expect("ctx");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene_host = StageBSceneHost::new(panel_host.context()).expect("scene_host");

    let wait_wallpaper = |scene_host: &mut StageBSceneHost, state: &KylverState| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let _ = scene_host.sync_wallpaper(state);
        while scene_host.has_active_wallpaper_animation() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let _ = scene_host.sync_wallpaper(state);
        }
    };

    wait_wallpaper(&mut scene_host, &state);
    let out_id = state.core.focused_output();
    let (rep1, rgba1) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    assert!(rep1.blur_stats.blur_passes_executed >= 4);
    let rev1 = scene_host.wallpaper_blurs.content_revisions(out_id);
    assert_eq!(rev1.len(), 1);
    let px1 = pixel_at(&rgba1, dims.0, 100, 80);
    assert!(px1[0] > 180 && px1[1] < 40, "expected red blur: {px1:?}");

    let (rep2, _) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    assert_eq!(rep2.blur_stats.blur_passes_executed, 0);
    assert!(rep2.blur_stats.backdrop_cache_hits >= 1);

    // Swap wallpaper to green -> Tier-1 bumps content_revision, Tier-2 MUST invalidate and re-blur.
    let mut tokens = state.theme_store.snapshot().tokens.clone();
    tokens.wallpaper = Some(wp_green.to_string_lossy().into_owned());
    let _ = state.theme_store.replace(tokens);
    wait_wallpaper(&mut scene_host, &state);

    let (rep3, rgba3) = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    assert!(
        rep3.blur_stats.blur_passes_executed >= 4,
        "floating backdrop over tiled blur must re-execute when wallpaper changes: {:?}",
        rep3.blur_stats
    );
    let rev3 = scene_host.wallpaper_blurs.content_revisions(out_id);
    assert_eq!(rev3.len(), 1);
    assert!(
        rev3[0].1 > rev1[0].1,
        "wallpaper blur content_revision must advance: before={rev1:?} after={rev3:?}"
    );
    let px3 = pixel_at(&rgba3, dims.0, 100, 80);
    assert!(
        px3[1] > 180 && px3[0] < 40,
        "floating window over tiled blur must reflect new green wallpaper: {px3:?}"
    );

    // Disable blur on tiled rule -> Tier-1 cached texture must be evicted.
    state.set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
        "float-glass",
        "float-glass",
        TransparencyRuleSection {
            mode: Some(TransparencyMode::Native),
            opacity: None,
            unfocused_multiplier: None,
            blur: Some(true),
            fullscreen_exempt: true,
        },
    )]));
    let _ = render_frame_readback(&mut scene_host, &mut state, &mut panel_host, dims);
    assert!(
        !scene_host.wallpaper_blurs.has_output(out_id),
        "Tier-1 blurred wallpaper must be evicted when no tiled blurred windows remain"
    );
}
