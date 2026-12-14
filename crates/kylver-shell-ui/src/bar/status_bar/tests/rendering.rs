use super::*;

#[test]
fn cpu_panel_runtime_steps_full_status_bar_into_shm_ring_without_gpu() {
    let mut bar = make_test_bar(1, false, BarBackgroundMode::Glassy);
    let dispatcher = ShellDispatcher::noop();

    assert_eq!(bar.spec().panel_id, "bar:DP-1");
    assert_bar_role(bar.spec());
    assert_eq!(bar.spec().exclusive_zone, Some((BarEdge::Top, 30)));
    assert_eq!(bar.interested_slices(), &STATUS_BAR_SLICES);
    assert_eq!(bar.cpu_runtime().font_smoothing(), FontSmoothing::Off);

    let meta = bar
        .step_frame(0.0, &dispatcher)
        .expect("step status bar frame")
        .expect("initial status bar frame must commit");
    assert!(meta.instance_count > 0, "expected non-empty Rune instances");
    assert!(
        meta.atlas_dirty_y_end > meta.atlas_dirty_y_start,
        "expected non-empty R8 glyph atlas rows"
    );
    assert_glassy_commit(&meta);

    // Verify ShmRingReader reads back valid instances and non-zero R8 glyph atlas coverage.
    let fd = bar
        .cpu_runtime()
        .try_clone_ring_fd()
        .expect("clone ring fd");
    let reader =
        ShmRingReader::from_fd(fd, bar.ring_byte_size() as usize).expect("open ring reader");
    reader
        .layout()
        .validate_commit(&meta)
        .expect("valid commit metadata");

    let mut instances = Vec::new();
    reader
        .read_slot_instances(meta.slot_idx as usize, meta.instance_count, &mut instances)
        .expect("read instances");
    assert!(!instances.is_empty());

    let mut atlas_rows = Vec::new();
    reader
        .read_slot_atlas_rows(
            meta.slot_idx as usize,
            meta.atlas_dirty_y_start,
            meta.atlas_dirty_y_end,
            &mut atlas_rows,
        )
        .expect("read R8 atlas rows");
    assert!(
        atlas_rows.iter().any(|&px| px > 0),
        "expected non-zero R8 glyph coverage in ShmRing"
    );

    // Settle any pending animation frames and verify idle suppression returns None.
    let mut steps = 0;
    while bar.needs_frame() && steps < 60 {
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("settle");
        steps += 1;
    }
    assert!(
        bar.step_frame(1.0 / 60.0, &dispatcher)
            .expect("idle step")
            .is_none(),
        "settled status bar must emit None when idle"
    );
}

fn assert_glassy_commit(meta: &kylver_protocol::shm_ring::FrameCommitMeta) {
    assert!(
        meta.glass.blur_px > 0,
        "Glassy bar must emit non-zero PanelGlassSpec blur_px"
    );
    assert!(meta.glass.opacity_u8 > 0 && meta.glass.opacity_u8 < u8::MAX);
}

#[test]
fn floating_indicator_renders_cleanly_without_layout_chip_or_window_count_pill() {
    let anchors = Arc::new(BarAnchorRegistry::new());
    let output = OutputInfo::new(9, "DP-1", 1440.0, 900.0, 1.0, 60_000);
    let snap = demo_snapshot(1, true, BarBackgroundMode::Opaque);
    let ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        snap,
        Some(output.clone()),
        (1440.0, BAR_HEIGHT),
        1.0,
        true,
    );
    let mut bar = StatusBar::for_output(&output)
        .with_bar_anchors(Arc::clone(&anchors))
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(ctx)
        .expect("create floating-window status bar");
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    settle_layout(&mut bar, &dispatcher);
    assert_removed_pills(&bar);
    assert_removed_anchors(&anchors);

    // Floating indicator badge must be laid out at the start of the right zone.
    let float_anchor = anchors
        .get(Some("DP-1"), Some(9), "bar-floating-indicator")
        .expect("bar-floating-indicator anchor must be recorded");
    assert_eq!(float_anchor.section, BarSection::Right);
    assert_eq!(float_anchor.order, 0);
    assert!(
        float_anchor.rect.width > 10.0 && float_anchor.rect.height > 10.0,
        "floating indicator anchor must have positive dimensions: {:?}",
        float_anchor.rect
    );

    // Clicking the floating badge dispatches ToggleFloat for the focused window (77).
    click_rect_center(&mut bar, "bar-floating-indicator", &dispatcher);
    assert_eq!(next_non_tooltip_action(&rx), ShellAction::ToggleFloat(77));

    assert_vertical_badge(&output, &dispatcher);
    assert_tiled_bar(&dispatcher);
}

fn assert_removed_pills(bar: &TestBar) {
    // Neither layout chip nor window count pill may be present.
    assert!(
        bar.cpu_runtime()
            .runtime()
            .state
            .layout_rect("bar-layout-chip")
            .is_none()
    );
    assert!(
        bar.cpu_runtime()
            .runtime()
            .state
            .layout_rect("bar-window-count")
            .is_none()
    );
}

fn assert_removed_anchors(anchors: &BarAnchorRegistry) {
    assert!(
        anchors
            .get(Some("DP-1"), Some(9), "bar-layout-chip")
            .is_none()
    );
    assert!(
        anchors
            .get(Some("DP-1"), Some(9), "bar-window-count")
            .is_none()
    );
}

fn assert_vertical_badge(output: &OutputInfo, dispatcher: &ShellDispatcher) {
    // Vertical edge with a focused floating window also renders cleanly without panicking.
    let v_snap = demo_snapshot(1, true, BarBackgroundMode::Opaque);
    let v_ctx = SurfaceContext::new(
        bar_panel_id(&output.connector_name),
        v_snap,
        Some(output.clone()),
        (32.0, 900.0),
        1.0,
        true,
    );
    let mut v_bar = StatusBar::for_output(output)
        .with_edge(BarEdge::Left)
        .with_shell_fonts(embedded_shell_fonts())
        .into_rune_component(v_ctx)
        .expect("create vertical floating-window status bar");
    let _ = v_bar.step_frame(0.0, dispatcher).expect("v frame 1");
    v_bar.cpu_runtime_mut().mark_dirty();
    let _ = v_bar.step_frame(1.0 / 60.0, dispatcher).expect("v frame 2");
    assert!(
        v_bar
            .cpu_runtime()
            .runtime()
            .state
            .layout_rect("bar-floating-indicator")
            .is_some(),
        "vertical bar must render floating indicator when focused window is floating"
    );
    assert_removed_pills(&v_bar);
}

fn assert_tiled_bar(dispatcher: &ShellDispatcher) {
    // Non-floating focused window omits bar-floating-indicator as well as the removed pills.
    let mut tiled_bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
    let _ = tiled_bar.step_frame(0.0, dispatcher).expect("t frame 1");
    tiled_bar.cpu_runtime_mut().mark_dirty();
    let _ = tiled_bar
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("t frame 2");
    assert!(
        tiled_bar
            .cpu_runtime()
            .runtime()
            .state
            .layout_rect("bar-floating-indicator")
            .is_none()
    );
    assert_removed_pills(&tiled_bar);
}

#[test]
fn transparent_and_glassy_status_bar_keep_foreground_opaque_and_background_accurate() {
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    // Baseline Opaque bar foreground glyph alphas (primary text like clock/occupied workspace
    // has alpha 1.0, while intentionally muted empty workspace numbers use 0.72).
    let mut opaque_bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
    let _ = opaque_bar
        .step_frame(0.0, &dispatcher)
        .expect("step opaque bar")
        .expect("opaque bar commit");
    let opaque_glyph_alphas = glyph_alphas(opaque_bar.cpu_runtime().instances());
    assert!(
        opaque_glyph_alphas.iter().any(|&a| (a - 1.0).abs() < 1e-4),
        "opaque baseline must include 100% opaque foreground glyphs"
    );

    assert_transparent_bar(&dispatcher, &opaque_glyph_alphas);
    assert_glassy_bar(&dispatcher, &opaque_glyph_alphas);
}

fn glyph_alphas(instances: &[rune::render::Instance]) -> Vec<f32> {
    instances
        .iter()
        .filter(|inst| inst.params[1] == rune::render::KIND_GLYPH)
        .map(|inst| inst.fill[3])
        .collect()
}

fn assert_transparent_bar(dispatcher: &ShellDispatcher, opaque_glyph_alphas: &[f32]) {
    // 1. Transparent bar: glass spec emits blur_px=0, opacity_u8=255; background rect has
    //    alpha == 0 (or is elided by Rune), while EVERY foreground glyph keeps the exact same
    //    full opacity as Opaque (including 100% opaque primary clock/workspace glyphs).
    let mut trans_bar = make_test_bar(1, false, BarBackgroundMode::Transparent);
    let trans_meta = trans_bar
        .step_frame(0.0, dispatcher)
        .expect("step transparent bar")
        .expect("transparent bar commit");
    assert_eq!(trans_meta.glass.blur_px, 0);
    assert_eq!(trans_meta.glass.opacity_u8, u8::MAX);
    assert_transparent_spec(&trans_bar);

    let trans_instances = trans_bar.cpu_runtime().instances();
    let bar_bg_rect = trans_instances.iter().find(|inst| {
        inst.params[1] == rune::render::KIND_RECT
            && inst.rect[2] >= 1400.0
            && inst.rect[3] >= BAR_HEIGHT - 1.0
    });
    if let Some(bg) = bar_bg_rect {
        assert!(
            bg.fill[3] <= f32::EPSILON,
            "transparent bar background rect must have alpha 0, got {}",
            bg.fill[3]
        );
    }
    let trans_glyph_alphas = glyph_alphas(trans_instances);
    assert_eq!(
        trans_glyph_alphas, opaque_glyph_alphas,
        "transparent bar foreground glyph alphas must match opaque baseline without attenuation"
    );
    assert!(
        trans_glyph_alphas.iter().any(|&a| (a - 1.0).abs() < 1e-4),
        "transparent bar must keep primary foreground glyphs 100% opaque (alpha 1.0)"
    );
}

fn assert_transparent_spec(trans_bar: &TestBar) {
    assert_eq!(trans_bar.glass_spec().blur_px, 0);
    assert_eq!(trans_bar.glass_spec().opacity_u8, u8::MAX);
}

fn assert_glassy_bar(dispatcher: &ShellDispatcher, opaque_glyph_alphas: &[f32]) {
    // 2. Glassy bar: glass spec emits blur_px > 0 and 0 < opacity_u8 < 255; background rect
    //    is translucent matching `glass_alpha` (no double attenuation), while EVERY foreground
    //    glyph keeps its exact un-attenuated opacity.
    let mut glassy_bar = make_test_bar(1, false, BarBackgroundMode::Glassy);
    let glassy_meta = glassy_bar
        .step_frame(0.0, dispatcher)
        .expect("step glassy bar")
        .expect("glassy bar commit");
    assert!(glassy_meta.glass.blur_px > 0);
    assert!(glassy_meta.glass.opacity_u8 > 0 && glassy_meta.glass.opacity_u8 < u8::MAX);

    let glassy_instances = glassy_bar.cpu_runtime().instances();
    let glassy_bg = glassy_instances
        .iter()
        .find(|inst| {
            inst.params[1] == rune::render::KIND_RECT
                && inst.rect[2] >= 1400.0
                && inst.rect[3] >= BAR_HEIGHT - 1.0
                && inst.fill[3] > 0.0
        })
        .expect("glassy bar must emit translucent background rect");
    assert!(
        glassy_bg.fill[3] >= 0.40 && glassy_bg.fill[3] <= 0.92,
        "glassy bar background fill must stay translucent in [0.40, 0.92], got {}",
        glassy_bg.fill[3]
    );
    let glassy_glyph_alphas = glyph_alphas(glassy_instances);
    assert_eq!(
        glassy_glyph_alphas, opaque_glyph_alphas,
        "glassy bar foreground glyph alphas must match opaque baseline without attenuation"
    );
}
