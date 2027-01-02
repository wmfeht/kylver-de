// SPDX-License-Identifier: MIT

use kylver_core::{CloseOverviewMode, OutputCoreState, OutputInsets, OverviewItemId, reduce};
use kylver_gpu::wgpu;
use kylver_protocol::ipc::AppCatalogWireEntry;

use super::*;

fn init_overview_host_pair() -> Option<(MemfdPanelHost, StageBSceneHost)> {
    let ctx = VulkanHostContext::new_headless_fallback().ok()?;
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    Some((panel_host, host))
}

fn sync_decos(host: &mut StageBSceneHost, panel_host: &MemfdPanelHost, state: &mut KylverState) {
    let _ =
        host.sync_window_decorations(panel_host.context(), panel_host.context_generation(), state);
}

fn make_ghost_entry(
    id: (&str, &str, &str),
    icon_path: &std::path::Path,
    pinned: bool,
    recent_rank: u32,
) -> AppCatalogWireEntry {
    let (desktop_id, name, app_id) = id;
    AppCatalogWireEntry {
        desktop_id: desktop_id.to_owned(),
        name: name.to_owned(),
        generic_name: "Photo Editor".to_owned(),
        app_id: app_id.to_owned(),
        keywords: vec!["photo".to_owned()],
        exec_basename: app_id.to_owned(),
        icon_name: app_id.to_owned(),
        icon_path: Some(icon_path.to_string_lossy().into_owned()),
        pinned,
        recent_rank,
        exec_argv: vec![app_id.to_owned()],
        terminal: false,
    }
}

fn assert_no_overview_gpu_surfaces(host: &StageBSceneHost) {
    assert!(
        !host.deco_view_ids.keys().any(|id| matches!(
            id,
            DecorationSurfaceId::OverviewGhostCard(_)
                | DecorationSurfaceId::OverviewCardFrame(_)
                | DecorationSurfaceId::OverviewSectionHeader(_)
                | DecorationSurfaceId::OverviewFilterBar
                | DecorationSurfaceId::OverviewEmptyState
                | DecorationSurfaceId::OverviewTargetStrip
        )),
        "all overview GPU surfaces must be evicted when overview closes"
    );
}

fn render_overview_target_rgba(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    spec: OutputRenderTargetSpec,
    include_cursor: bool,
) -> Vec<u8> {
    let (host, state, panel_host) = hosts;
    let (w, h) = spec.physical_size;
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    let (tex, view) = create_offscreen_target(panel_host.context(), w, h, usage);
    host.render_output_frame_into_view(
        state,
        panel_host,
        &view,
        Some(&tex),
        wgpu::TextureFormat::Rgba8Unorm,
        spec,
        StageBRenderOptions {
            include_cursor,
            ..StageBRenderOptions::display()
        },
    )
    .expect("render overview target");
    readback_texture_rgba(panel_host.context(), &tex, w, h).expect("readback overview target")
}

fn setup_multi_output_overview_state(display: &Display<KylverState>) -> (KylverState, OutputId) {
    let mut white_tokens = SemanticTokens::dark_default();
    white_tokens.surface.base = Rgba::from_rgb8(240, 240, 240);
    white_tokens.wallpaper = None;
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-overview-v2-multi-output-test".to_owned(),
        Size::new(1280, 960),
        true,
        None,
        None,
        None,
        kylver_tokens::ThemeStore::new(white_tokens),
    )
    .expect("init KylverState");

    let secondary_id = OutputId(2);
    let _ = reduce(
        &mut state.core,
        Action::OutputAdded(OutputCoreState {
            id: secondary_id,
            name: "DP-2".to_owned(),
            logical_rect: Rect::new(1280.0, 0.0, 640.0, 480.0),
            scale_120: 120,
            transform: 0,
            insets: OutputInsets::default(),
            active_workspace: 2,
            prev_workspace: 2,
            mirror_of: None,
            enabled: true,
        }),
    );
    let _ = reduce(
        &mut state.core,
        Action::FocusOutput {
            id: OutputId::DEFAULT,
        },
    );
    (state, secondary_id)
}

fn verify_frameless_window_previews(host: &StageBSceneHost) {
    assert_eq!(
        (
            host.overview_section_plans.len(),
            host.overview_card_plans.len()
        ),
        (3, 5)
    );
    assert!(host.overview_card_plans.iter().all(|p| p.frame.is_none()));
    assert!(host.overview_card_plans[0].label.is_some());
    assert!(
        !host
            .deco_view_ids
            .keys()
            .any(|id| matches!(id, DecorationSurfaceId::OverviewCardFrame(_)))
    );
}

fn verify_secondary_output_desktop_pose(
    state: &KylverState,
    secondary_id: OutputId,
    w_sec: WindowId,
    w_sec_desktop_pose: &WindowPose,
) {
    let mut sec_visible = Vec::new();
    let mut sec_seen = HashSet::new();
    collect_visible_windows_for_output_into(
        state,
        VisibleWindowQuery {
            output_id: secondary_id,
            target_workspace: 2,
            logical_origin: (1280.0, 0.0),
            only_window: None,
        },
        &mut sec_visible,
        &mut sec_seen,
    );
    assert!(sec_visible.iter().all(|w| !w.in_overview));
    let sec_win = sec_visible
        .iter()
        .find(|w| w.id == w_sec)
        .expect("secondary output must keep rendering its active WS 2 window during overview");
    assert!((sec_win.pose.scale - 1.0).abs() < 1e-3);
    let expected_local_x = w_sec_desktop_pose.rect.x - 1280.0;
    assert!(
        (sec_win.pose.rect.x - expected_local_x).abs() < 1.0
            && (sec_win.pose.rect.width - w_sec_desktop_pose.rect.width).abs() < 1.0
            && (sec_win.pose.rect.height - w_sec_desktop_pose.rect.height).abs() < 1.0,
        "secondary output window must render at preserved desktop rect, got {:?}",
        sec_win.pose.rect
    );
}

fn assert_overview_closed_cleanly(
    host: &mut StageBSceneHost,
    panel_host: &MemfdPanelHost,
    state: &mut KylverState,
) {
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    state.reconciler.reconcile(&state.core, 0.016);
    sync_decos(host, panel_host, state);
    assert_eq!(
        (
            host.overview_section_plans.is_empty(),
            host.overview_card_plans.is_empty(),
            host.overview_filter_bar.is_none(),
            host.overview_empty_state.is_none(),
        ),
        (true, true, true, true)
    );
    assert_no_overview_gpu_surfaces(host);
}

#[test]
fn overview_v2_chrome_multi_output_gating_and_cleanup_on_close() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_overview_host_pair() else {
        return;
    };
    let display = Display::<KylverState>::new().expect("display");
    let (mut state, secondary_id) = setup_multi_output_overview_state(&display);

    state.dispatch(Action::OpenOverview);
    state.reconciler.reconcile(&state.core, 0.016);
    sync_decos(&mut host, &panel_host, &mut state);
    assert_eq!(
        (
            host.overview_section_plans.len(),
            host.overview_section_plans[0].header.is_some(),
            host.overview_section_plans[0].empty_hint.is_some(),
            host.overview_empty_state.is_none(),
        ),
        (1, true, true, true)
    );

    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    let [w1, w2, w3, w4, w_sec] = std::array::from_fn(|_| state.core.allocate_window_id());
    for id in [w1, w2, w3, w4, w_sec] {
        state.dispatch(Action::WindowAdded { id });
    }
    state.dispatch(Action::MoveWindowToOutput {
        window: w_sec,
        output: secondary_id,
    });
    state.dispatch(Action::FocusOutput {
        id: OutputId::DEFAULT,
    });
    let w_sec_desktop_pose = state
        .core
        .window(w_sec)
        .expect("w_sec")
        .desired_pose
        .clone();
    assert!(w_sec_desktop_pose.rect.x >= 1280.0);
    state.dispatch(Action::StashWindow(w4));
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectWindow(w1));
    state.reconciler.reconcile(&state.core, 0.016);
    sync_decos(&mut host, &panel_host, &mut state);
    verify_frameless_window_previews(&host);

    let focused_rgba = render_overview_target_rgba(
        (&mut host, &mut state, &mut panel_host),
        OutputRenderTargetSpec::unscaled(OutputId::DEFAULT, (1280, 960)),
        false,
    );
    assert!(pixel_at(&focused_rgba, 1280, 4, 4)[0] < 185);
    let sec_spec = OutputRenderTargetSpec {
        output_id: secondary_id,
        logical_rect: Rect::new(1280.0, 0.0, 640.0, 480.0),
        physical_size: (640, 480),
        scale: 1.0,
        transform: OutputTransform::Normal,
        mirror_source: None,
        color_matrix: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    };
    let sec_rgba =
        render_overview_target_rgba((&mut host, &mut state, &mut panel_host), sec_spec, false);
    let sec_corner = pixel_at(&sec_rgba, 640, 4, 4);
    assert!(sec_corner[0] >= 235 && sec_corner[1] >= 235 && sec_corner[2] >= 235);
    verify_secondary_output_desktop_pose(&state, secondary_id, w_sec, &w_sec_desktop_pose);
    assert_overview_closed_cleanly(&mut host, &panel_host, &mut state);
}

fn add_labeled_window(state: &mut KylverState, app_id: &str, title: &str) -> WindowId {
    let id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id });
    state.dispatch(Action::WindowMetadataChanged {
        id,
        app_id: app_id.to_owned(),
        title: title.to_owned(),
    });
    id
}

#[test]
fn off_workspace_and_stashed_cards_receive_labels_on_frame_zero_fade_in() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut host)) = init_overview_host_pair() else {
        return;
    };
    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-overview-fadein-label-test".to_owned(),
        Size::new(1280, 2200),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let _w_ws1 = add_labeled_window(&mut state, "foot", "WS1 Terminal");
    state.dispatch(Action::SwitchWorkspace(2));
    let w_ws2 = add_labeled_window(&mut state, "firefox", "WS2 Browser");
    let minimized = add_labeled_window(&mut state, "notes", "Minimized Notes");
    state.dispatch(Action::SetMinimized {
        id: minimized,
        minimized: true,
    });
    let w_stash = add_labeled_window(&mut state, "discord", "Stashed Chat");
    state.dispatch(Action::StashWindow(w_stash));
    state.dispatch(Action::SwitchWorkspace(1));
    state.reconciler.reconcile(&state.core, 0.016);

    state.dispatch(Action::OpenOverview);
    state.reconciler.reconcile(&state.core, 0.001);
    let vis = state.reconciler.visible_windows(&state.core);
    let ws2_op0 = vis
        .iter()
        .find(|e| e.id == w_ws2)
        .expect("w_ws2")
        .pose
        .opacity;
    let stash_op0 = vis
        .iter()
        .find(|e| e.id == w_stash)
        .expect("w_stash")
        .pose
        .opacity;
    assert!(ws2_op0 <= 0.01 && stash_op0 <= 0.01);

    sync_decos(&mut host, &panel_host, &mut state);
    for id in [w_ws2, w_stash, minimized] {
        assert!(
            host.window_decorations
                .get(&id)
                .and_then(|p| p.label)
                .is_some()
        );
    }
    assert!(host.overview_card_plans.iter().all(|p| p.label.is_some()));

    for _ in 0..30 {
        state.reconciler.reconcile(&state.core, 0.016);
    }
    sync_decos(&mut host, &panel_host, &mut state);
    for window_id in [w_ws2, w_stash, minimized] {
        assert!(host.has_decoration_backing(DecorationSurfaceId::WindowLabel { window_id }));
    }
}

fn verify_ghost_icon_cache_lru_cap(
    host: &mut StageBSceneHost,
    ctx: &VulkanHostContext,
    dir: &std::path::Path,
) {
    let mut total_evicted = 0_usize;
    for i in 0..20_u32 {
        let p = dir.join(format!("lru-{i}.png"));
        let tile = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 200, 100, 255]));
        tile.save(&p).expect("save lru png");
        let (loaded, evicted) = host.ghost_icon_cache.get_or_load(
            ctx,
            &p.to_string_lossy(),
            &mut host.next_deco_view_id,
        );
        assert!(loaded.is_some());
        total_evicted += evicted.len();
        assert!(host.ghost_icon_cache.len() <= MAX_GHOST_ICON_CACHE_ENTRIES);
    }
    assert!(
        total_evicted > 0,
        "expected LRU evictions beyond 16 entries"
    );
}

fn setup_ghost_card_catalog(state: &mut KylverState, dir: &std::path::Path) {
    let (png_path, svg_path, missing_path) = (
        dir.join("gimp.png"),
        dir.join("inkscape.svg"),
        dir.join("missing.png"),
    );
    image::RgbaImage::from_pixel(32, 32, image::Rgba([255, 0, 220, 255]))
        .save(&png_path)
        .expect("save test png");
    std::fs::write(&svg_path, "<svg xmlns=\"http://www.w3.org/2000/svg\"/>").expect("write svg");
    state.on_shell_app_catalog_sync(vec![
        make_ghost_entry(("org.gimp.GIMP", "GIMP Photo", "gimp"), &png_path, true, 5),
        make_ghost_entry(
            ("org.inkscape.Photo", "Inkscape Photo", "inkscape"),
            &svg_path,
            false,
            2,
        ),
        make_ghost_entry(
            ("org.missing.Photo", "Missing Photo", "missing-photo"),
            &missing_path,
            false,
            1,
        ),
    ]);
}

#[test]
fn overview_ghost_cards_render_png_icon_vector_fallback_lru_cap_and_evict_on_close() {
    let _gpu = scene_gpu_guard();
    let Some((mut panel_host, mut host)) = init_overview_host_pair() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-ghost-scene-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    setup_ghost_card_catalog(&mut state, dir.path());

    state.dispatch(Action::SwitchWorkspace(2));
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("photo".to_owned()));
    state.reconciler.reconcile(&state.core, 0.016);
    assert_eq!(state.core.overview().cards.len(), 3);
    assert!(
        state
            .core
            .overview()
            .cards
            .iter()
            .all(|c| matches!(c.item, OverviewItemId::GhostApp(_)))
    );

    sync_decos(&mut host, &panel_host, &mut state);
    assert_eq!(
        (
            host.overview_card_plans.len(),
            host.overview_card_plans[0].ghost_icon_view.is_some(),
            host.overview_card_plans[1].ghost_icon_view.is_none(),
            host.overview_card_plans[2].ghost_icon_view.is_none(),
            host.ghost_icon_cache.len(),
            host.ghost_icon_cache.loaded_count(),
        ),
        (3, true, true, true, 3, 1)
    );
    for plan in &host.overview_card_plans {
        assert!(matches!(
            plan.frame,
            Some((DecorationSurfaceId::OverviewGhostCard(_), ..))
        ));
        assert!(matches!(
            plan.label,
            Some((DecorationSurfaceId::OverviewGhostCard(_), ..))
        ));
    }

    let rgba = render_overview_target_rgba(
        (&mut host, &mut state, &mut panel_host),
        OutputRenderTargetSpec::unscaled(OutputId::DEFAULT, (1280, 720)),
        true,
    );
    let (scroll_x, scroll_y) = state.reconciler.overview_scroll_offset();
    let card0 = &state.core.overview().cards[0];
    let cx = (card0.visual_rect.x - scroll_x + card0.visual_rect.width * 0.5).round() as u32;
    let cy = (card0.visual_rect.y - scroll_y + card0.visual_rect.height * 0.5).round() as u32;
    let center_px = pixel_at(&rgba, 1280, cx, cy);
    assert!(center_px[0] >= 230 && center_px[1] <= 30 && center_px[2] >= 195);

    verify_ghost_icon_cache_lru_cap(&mut host, panel_host.context(), dir.path());
    assert_overview_closed_cleanly(&mut host, &panel_host, &mut state);
}

#[test]
fn decode_png_icon_file_rejects_oversized_ihdr_png_bomb_before_pixel_allocation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bomb_path = dir.path().join("bomb-4096.png");
    let huge = image::RgbaImage::from_pixel(4096, 4096, image::Rgba([0, 0, 0, 255]));
    huge.save(&bomb_path).expect("save 4096x4096 png");
    let on_disk_len = std::fs::metadata(&bomb_path).expect("meta").len();
    assert!(
        on_disk_len < MAX_GHOST_ICON_FILE_BYTES,
        "test fixture must be < 2 MiB on disk to exercise IHDR/Limits rejection (got {on_disk_len} bytes)"
    );
    assert!(
        decode_png_icon_file(&bomb_path).is_none(),
        "decode_png_icon_file must reject 4096x4096 PNG via image::Limits before pixel allocation"
    );
}

fn sync_snapped_decos(
    host: &mut StageBSceneHost,
    panel_host: &MemfdPanelHost,
    state: &mut KylverState,
) {
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 0.016, false);
    sync_decos(host, panel_host, state);
}

fn strip_test_state(name: &str) -> (Display<KylverState>, KylverState) {
    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        name.to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("state");
    state.dispatch(Action::SetTopInset(32));
    (display, state)
}

fn add_titled_window(state: &mut KylverState, app: &str, title: &str) -> WindowId {
    let id = state.core.allocate_window_id();
    state.dispatch(Action::WindowAdded { id });
    state.dispatch(Action::WindowMetadataChanged {
        id,
        app_id: app.to_owned(),
        title: title.to_owned(),
    });
    id
}

fn assert_strip_toggles_across_scroll(
    scene: (&mut StageBSceneHost, &MemfdPanelHost, &mut KylverState),
    step: (Action, WindowId, kylver_core::OverviewTargetAction),
) {
    let (host, panel_host, state) = scene;
    let (scroll_action, hovered, reveal) = step;
    sync_snapped_decos(host, panel_host, state);
    assert!(host.overview_target_strip.is_none());

    state.dispatch(scroll_action);
    state.dispatch(Action::OverviewHoverWindow(Some(hovered)));
    sync_snapped_decos(host, panel_host, state);
    assert!(matches!(
        host.overview_target_strip,
        Some((DecorationSurfaceId::OverviewTargetStrip, ..))
    ));

    state.dispatch(Action::OverviewRevealSelected(reveal));
    sync_snapped_decos(host, panel_host, state);
    assert!(host.overview_target_strip.is_none());
    assert_overview_closed_cleanly(host, panel_host, state);
}

#[test]
fn overview_target_strip_syncs_only_when_selected_window_leaves_viewport() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut host)) = init_overview_host_pair() else {
        return;
    };
    let (_display, mut state) = strip_test_state("kylver-overview-strip-test");
    let browser = add_titled_window(&mut state, "firefox", "Browser");
    state.dispatch(Action::SwitchWorkspace(2));
    let _ws2 = add_titled_window(&mut state, "foot", "Notes");
    state.dispatch(Action::SwitchWorkspace(1));
    let music = add_titled_window(&mut state, "music", "Music queue");
    state.dispatch(Action::StashWindow(music));
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectWindow(browser));
    assert_strip_toggles_across_scroll(
        (&mut host, &panel_host, &mut state),
        (
            Action::OverviewScrollY(1200.0),
            music,
            kylver_core::OverviewTargetAction::Stash,
        ),
    );
}

#[test]
fn overview_target_strip_syncs_when_filtered_selection_is_panned_out_of_view() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut host)) = init_overview_host_pair() else {
        return;
    };
    let (_display, mut state) = strip_test_state("kylver-overview-strip-filt");
    let terms: Vec<WindowId> = (1..=12)
        .map(|i| add_titled_window(&mut state, "foot", &format!("Project {i}")))
        .collect();
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("foot".to_owned()));
    state.dispatch(Action::OverviewSelectWindow(terms[0]));
    assert_strip_toggles_across_scroll(
        (&mut host, &panel_host, &mut state),
        (
            Action::OverviewPanCamera(4000.0),
            terms[11],
            kylver_core::OverviewTargetAction::Close,
        ),
    );
}

#[test]
fn overview_target_strip_shows_closed_window_notice_until_fresh_selection() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut host)) = init_overview_host_pair() else {
        return;
    };
    let (_display, mut state) = strip_test_state("kylver-overview-closed-notice");
    let gimp = add_titled_window(&mut state, "gimp", "GIMP");
    state.dispatch(Action::SyncAppCatalog(vec![kylver_core::AppCatalogEntry {
        desktop_id: "org.gimp.GIMP".to_owned(),
        name: "GIMP".to_owned(),
        app_id: "gimp".to_owned(),
        exec_basename: "gimp".to_owned(),
        ..kylver_core::AppCatalogEntry::default()
    }]));
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSetFilter("gimp".to_owned()));
    sync_snapped_decos(&mut host, &panel_host, &mut state);
    assert!(host.overview_target_strip.is_none());

    state.dispatch(Action::WindowRemoved { id: gimp });
    sync_snapped_decos(&mut host, &panel_host, &mut state);
    assert!(matches!(
        host.overview_target_strip,
        Some((DecorationSurfaceId::OverviewTargetStrip, ..))
    ));

    state.dispatch(Action::OverviewMoveSelection(
        kylver_core::OverviewDirection::Down,
    ));
    sync_snapped_decos(&mut host, &panel_host, &mut state);
    assert!(host.overview_target_strip.is_none());
    assert_overview_closed_cleanly(&mut host, &panel_host, &mut state);
}

#[test]
fn overview_target_strip_syncs_for_onscreen_selected_stash_window_only() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut host)) = init_overview_host_pair() else {
        return;
    };
    let (_display, mut state) = strip_test_state("kylver-overview-stash-strip");
    let term = add_titled_window(&mut state, "foot", "Terminal");
    let doc = add_titled_window(&mut state, "org.example.doc", "Report");
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectWindow(term));
    sync_snapped_decos(&mut host, &panel_host, &mut state);
    assert!(host.overview_target_strip.is_none());

    state.dispatch(Action::OverviewSelectWindow(doc));
    state.dispatch(Action::ToggleStashSelectedInOverview);
    sync_snapped_decos(&mut host, &panel_host, &mut state);
    assert!(matches!(
        host.overview_target_strip,
        Some((
            DecorationSurfaceId::OverviewTargetStrip,
            _,
            kylver_ssd::OVERVIEW_STASH_TARGET_STRIP_HEIGHT,
            _,
            _,
        ))
    ));

    state.dispatch(Action::OverviewSelectWindow(term));
    sync_snapped_decos(&mut host, &panel_host, &mut state);
    assert!(host.overview_target_strip.is_none());
    assert_overview_closed_cleanly(&mut host, &panel_host, &mut state);
}

#[test]
fn empty_preview_hint_kind_and_section_hash_track_confirmability() {
    use super::super::decorations::compute_overview_sections_hash;
    use super::super::decorations_overview::overview_empty_hint_kind;
    use kylver_ssd::OverviewEmptyHintKind;

    assert_eq!(
        (
            overview_empty_hint_kind(true, true),
            overview_empty_hint_kind(true, false),
            overview_empty_hint_kind(false, true),
            overview_empty_hint_kind(false, false),
        ),
        (
            OverviewEmptyHintKind::Preview,
            OverviewEmptyHintKind::Workspace,
            OverviewEmptyHintKind::Workspace,
            OverviewEmptyHintKind::Workspace,
        )
    );

    let (_display, mut state) = strip_test_state("kylver-overview-preview-hash");
    let _w1 = add_titled_window(&mut state, "foot", "Origin");
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::SwitchWorkspace(2));
    let sections = &state.core.overview().sections;
    assert_ne!(
        compute_overview_sections_hash(true, sections, true),
        compute_overview_sections_hash(true, sections, false),
    );
}

#[test]
fn empty_preview_hint_redraws_when_selection_blocks_confirm() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut host)) = init_overview_host_pair() else {
        return;
    };
    let (_display, mut state) = strip_test_state("kylver-overview-preview-hint");
    let w1 = add_titled_window(&mut state, "foot", "Origin");
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::SwitchWorkspace(2));
    sync_snapped_decos(&mut host, &panel_host, &mut state);

    let snap = state.theme_store.snapshot();
    let theme_rev = snap.revision ^ state.decoration_registry.revision().rotate_left(32);
    let hint_key = |host: &StageBSceneHost| {
        let Some((DecorationSurfaceId::OverviewSectionHeader(key), width, ..)) =
            host.overview_section_plans[1].empty_hint
        else {
            panic!("expected empty preview hint surface on previewed section");
        };
        (key, width)
    };
    let (preview_key, width) = hint_key(&host);
    assert_eq!(
        preview_key,
        kylver_ssd::overview_empty_hint_cache_key(
            width,
            kylver_ssd::OverviewEmptyHintKind::Preview,
            theme_rev,
        )
    );

    let runs_before = host.deco_sync_full_runs;
    state.dispatch(Action::OverviewSelectWindow(w1));
    sync_snapped_decos(&mut host, &panel_host, &mut state);
    assert!(host.deco_sync_full_runs > runs_before);
    let (blocked_key, blocked_width) = hint_key(&host);
    assert_eq!(
        blocked_key,
        kylver_ssd::overview_empty_hint_cache_key(
            blocked_width,
            kylver_ssd::OverviewEmptyHintKind::Workspace,
            theme_rev,
        )
    );
    assert_ne!(blocked_key, preview_key);
    assert_overview_closed_cleanly(&mut host, &panel_host, &mut state);
}

#[test]
fn window_icon_cache_is_separate_from_ghost_cache_and_evicts_superseded_paths() {
    let _gpu = scene_gpu_guard();
    let Some((panel_host, mut host)) = init_overview_host_pair() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let ctx = panel_host.context();
    host.window_icon_cache.begin_pass();
    let mut paths = Vec::new();
    for i in 0..20 {
        let p = dir.path().join(format!("win-{i}-1.png"));
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([i as u8 * 10, 100, 200, 255]));
        img.save(&p).expect("save icon");
        let s = p.to_string_lossy().into_owned();
        let loaded = host.load_window_icon_for_window(ctx, WindowId(i + 1), Some(&s));
        assert!(loaded.is_some());
        paths.push(s);
    }
    assert_eq!(host.window_icon_cache.loaded_count(), 20);
    assert_eq!(host.ghost_icon_cache.loaded_count(), 0);

    // Updating window 1 to a new icon path evicts its superseded win-0-1.png entry.
    let updated = dir.path().join("win-0-2.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]))
        .save(&updated)
        .expect("save updated");
    let updated_s = updated.to_string_lossy().into_owned();
    assert!(
        host.load_window_icon_for_window(ctx, WindowId(1), Some(&updated_s))
            .is_some()
    );
    assert_eq!(host.window_icon_cache.loaded_count(), 20);
    // Clearing window 1 removes its icon entry immediately.
    assert!(
        host.load_window_icon_for_window(ctx, WindowId(1), None)
            .is_none()
    );
    assert_eq!(host.window_icon_cache.loaded_count(), 19);
    let _ = paths;
}

#[test]
fn minimized_window_renders_only_as_an_overview_card_until_restored() {
    let (_display, mut state) = strip_test_state("kylver-overview-minimized");
    let id = add_titled_window(&mut state, "foot", "Terminal");
    let visible = |state: &mut KylverState| {
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 0.016, false);
        let mut windows = Vec::new();
        collect_visible_windows_for_output_into(
            state,
            VisibleWindowQuery {
                output_id: state.core.focused_output(),
                target_workspace: state.core.active_workspace(),
                logical_origin: (0.0, 0.0),
                only_window: None,
            },
            &mut windows,
            &mut HashSet::new(),
        );
        windows
            .into_iter()
            .map(|w| (w.id, w.in_overview))
            .collect::<Vec<_>>()
    };
    state.dispatch(Action::SetMinimized {
        id,
        minimized: true,
    });
    assert!(visible(&mut state).is_empty());
    state.dispatch(Action::OpenOverview);
    assert_eq!(visible(&mut state), [(id, true)]);
    assert_eq!(
        state.overview_badge_for_window(id).as_deref(),
        Some("Minimized")
    );
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });
    assert!(visible(&mut state).is_empty());
    state.dispatch(Action::OpenOverview);
    state.dispatch(Action::OverviewSelectWindow(id));
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Confirm,
    });
    assert_eq!(visible(&mut state), [(id, false)]);
}
