// SPDX-License-Identifier: MIT

use kylver_core::DecorationStyle;
use kylver_gpu::{SceneItem, SceneTextureKey};
use kylver_tokens::{
    BorderEdges, BorderEffect, BorderPlacement, BorderStyleOverride, StyleColorRef,
    WindowStyleState,
};

use super::*;
use crate::backend::scene::render_frame::{build_overview_emit_ctx, build_window_emit_ctx};
use crate::backend::scene::render_frame_prep::PreparedFrameScene;
use crate::backend::scene::render_windows::emit_managed_windows_layer;

fn make_styled_layout_state(
    display: &Display<KylverState>,
    name: &str,
    layout_id: &str,
    border: BorderStyleOverride,
) -> KylverState {
    let store = ThemeStore::load_from_paths(None, None);
    let mut tokens = kylver_tokens::presets::catppuccin_mocha();
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused)
        .border = Some(border.clone());
    tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::AtRest)
        .border = Some(border);
    let _ = store.replace(tokens);
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    KylverState::new_with_theme_store(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        Some(&layouts_dir),
        None,
        Some(layout_id),
        store,
    )
    .expect("init KylverState")
}

fn prepare_and_emit_window_items(
    host: &mut StageBSceneHost,
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
) -> (PreparedFrameScene, Vec<(u64, Rect)>, usize, Vec<u64>) {
    let enc =
        panel_host
            .context()
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("test-window-styles-chrome"),
            });
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (1280, 720));
    let (prepared, enc) = host
        .prepare_frame_scene(
            state,
            panel_host,
            (enc, spec, StageBRenderOptions::default(), false),
        )
        .expect("prepare_frame_scene");
    let ctx = panel_host.context();
    ctx.queue().submit(std::iter::once(enc.finish()));
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    let (ssd_draws, deco_ext_ids) = {
        let ov_ctx = build_overview_emit_ctx(host, state, &prepared, false);
        let win_ctx = build_window_emit_ctx(host, (state, &*panel_host), &prepared, &ov_ctx, &[]);
        let deco_gens: Vec<(u64, u64)> = host.deco_view_ids.values().copied().collect();
        let panel_ctx = host.build_panel_layer_plan_ctx(
            &*panel_host,
            &prepared,
            (wgpu::TextureFormat::Bgra8UnormSrgb, &deco_gens, None, true),
        );
        let mut items = Vec::new();
        let mut backdrops = Vec::new();
        let _ = emit_managed_windows_layer(
            None,
            &mut items,
            &win_ctx,
            &prepared.ordered_windows,
            &panel_ctx,
            &mut backdrops,
        );
        let ssd_draws = items
            .iter()
            .filter_map(|item| match item {
                SceneItem::SsdOverlay(draw) => Some((draw.window_id.0, draw.pose.rect)),
                _ => None,
            })
            .collect();
        let deco_ext_ids = items
            .iter()
            .filter_map(|item| match item {
                SceneItem::TexturedQuad {
                    texture: SceneTextureKey::ExternalView(ext_id),
                    ..
                } => Some(*ext_id),
                _ => None,
            })
            .collect();
        (ssd_draws, deco_ext_ids)
    };
    let ssd_instance_count = prepared.ssd_instances.len();
    (prepared, ssd_draws, ssd_instance_count, deco_ext_ids)
}

fn has_full_frame_border_instance(instances: &[rune::render::Instance], rect: Rect) -> bool {
    instances.iter().any(|inst| {
        let [x, y, w, h] = inst.rect;
        inst.params[0] > 0.0
            && x.abs() <= 0.5
            && y.abs() <= 0.5
            && (w - rect.width).abs() <= 0.5
            && (h - rect.height).abs() <= 0.5
    })
}

fn overlay_ext_id(host: &StageBSceneHost, win_id: WindowId) -> Option<u64> {
    let plan = host.window_decorations.get(&win_id)?;
    let (surf_id, _, _, _) = plan.overlay?;
    host.deco_view_ids.get(&surf_id).map(|&(ext_id, _)| ext_id)
}

fn border_override(
    edges: BorderEdges,
    effect: BorderEffect,
    placement: BorderPlacement,
) -> BorderStyleOverride {
    BorderStyleOverride {
        enabled: Some(true),
        color: Some(StyleColorRef::hex_rgb(0xff, 0x33, 0x66)),
        thickness: Some(4.0),
        opacity: Some(1.0),
        placement: Some(placement),
        edges: Some(edges),
        effect: Some(effect),
    }
}

struct StyledShmClient {
    _sc: smithay::reexports::wayland_server::Client,
    _conn: Connection,
    _queue: EventQueue<BasicXdgShmClient>,
    _client: BasicXdgShmClient,
    _w1: RetainedShmWindow,
    _w2: RetainedShmWindow,
}

fn spawn_two_shm_windows(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (StyledShmClient, WindowId, WindowId) {
    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let sc = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(client_sock).expect("connect client");
    let mut queue = conn.new_event_queue::<BasicXdgShmClient>();
    let qh = queue.handle();
    let mut client = BasicXdgShmClient::default();
    let _registry = conn.display().get_registry(&qh, ());
    pump_wayland_client((display, state), (&conn, &mut queue, &mut client), 6);

    let w1_shm = spawn_retained_shm_window((display, state), (&conn, &mut queue, &mut client));
    let w2_shm = spawn_retained_shm_window((display, state), (&conn, &mut queue, &mut client));
    let mut ids: Vec<WindowId> = state.windows.keys().copied().collect();
    ids.sort();
    assert_eq!(ids.len(), 2);
    let (w1, w2) = (ids[0], ids[1]);
    assert_eq!(state.core.focused_window(), Some(w2));
    (
        StyledShmClient {
            _sc: sc,
            _conn: conn,
            _queue: queue,
            _client: client,
            _w1: w1_shm,
            _w2: w2_shm,
        },
        w1,
        w2,
    )
}

fn assert_top_only_crimson_border(
    host: &StageBSceneHost,
    panel_host: &MemfdPanelHost,
    win_id: WindowId,
) {
    let (_, overlay_surf) = host.window_decoration_surface_ids(win_id);
    let texture = host
        .decoration_host
        .sampleable_view(overlay_surf.expect("overlay surf"))
        .expect("overlay view")
        .texture();
    let pixels = readback_texture_rgba(
        panel_host.context(),
        texture,
        texture.width(),
        texture.height(),
    )
    .expect("readback");
    let w = texture.width() as usize;
    let h = texture.height() as usize;
    let (rgba, _) = pixels.as_chunks::<4>();
    let top_peak = rgba
        .iter()
        .skip(w / 2)
        .step_by(w)
        .take(h / 2)
        .max_by_key(|p| p[3])
        .copied()
        .expect("top edge sample");
    let bottom_peak = rgba
        .iter()
        .skip((h / 2) * w + w / 2)
        .step_by(w)
        .max_by_key(|p| p[3])
        .copied()
        .expect("bottom edge sample");
    assert!(
        top_peak[3] > 200 && top_peak[0] > 180,
        "top edge must show configured crimson border, got {top_peak:?} (tex {w}x{h})"
    );
    assert_eq!(
        bottom_peak[3], 0,
        "bottom edge must stay empty for edges=Top, got {bottom_peak:?} (tex {w}x{h})"
    );
}

#[test]
fn floating_layout_window_honors_window_styles_top_border_without_legacy_frame() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = make_styled_layout_state(
        &display,
        "kylver-floating-styles-top",
        "kylver.floating",
        border_override(
            BorderEdges::Top,
            BorderEffect::Solid,
            BorderPlacement::Outside,
        ),
    );
    let (_pair, _w1, w2) = spawn_two_shm_windows(&mut display, &mut state);
    settle_16ms(&mut state, 200);

    let (prepared, ssd_draws, _, deco_ext_ids) =
        prepare_and_emit_window_items(&mut host, &mut state, &mut panel_host);
    let (spec, pending) = prepared.window_ssd_specs.get(&w2).expect("w2 ssd spec");
    assert_eq!(spec.style, DecorationStyle::FloatingTitlebar);
    let pending = pending.as_ref().expect("floating titlebar chrome draw");
    assert!(
        !pending.draw_border,
        "decoration plan must own border for FloatingTitlebar in floating layout"
    );
    assert!(
        !has_full_frame_border_instance(
            &prepared.ssd_instances[pending.start..pending.end],
            spec.pose.rect
        ),
        "legacy 4-sided border must not be emitted when decoration plan owns border"
    );
    assert!(ssd_draws.iter().any(|&(id, _)| id == w2.0));

    let ext_id = overlay_ext_id(&host, w2).expect("decoration overlay for floating window");
    assert!(
        deco_ext_ids.contains(&ext_id),
        "floating layout window must emit decoration plan border overlay alongside titlebar"
    );

    assert_top_only_crimson_border(&host, &panel_host, w2);

    let metrics = prepared.colors.ssd_metrics;
    let insets =
        crate::backend::scene::render_windows::resolve_window_ssd_metrics(metrics, pending)
            .insets(spec.style, spec.state);
    assert_eq!(
        (insets.left, insets.right, insets.bottom, insets.top),
        (0.0, 0.0, 0.0, metrics.titlebar_height)
    );
}

#[test]
fn floating_window_in_master_layout_honors_window_styles_fire_effect() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = make_styled_layout_state(
        &display,
        "kylver-master-floating-fire",
        "kylver.master",
        border_override(
            BorderEdges::Top,
            BorderEffect::Fire,
            BorderPlacement::Outside,
        ),
    );
    let (_pair, _w1, w2) = spawn_two_shm_windows(&mut display, &mut state);
    state.dispatch(Action::ToggleFloating { id: w2 });
    settle_16ms(&mut state, 200);

    let (prepared, _ssd_draws, _, deco_ext_ids) =
        prepare_and_emit_window_items(&mut host, &mut state, &mut panel_host);
    let (spec, pending) = prepared.window_ssd_specs.get(&w2).expect("w2 ssd spec");
    // Floating windows inside non-floating layouts use TilingBorder and rely on the decoration plan.
    assert_eq!(spec.style, DecorationStyle::TilingBorder);
    assert!(pending.is_none());

    let underlay_ext_id = host
        .window_decorations
        .get(&w2)
        .and_then(|plan| plan.underlay)
        .and_then(|(surf, _, _, _)| host.deco_view_ids.get(&surf).map(|&(id, _)| id))
        .expect("fire border underlay for floating window in master layout");
    assert!(deco_ext_ids.contains(&underlay_ext_id));
}

fn assert_legacy_fallback_without_plan(
    host: &mut StageBSceneHost,
    state: &KylverState,
    prepared: &PreparedFrameScene,
    win_id: WindowId,
) {
    host.window_decorations.remove(&win_id);
    let theme_rev = host.cached_theme.as_ref().map_or(1, |(rev, _, _)| *rev);
    let mut fallback_specs = HashMap::new();
    let item = prepared
        .ordered_windows
        .iter()
        .find(|w| w.id == win_id)
        .expect("window visible");
    host.ssd_instance_scratch.clear();
    host.sync_window_ssd_spec_entry((state, theme_rev), item, &mut fallback_specs);
    let (fb_spec, fb_pending) = fallback_specs.get(&win_id).expect("fallback spec");
    let fb_pending = fb_pending.as_ref().expect("fallback draw");
    assert!(
        fb_pending.draw_border,
        "missing decoration plan must fall back to legacy SSD frame border"
    );
    assert!(has_full_frame_border_instance(
        &host.ssd_instance_scratch[fb_pending.start..fb_pending.end],
        fb_spec.pose.rect
    ));
    let (fb_insets, _, _) = crate::backend::scene::render_windows::resolve_window_ssd_geometry(
        prepared.colors.ssd_metrics,
        (fb_spec, Some(fb_pending)),
        false,
        false,
    );
    assert_eq!(
        fb_insets,
        prepared
            .colors
            .ssd_metrics
            .insets(fb_spec.style, fb_spec.state)
    );
}

#[test]
fn tab_strip_and_legacy_fallback_without_deco_plan_behave_cleanly() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = make_styled_layout_state(
        &display,
        "kylver-scroll-tab-strip-border",
        "kylver.scroll",
        border_override(
            BorderEdges::All,
            BorderEffect::Solid,
            BorderPlacement::Outside,
        ),
    );
    let (_pair, _w1, w2) = spawn_two_shm_windows(&mut display, &mut state);
    for command in ["consume_or_expel_left", "toggle_column_tabbed_display"] {
        state.dispatch(Action::LayoutCommand {
            command: command.into(),
            args: Default::default(),
        });
    }
    settle_16ms(&mut state, 200);

    let (prepared, ssd_draws, _, deco_ext_ids) =
        prepare_and_emit_window_items(&mut host, &mut state, &mut panel_host);
    let (spec, pending) = prepared.window_ssd_specs.get(&w2).expect("w2 ssd spec");
    assert_eq!(spec.style, DecorationStyle::TabStrip);
    let pending = pending.as_ref().expect("tab strip chrome draw");
    assert!(
        !pending.draw_border,
        "decoration plan must own border for TabStrip"
    );
    assert!(!has_full_frame_border_instance(
        &prepared.ssd_instances[pending.start..pending.end],
        spec.pose.rect
    ));
    assert!(ssd_draws.iter().any(|&(id, _)| id == w2.0));
    let ext_id = overlay_ext_id(&host, w2).expect("decoration overlay for TabStrip window");
    assert!(deco_ext_ids.contains(&ext_id));

    assert_legacy_fallback_without_plan(&mut host, &state, &prepared, w2);
}

#[test]
fn floating_titlebar_inside_placement_paints_overlay_without_legacy_border() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = make_styled_layout_state(
        &display,
        "kylver-floating-inside-border",
        "kylver.floating",
        border_override(
            BorderEdges::All,
            BorderEffect::Solid,
            BorderPlacement::Inside,
        ),
    );
    let (_pair, _w1, w2) = spawn_two_shm_windows(&mut display, &mut state);
    settle_16ms(&mut state, 200);

    let (prepared, ssd_draws, _, deco_ext_ids) =
        prepare_and_emit_window_items(&mut host, &mut state, &mut panel_host);
    let (spec, pending) = prepared.window_ssd_specs.get(&w2).expect("w2 ssd spec");
    let pending = pending.as_ref().expect("floating chrome");
    assert_eq!(spec.style, DecorationStyle::FloatingTitlebar);
    assert!(!pending.draw_border);
    assert!(!has_full_frame_border_instance(
        &prepared.ssd_instances[pending.start..pending.end],
        spec.pose.rect
    ));
    assert!(ssd_draws.iter().any(|&(id, _)| id == w2.0));
    let ext_id = overlay_ext_id(&host, w2).expect("inside border overlay");
    assert!(deco_ext_ids.contains(&ext_id));

    let (_, overlay_surf) = host.window_decoration_surface_ids(w2);
    let texture = host
        .decoration_host
        .sampleable_view(overlay_surf.expect("overlay surf"))
        .expect("overlay view")
        .texture();
    let pixels = readback_texture_rgba(
        panel_host.context(),
        texture,
        texture.width(),
        texture.height(),
    )
    .expect("readback");
    let (w, h) = (texture.width() as usize, texture.height() as usize);
    let (rgba, _) = pixels.as_chunks::<4>();
    let top_peak = rgba
        .iter()
        .skip(w / 2)
        .step_by(w)
        .take(h / 2)
        .max_by_key(|p| p[3])
        .copied()
        .expect("top edge sample");
    assert!(
        top_peak[3] > 200 && top_peak[0] > 180,
        "inside border must paint crimson top edge, got {top_peak:?}"
    );
}

#[test]
fn unloaded_decoration_plugin_keeps_ssd_input_and_scene_in_legacy_mode() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = make_styled_layout_state(
        &display,
        "kylver-floating-no-plugin-legacy",
        "kylver.floating",
        border_override(
            BorderEdges::All,
            BorderEffect::Solid,
            BorderPlacement::Outside,
        ),
    );
    state.decoration_registry = kylver_luau::DecorationPluginRegistry::discover(Vec::new(), None);
    let (_pair, _w1, w2) = spawn_two_shm_windows(&mut display, &mut state);
    settle_16ms(&mut state, 200);

    let (prepared, ssd_draws, _, deco_ext_ids) =
        prepare_and_emit_window_items(&mut host, &mut state, &mut panel_host);
    assert!(crate::ssd_input::legacy_ssd_owns_border(&state));
    let (spec, pending) = prepared.window_ssd_specs.get(&w2).expect("w2 ssd spec");
    let pending = pending.as_ref().expect("legacy floating chrome");
    assert!(pending.draw_border);
    assert!(has_full_frame_border_instance(
        &prepared.ssd_instances[pending.start..pending.end],
        spec.pose.rect
    ));
    assert!(ssd_draws.iter().any(|&(id, _)| id == w2.0));

    // Even if `builtin_default()` populated `window_decorations`, legacy mode suppresses overlay.
    if let Some(ext_id) = overlay_ext_id(&host, w2) {
        assert!(!deco_ext_ids.contains(&ext_id));
    }

    let policy = kylver_ssd::SsdNegotiationPolicy::default();
    let input_insets = crate::ssd_input::desired_window_content_insets(&state, w2, policy);
    let (render_insets, _, _) = crate::backend::scene::render_windows::resolve_window_ssd_geometry(
        prepared.colors.ssd_metrics,
        (spec, Some(pending)),
        false,
        host.window_decorations.contains_key(&w2),
    );
    assert_eq!(input_insets, render_insets);
    let bw = prepared.colors.ssd_metrics.border_width(spec.state);
    assert_eq!(input_insets.left, bw);

    let layout = kylver_ssd::compute_titlebar_layout(
        spec.pose.rect.width,
        spec.state,
        &prepared.colors.ssd_metrics,
    );
    let close = layout.close_button.expect("legacy close button");
    let hit = crate::ssd_input::hit_test_windows_ssd(
        &state,
        spec.pose.rect.x + close.x + close.width * 0.5,
        spec.pose.rect.y + close.y + close.height * 0.5,
    );
    assert_eq!(hit, Some((w2, kylver_ssd::SsdHitZone::ButtonClose)));
}

#[test]
fn tiling_border_with_deco_plan_uses_deco_radius_not_ssd_content_radius() {
    let tokens = kylver_tokens::SemanticTokens::dark_default();
    let metrics = kylver_ssd::SsdMetrics::from_tokens(&tokens);
    let spec = kylver_ssd::SsdWindowSpec {
        window_id: WindowId(77),
        title: "Tiled".to_owned(),
        app_id: "foot".to_owned(),
        style: DecorationStyle::TilingBorder,
        state: kylver_ssd::SsdWindowState::Focused,
        is_floating: false,
        is_maximized: false,
        pose: WindowPose::default(),
        tabs: Vec::new(),
        hovered_zone: None,
    };
    let (insets, radii, chrome_insets) =
        crate::backend::scene::render_windows::resolve_window_ssd_geometry(
            metrics,
            (&spec, None),
            false,
            true,
        );
    assert_eq!(
        (insets, radii, chrome_insets),
        (
            kylver_ssd::SsdInsets::ZERO,
            [0.0; 4],
            kylver_ssd::SsdInsets::ZERO
        )
    );
}

#[test]
fn chrome_edges_square_only_adjoining_content_corners_across_styles_and_quads() {
    use crate::backend::scene::render_windows::{
        resolve_window_radii, resolve_window_ssd_geometry,
    };
    use kylver_ssd::SsdInsets;

    let metrics =
        kylver_ssd::SsdMetrics::from_tokens(&kylver_tokens::SemanticTokens::dark_default());
    let pending = crate::backend::scene::types::PendingSsdDraw {
        window_id: WindowId(10),
        start: 0,
        end: 0,
        content_revision: 1,
        draw_border: true,
    };
    let make_spec = |style| kylver_ssd::SsdWindowSpec {
        window_id: WindowId(10),
        title: "Win".to_owned(),
        app_id: "app".to_owned(),
        style,
        state: kylver_ssd::SsdWindowState::Focused,
        is_floating: style == DecorationStyle::FloatingTitlebar,
        is_maximized: false,
        pose: WindowPose::default(),
        tabs: Vec::new(),
        hovered_zone: None,
    };

    for style in [DecorationStyle::FloatingTitlebar, DecorationStyle::TabStrip] {
        let (_, ssd_radii, chrome_insets) =
            resolve_window_ssd_geometry(metrics, (&make_spec(style), Some(&pending)), false, false);
        let r = metrics.content_radius(style, kylver_ssd::SsdWindowState::Focused);
        assert!(r > 0.0);
        let (frame, content) = resolve_window_radii(ssd_radii, [r; 4], chrome_insets);
        assert_eq!(frame, [r; 4], "{style:?} frame keeps rounded corners");
        assert_eq!(
            content,
            [0.0, 0.0, r, r],
            "{style:?} squares TL and TR while keeping BL and BR rounded"
        );
    }

    let (_, tiling_radii, tiling_chrome) = resolve_window_ssd_geometry(
        metrics,
        (&make_spec(DecorationStyle::TilingBorder), Some(&pending)),
        false,
        false,
    );
    assert_eq!(tiling_chrome, SsdInsets::ZERO);
    let r = metrics.content_radius(
        DecorationStyle::TilingBorder,
        kylver_ssd::SsdWindowState::Focused,
    );
    assert_eq!(
        resolve_window_radii(tiling_radii, [r; 4], tiling_chrome),
        ([r; 4], [r; 4])
    );

    // Detached tab indicators on any edge must not change chrome_insets or square content corners.
    for pos in [
        kylver_core::TabPosition::Top,
        kylver_core::TabPosition::Bottom,
        kylver_core::TabPosition::Left,
        kylver_core::TabPosition::Right,
    ] {
        let _detached = kylver_core::TabStripSpec {
            position: pos,
            place_within_column: false,
            tabs: vec![kylver_core::TabEntrySpec {
                id: WindowId(10),
                active: true,
                urgent: false,
            }],
        };
        let (_, radii, chrome) = resolve_window_ssd_geometry(
            metrics,
            (&make_spec(DecorationStyle::TilingBorder), Some(&pending)),
            false,
            false,
        );
        assert_eq!(chrome, SsdInsets::ZERO, "detached {pos:?} indicator");
        assert_eq!(resolve_window_radii(radii, [r; 4], chrome).1, [r; 4]);
    }

    let content_rect = Rect::new(10.0, 10.0, 200.0, 120.0);
    let pose = screen_pose(content_rect, 1.0);
    let root_buf = pixel_snapping::make_shm_resolved_buffer(1, (200, 120), (200, 120));
    let sub_buf = pixel_snapping::make_shm_resolved_buffer(2, (60, 40), (60, 40));
    let frame_radii = [10.0, 12.0, 14.0, 16.0];
    for (chrome, expected) in [
        (
            SsdInsets {
                top: 24.0,
                ..SsdInsets::ZERO
            },
            [0.0, 0.0, 14.0, 16.0],
        ),
        (
            SsdInsets {
                right: 24.0,
                ..SsdInsets::ZERO
            },
            [10.0, 0.0, 0.0, 16.0],
        ),
        (
            SsdInsets {
                bottom: 24.0,
                ..SsdInsets::ZERO
            },
            [10.0, 12.0, 0.0, 0.0],
        ),
        (
            SsdInsets {
                left: 24.0,
                ..SsdInsets::ZERO
            },
            [0.0, 12.0, 14.0, 0.0],
        ),
        (
            SsdInsets {
                top: 24.0,
                left: 18.0,
                ..SsdInsets::ZERO
            },
            [0.0, 0.0, 14.0, 0.0],
        ),
    ] {
        let (frame, content) = resolve_window_radii([0.0; 4], frame_radii, chrome);
        assert_eq!(frame, frame_radii);
        assert_eq!(content, expected);
        let layout = SurfaceQuadLayout {
            pose: &pose,
            content_rect,
            clipped_content_rect: content_rect,
            content_radii_px: content,
            geo_offset: (0, 0).into(),
            anchor_offset: (0.0, 0.0),
            px_per_logical: (1.0, 1.0),
            snap_pixel_grid: false,
        };
        let root_quad = build_root_surface_quad(&layout, &root_buf).expect("root quad");
        let sub_quad =
            build_subsurface_quad(&layout, &sub_buf, (0, 0).into()).expect("subsurface quad");
        let expected_clip = Some(RoundedClipRect::with_radii(content_rect, expected));
        assert_eq!(root_quad.clip_rect, expected_clip);
        assert_eq!(sub_quad.clip_rect, expected_clip);
    }
}

#[test]
fn floating_titlebar_squares_content_and_blur_while_modal_scrim_keeps_frame_radii() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("display");
    let store = ThemeStore::load_from_paths(None, None);
    let mut tokens = kylver_tokens::presets::catppuccin_mocha();
    tokens.transparency.enabled = Some(true);
    tokens.transparency.frosted_glass = true;
    tokens.transparency.backdrop_blur = 12.0;
    tokens.transparency.surface_opacity = 0.85;
    let _ = store.replace(tokens);
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-floating-modal-corners".to_owned(),
        Size::new(1280, 720),
        true,
        Some(&layouts_dir),
        None,
        Some("kylver.floating"),
        store,
    )
    .expect("init KylverState");
    state.set_rules_store(kylver_tokens::WindowRuleStore::in_memory(vec![
        kylver_tokens::WindowRule {
            filename: "float-blur.toml".to_owned(),
            path: std::path::PathBuf::from("/mem/float-blur.toml"),
            layer: kylver_tokens::RuleSourceLayer::User,
            config: kylver_tokens::WindowRuleConfig {
                rule: kylver_tokens::RuleMeta {
                    id: "float-blur".to_owned(),
                    label: "float-blur".to_owned(),
                    enabled: true,
                    priority: 0,
                },
                matcher: kylver_tokens::WindowRuleMatch {
                    modal: Some(false),
                    ..kylver_tokens::WindowRuleMatch::default()
                },
                placement: None,
                transparency: Some(kylver_tokens::TransparencyRuleSection {
                    mode: Some(kylver_tokens::TransparencyMode::Compositor),
                    opacity: Some(0.85),
                    unfocused_multiplier: Some(1.0),
                    blur: Some(true),
                    fullscreen_exempt: true,
                }),
                hdr: None,
            },
        },
    ]));

    let (_pair, w1, w2) = spawn_two_shm_windows(&mut display, &mut state);
    state.dispatch(Action::SetFloatingRect {
        id: w2,
        rect: Rect::new(120.0, 90.0, 420.0, 300.0),
    });
    state.headless_mode = true;
    state.headless_modal_parents.insert(w1, w2);
    state.modal_windows.insert(w1);
    assert!(state.has_active_modal_child(w2));
    settle_16ms(&mut state, 200);

    let enc =
        panel_host
            .context()
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("test-floating-modal-corners"),
            });
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (1280, 720));
    let (prepared, enc) = host
        .prepare_frame_scene(
            &mut state,
            &mut panel_host,
            (enc, spec, StageBRenderOptions::default(), false),
        )
        .expect("prepare_frame_scene");
    let ctx = panel_host.context();
    ctx.queue().submit(std::iter::once(enc.finish()));
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });

    let ov_ctx = build_overview_emit_ctx(&host, &state, &prepared, false);
    let win_ctx = build_window_emit_ctx(&host, (&state, &panel_host), &prepared, &ov_ctx, &[]);
    let deco_gens: Vec<(u64, u64)> = host.deco_view_ids.values().copied().collect();
    let panel_ctx = host.build_panel_layer_plan_ctx(
        &panel_host,
        &prepared,
        (wgpu::TextureFormat::Bgra8UnormSrgb, &deco_gens, None, true),
    );
    let mut items = Vec::new();
    let mut backdrops = Vec::new();
    let _ = emit_managed_windows_layer(
        None,
        &mut items,
        &win_ctx,
        &prepared.ordered_windows,
        &panel_ctx,
        &mut backdrops,
    );

    let (ssd_spec, pending) = prepared.window_ssd_specs.get(&w2).expect("w2 ssd spec");
    assert_eq!(ssd_spec.style, DecorationStyle::FloatingTitlebar);
    let pending = pending.as_ref().expect("floating titlebar pending draw");
    let expected_r = if pending.draw_border {
        prepared
            .colors
            .ssd_metrics
            .content_radius(ssd_spec.style, ssd_spec.state)
    } else {
        prepared.colors.ssd_metrics.outer_radius
    };
    assert!(expected_r > 0.0);

    let w2_content = (if pending.draw_border {
        prepared.colors.ssd_metrics
    } else {
        prepared.colors.ssd_metrics.without_border()
    })
    .insets(ssd_spec.style, ssd_spec.state)
    .content_rect(ssd_spec.pose.rect);
    let w2_content_clip = items
        .iter()
        .find_map(|item| match item {
            SceneItem::TexturedQuad {
                texture: SceneTextureKey::ShmBuffer(_),
                quad,
            } => quad.clip_rect.filter(|c| {
                (c.rect.x - w2_content.x).abs() <= 1.0 && (c.rect.y - w2_content.y).abs() <= 1.0
            }),
            _ => None,
        })
        .expect("w2 window surface clip");
    assert_eq!(
        w2_content_clip.corner_radii_px,
        [0.0, 0.0, expected_r, expected_r]
    );

    let scrim = items
        .iter()
        .find_map(|item| match item {
            SceneItem::SolidRect {
                corner_radius_px,
                color,
                clip_rect,
                ..
            } if *color == crate::backend::scene::types::MODAL_PARENT_SCRIM_COLOR => {
                Some((*corner_radius_px, *clip_rect))
            }
            _ => None,
        })
        .expect("modal parent scrim");
    assert!(
        scrim.0 == expected_r
            || scrim
                .1
                .is_some_and(|c| c.corner_radii_px == [expected_r; 4]),
        "modal scrim must keep unsquared outer frame radii, got {scrim:?}"
    );

    let w2_backdrop = backdrops
        .iter()
        .find(|b| {
            b.cache_key.panel_id == crate::backend::scene::types::window_backdrop_panel_id(w2)
        })
        .expect("w2 floating backdrop blur");
    assert_eq!(
        w2_backdrop.phys_region.corner_radii_px,
        [0.0, 0.0, expected_r, expected_r]
    );
}
