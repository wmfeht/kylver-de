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
        let win_ctx =
            build_window_emit_ctx(host, (state, &*panel_host), &prepared, &ov_ctx, &[], None);
        let deco_gens: Vec<(u64, u64)> = host.deco_view_ids.values().copied().collect();
        let panel_ctx = host.build_panel_layer_plan_ctx(
            &*panel_host,
            &prepared,
            (wgpu::TextureFormat::Bgra8UnormSrgb, &deco_gens),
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
    let (fb_insets, _) = crate::backend::scene::render_windows::resolve_window_ssd_geometry(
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
    let (render_insets, _) = crate::backend::scene::render_windows::resolve_window_ssd_geometry(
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
    let (insets, radius) = crate::backend::scene::render_windows::resolve_window_ssd_geometry(
        metrics,
        (&spec, None),
        false,
        true,
    );
    assert_eq!((insets, radius), (kylver_ssd::SsdInsets::ZERO, 0.0));
}

#[test]
fn floating_brushed_metal_emits_ssd_plate_before_overlay_and_border_ring() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_headless_host_pair() else {
        return;
    };
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = make_styled_layout_state(
        &display,
        "kylver-floating-brushed-metal",
        "kylver.floating",
        border_override(
            BorderEdges::All,
            BorderEffect::BrushedMetal,
            BorderPlacement::Outside,
        ),
    );
    let (_pair, _w1, w2) = spawn_two_shm_windows(&mut display, &mut state);
    settle_16ms(&mut state, 200);

    let enc =
        panel_host
            .context()
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("test-brushed-metal-scene"),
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

    let (ssd_spec, pending) = prepared.window_ssd_specs.get(&w2).expect("w2 ssd spec");
    assert_eq!(ssd_spec.style, DecorationStyle::FloatingTitlebar);
    let pending = pending.as_ref().expect("floating chrome");
    assert!(
        pending.transparent_header_bg,
        "brushed metal floating window must request transparent SSD header backing"
    );
    assert!(
        host.window_decorations
            .get(&w2)
            .and_then(|p| p.brushed_metal_border)
            .is_some(),
        "brushed metal border plan must be populated"
    );

    let ov_ctx = build_overview_emit_ctx(&host, &state, &prepared, false);
    let win_ctx =
        build_window_emit_ctx(&host, (&state, &panel_host), &prepared, &ov_ctx, &[], None);
    let deco_gens: Vec<(u64, u64)> = host.deco_view_ids.values().copied().collect();
    let panel_ctx = host.build_panel_layer_plan_ctx(
        &panel_host,
        &prepared,
        (wgpu::TextureFormat::Bgra8UnormSrgb, &deco_gens),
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

    let mut plate_idx = None;
    let mut ssd_idx = None;
    let mut ring_idx = None;
    for (idx, item) in items.iter().enumerate() {
        match item {
            SceneItem::BrushedMetal(draw)
                if draw.kind == kylver_gpu::BrushedMetalKind::SsdPlate
                    && (draw.pose.rect.x - ssd_spec.pose.rect.x).abs() < 1.0 =>
            {
                plate_idx = Some(idx);
            }
            SceneItem::SsdOverlay(draw) if draw.window_id == w2 => {
                ssd_idx = Some(idx);
            }
            SceneItem::BrushedMetal(draw)
                if draw.kind == kylver_gpu::BrushedMetalKind::BorderRing =>
            {
                ring_idx = Some(idx);
            }
            _ => {}
        }
    }
    let (p_i, s_i, r_i) = (
        plate_idx.expect("SsdPlate emitted"),
        ssd_idx.expect("SsdOverlay emitted"),
        ring_idx.expect("BorderRing emitted"),
    );
    assert!(
        p_i < s_i && s_i < r_i,
        "SsdPlate ({p_i}) must render behind SsdOverlay ({s_i}) and BorderRing ({r_i}) on top"
    );
}
