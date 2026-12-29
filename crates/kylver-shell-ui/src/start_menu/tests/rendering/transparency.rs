// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn start_menu_glass_spec_and_panel_fill_reflect_disabled_and_low_medium_high_transparency() {
    let fallback = StartMenu::surface_spec();
    assert!(fallback.glass_blur_px > 0);
    assert!(fallback.glass_opacity_u8 < u8::MAX);

    // 1. Transparency completely disabled -> opaque 255, blur 0, opaque panel & sub-surfaces.
    let mut disabled_tokens = SemanticTokens::dark_default();
    disabled_tokens.transparency.surface_opacity = 1.0;
    disabled_tokens.transparency.raised_opacity = 1.0;
    disabled_tokens.transparency.frosted_glass = false;
    disabled_tokens.transparency.backdrop_blur = 24.0;

    let (disabled_panel, disabled_meta, disabled_look) =
        render_panel_with_tokens(disabled_tokens.clone());
    assert!(!disabled_look.transparency.enabled);
    let opaque = PanelGlassSpec {
        blur_px: 0,
        opacity_u8: 255,
    };
    assert_eq!(
        disabled_panel
            .cpu_runtime()
            .runtime()
            .state
            .glass_spec(&fallback),
        opaque
    );
    assert_eq!(disabled_meta.glass, opaque);
    let disabled_srgb = disabled_panel.cpu_runtime().runtime().srgb_blend();
    let disabled_panel_inst = filled_rect(disabled_panel.cpu_runtime(), "startmenu-panel");
    assert!(
        (disabled_panel_inst.fill[3] - 1.0).abs() < 0.01,
        "disabled transparency must render opaque panel fill, got {:?}",
        disabled_panel_inst.fill
    );
    assert!(approx_rgba(
        disabled_panel_inst.fill,
        expected_premul(
            disabled_look
                .transparency
                .panel_fill(disabled_look.bg_overlay),
            disabled_srgb
        ),
        0.02
    ));

    let disabled_footer_inst = painted_rect(disabled_panel.cpu_runtime(), "startmenu-footer");
    assert!(
        (disabled_footer_inst.fill[3] - 1.0).abs() < 0.01,
        "disabled transparency must keep opaque omacast footer, got {:?}",
        disabled_footer_inst.fill
    );

    // 2. Low, medium, and high opacity with frosted glass blur both ON and OFF.
    for frosted in [false, true] {
        check_opacity_levels(frosted, disabled_panel_inst.fill[3]);
    }
}

fn check_opacity_levels(frosted: bool, opaque_alpha: f32) {
    let mut prev_panel_alpha = 0.0_f32;
    for (level, expected_u8) in [(0.25_f32, 64_u8), (0.55_f32, 140_u8), (0.90_f32, 230_u8)] {
        let mut tokens = SemanticTokens::dark_default();
        tokens.transparency.surface_opacity = level;
        tokens.transparency.raised_opacity = 0.96;
        tokens.transparency.frosted_glass = frosted;
        tokens.transparency.backdrop_blur = 24.0;

        let (panel, meta, look) = render_panel_with_tokens(tokens);
        let expected_blur = if frosted { 24 } else { 0 };
        assert_eq!(
            meta.glass,
            PanelGlassSpec {
                blur_px: expected_blur,
                opacity_u8: expected_u8,
            },
            "frosted={frosted} level={level} glass_spec mismatch"
        );

        let srgb = panel.cpu_runtime().runtime().srgb_blend();
        let inst = filled_rect(panel.cpu_runtime(), "startmenu-panel");
        let expected_fill = expected_premul(look.transparency.panel_fill(look.bg_overlay), srgb);
        assert!(
            approx_rgba(inst.fill, expected_fill, 0.02),
            "frosted={frosted} level={level}: panel fill {:?} != expected {:?}",
            inst.fill,
            expected_fill
        );
        assert!(
            inst.fill[3] > prev_panel_alpha,
            "panel alpha must increase monotonically: level={level}, prev={prev_panel_alpha}, cur={}",
            inst.fill[3]
        );
        prev_panel_alpha = inst.fill[3];
    }
    assert!(
        prev_panel_alpha < opaque_alpha,
        "enabled translucent alpha ({prev_panel_alpha}) must stay below disabled opaque alpha ({})",
        opaque_alpha
    );
}

#[test]
fn start_menu_subregions_preserve_transparency_without_opaque_fills() {
    // Low surface_opacity with high raised_opacity verifies no sub-region paints an opaque
    // 0.96 / 1.0 rectangle over a translucent Start Menu card.
    let mut tokens = SemanticTokens::dark_default();
    tokens.transparency.surface_opacity = 0.30;
    tokens.transparency.raised_opacity = 0.96;
    tokens.transparency.frosted_glass = true;
    tokens.transparency.backdrop_blur = 20.0;

    let (mut panel, meta, look) = render_panel_with_tokens(tokens.clone());
    assert_eq!(meta.glass.blur_px, 20);
    assert_eq!(meta.glass.opacity_u8, 77);
    check_translucent_controls(panel.cpu_runtime(), &look);
    check_context_popup(&mut panel);

    let footer_inst = painted_rect(panel.cpu_runtime(), "startmenu-footer");
    let srgb = panel.cpu_runtime().runtime().srgb_blend();
    assert!(
        footer_inst.fill[3] < 0.20,
        "Omacast footer must stay softly translucent rather than opaque layer_01, got {}",
        footer_inst.fill[3]
    );
    assert!(approx_rgba(
        footer_inst.fill,
        expected_premul(view::omacast_footer_fill(&look), srgb),
        0.02
    ));

    check_component_surfaces(tokens, look);
}

fn check_translucent_controls(rt: &CpuPanelRuntime<StartMenuState>, _look: &KylverLook) {
    let panel_inst = filled_rect(rt, "startmenu-panel");
    assert!(
        panel_inst.fill[3] < 0.35,
        "panel must be translucent at 0.30 opacity, got {}",
        panel_inst.fill[3]
    );

    let lock_rect = presented(rt, LOCK_BUTTON_KEY);
    assert!(
        rt.instances()
            .iter()
            .filter(|inst| inst.params[1] == 0.0 && same_rect(inst.rect, lock_rect))
            .all(|inst| inst.fill[3] < 0.30),
        "Lock footer button must stay transparent or translucent at rest"
    );
}

fn context_menu_popup_alpha(panel: &mut RunePanelComponent<StartMenuState>) -> f32 {
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.cpu_runtime_mut().update_state(|s, _tx| {
        s.open_context_menu(ContextMenuState {
            item_id: "apps.foot".to_owned(),
            label: "Foot Terminal".to_owned(),
            is_container: false,
            origin: ContextMenuOrigin::PinnedTile { index: 0 },
            point: PointerPress { x: 860.0, y: 260.0 },
        });
        true
    });
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let _ = panel
        .step_frame(FRAME, &dispatcher)
        .expect("step frame with context menu");
    let ctx_item_rect = presented(panel.cpu_runtime(), "ctx-launch");
    // Find the popup card container rect enclosing `ctx-launch` (larger than the item, smaller
    // than the Start Menu panel).
    panel
        .cpu_runtime()
        .instances()
        .iter()
        .copied()
        .rfind(|inst| {
            inst.params[1] == 0.0
                && inst.fill[3] > 0.0
                && inst.rect[0] <= ctx_item_rect[0] + 1.0
                && inst.rect[1] <= ctx_item_rect[1] + 1.0
                && inst.rect[0] + inst.rect[2] >= ctx_item_rect[0] + ctx_item_rect[2] - 1.0
                && inst.rect[1] + inst.rect[3] >= ctx_item_rect[1] + ctx_item_rect[3] - 1.0
                && inst.rect[2] < 400.0
                && inst.rect[3] > ctx_item_rect[3] + 8.0
        })
        .expect("context menu popup surface rect")
        .fill[3]
}

fn check_context_popup(panel: &mut RunePanelComponent<StartMenuState>) {
    // Open right-click context menu on a pinned tile and verify its popup backdrop stays
    // translucent (capped at overlay_opacity) rather than painting an opaque surface.
    let alpha = context_menu_popup_alpha(panel);
    assert!(
        alpha <= 0.35,
        "context menu popup must inherit transparency cap, got {alpha}"
    );
}

fn check_component_surfaces(tokens: SemanticTokens, omacast_look: KylverLook) {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    snap.theme.tokens = tokens;
    snap.theme.revision = 5;
    let ctx = context(snap, true);
    let (tx_c, _rx_c) = mpsc::channel();
    let disp_c = ShellDispatcher::from_mpsc(tx_c);
    let comp = StartMenu::from_state(StartMenuState::new(
        omacast_look,
        fixture_launcher(),
        LauncherConfig::default(),
    ));
    let rt = render_component(comp, ctx, disp_c);
    let comp_panel_inst = filled_rect(&rt, "startmenu-panel");
    assert!(
        comp_panel_inst.fill[3] < 0.35,
        "component_view panel must be translucent, got {}",
        comp_panel_inst.fill[3]
    );
    let comp_footer_inst = painted_rect(&rt, "startmenu-footer");
    assert!(
        comp_footer_inst.fill[3] < 0.20,
        "component_view omacast footer must stay translucent, got {}",
        comp_footer_inst.fill[3]
    );
}

fn translucent_tokens() -> SemanticTokens {
    let mut tokens = SemanticTokens::dark_default();
    tokens.transparency.surface_opacity = 0.45;
    tokens.transparency.raised_opacity = 0.60;
    tokens.transparency.frosted_glass = true;
    tokens.transparency.backdrop_blur = 20.0;
    tokens
}

fn render_panel_with_launcher_transparency(
    tokens: SemanticTokens,
    launcher_transparency: bool,
) -> (
    RunePanelComponent<StartMenuState>,
    kylver_protocol::shm_ring::FrameCommitMeta,
) {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    snap.theme.tokens = tokens;
    snap.theme.revision = 5;
    snap.config.launcher.transparency = launcher_transparency;
    let mut panel = StartMenu::from_snapshot(&snap)
        .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
        .into_rune_panel()
        .expect("create start menu rune panel");
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport(VIEWPORT, 1.0);
    panel.set_visible(true);
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let meta = panel
        .step_frame(0.0, &dispatcher)
        .expect("step frame")
        .expect("frame commit");
    (panel, meta)
}

#[test]
fn launcher_transparency_toggle_overrides_global_appearance_transparency_and_blur() {
    let tokens = translucent_tokens();
    let (on_panel, on_meta) = render_panel_with_launcher_transparency(tokens.clone(), true);
    assert_eq!(on_meta.glass.blur_px, 20);
    assert_eq!(on_meta.glass.opacity_u8, 115);
    assert!(
        on_panel.blur_rect().is_some(),
        "launcher.transparency = true must emit blur_rect when global frost is on"
    );
    let on_panel_inst = filled_rect(on_panel.cpu_runtime(), "startmenu-panel");
    let on_footer_inst = painted_rect(on_panel.cpu_runtime(), "startmenu-footer");
    assert!(on_panel_inst.fill[3] < 0.50);
    assert!(on_footer_inst.fill[3] < 0.30);

    let (off_panel, off_meta) = render_panel_with_launcher_transparency(tokens.clone(), false);
    assert_eq!(
        off_meta.glass,
        PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 255,
        }
    );
    assert_eq!(
        off_panel.blur_rect(),
        None,
        "launcher.transparency = false must emit no blur_rect"
    );
    assert_opaque_start_menu_surfaces(off_panel.cpu_runtime());
    assert_opaque_tooltip_and_customize_dialog(tokens.clone());
    assert_opaque_context_menu(tokens.clone());
    assert_opaque_component_api(tokens);
}

fn assert_opaque_start_menu_surfaces(rt: &CpuPanelRuntime<StartMenuState>) {
    assert_filled_alpha(rt, "startmenu-panel", 1.0, "panel fill");
    assert_painted_alpha(rt, "startmenu-footer", 1.0, "footer fill");
    assert_filled_alpha(rt, ALL_APPS_BUTTON_KEY, 1.0, "All apps pill");
}

fn assert_filled_alpha(
    rt: &CpuPanelRuntime<StartMenuState>,
    key: &str,
    expected: f32,
    label: &str,
) {
    let inst = filled_rect(rt, key);
    assert!(
        (inst.fill[3] - expected).abs() < 0.01,
        "{label} ({key}) alpha {:?} != {expected}",
        inst.fill
    );
}

fn assert_painted_alpha(
    rt: &CpuPanelRuntime<StartMenuState>,
    key: &str,
    expected: f32,
    label: &str,
) {
    let inst = painted_rect(rt, key);
    assert!(
        (inst.fill[3] - expected).abs() < 0.01,
        "{label} ({key}) alpha {:?} != {expected}",
        inst.fill
    );
}

fn assert_opaque_tooltip_and_customize_dialog(mut tokens: SemanticTokens) {
    tokens.surface.overlay.a = 0.5;
    let (mut panel, _) = render_panel_with_launcher_transparency(tokens, false);
    let help_fill = view::startmenu_help_fill(&panel.cpu_runtime().runtime().state.look);
    assert!(
        (help_fill.a - 1.0).abs() < 0.001,
        "help tooltip fill must be opaque, got {help_fill:?}"
    );
    let pill_fill = view::muted_pill_fill(&panel.cpu_runtime().runtime().state.look);
    assert!(
        (pill_fill.a - 1.0).abs() < 0.001,
        "muted pill fill must be opaque, got {pill_fill:?}"
    );

    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.cpu_runtime_mut().update_state(|s, _tx| {
        assert!(s.open_customize_for_app("apps.foot", None));
        true
    });
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let _ = panel
        .step_frame(FRAME, &dispatcher)
        .expect("step frame with customize dialog");
    assert_filled_alpha(
        panel.cpu_runtime(),
        CUSTOMIZE_DIALOG_KEY,
        1.0,
        "customize dialog",
    );
}

fn assert_opaque_context_menu(tokens: SemanticTokens) {
    let (mut panel, _) = render_panel_with_launcher_transparency(tokens, false);
    let alpha = context_menu_popup_alpha(&mut panel);
    assert!(
        (alpha - 1.0).abs() < 0.01,
        "context menu popup must be opaque when launcher.transparency = false, got {alpha}"
    );
}

fn assert_opaque_component_api(tokens: SemanticTokens) {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.theme.tokens = tokens.clone();
    snap.theme.revision = 5;
    snap.config.launcher.transparency = false;
    let ctx = context(snap, true);
    let comp = StartMenu::from_snapshot(&ctx.snapshot);
    assert_eq!(
        comp.glass_spec(&ctx),
        PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 255,
        }
    );
    assert_eq!(comp.blur_rect(&ctx, &[]), None);

    let (tx, _rx) = mpsc::channel();
    let disp = ShellDispatcher::from_mpsc(tx);
    let rt = render_component(comp, ctx, disp);
    assert!((filled_rect(&rt, "startmenu-panel").fill[3] - 1.0).abs() < 0.01);
    assert!((painted_rect(&rt, "startmenu-footer").fill[3] - 1.0).abs() < 0.01);

    // Direct StartMenuState::new with a translucent look must still strip transparency.
    let direct_look = KylverLook::from_tokens(&tokens);
    let direct_state = StartMenuState::new(
        direct_look,
        fixture_launcher(),
        LauncherConfig {
            transparency: false,
            ..LauncherConfig::default()
        },
    );
    assert!(!direct_state.look.transparency.enabled);
    assert_eq!(
        direct_state.glass_spec(&StartMenu::surface_spec()),
        PanelGlassSpec::default()
    );
}

fn context_with_transparency(
    tokens: SemanticTokens,
    launcher_transparency: bool,
    config_rev: u64,
) -> SurfaceContext {
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    snap.theme.tokens = tokens;
    snap.theme.revision = 5;
    snap.config.launcher.transparency = launcher_transparency;
    snap.slices.theme = 5;
    snap.slices.config = config_rev;
    context(snap, true)
}

fn apply_live_context(
    panel: &mut RunePanelComponent<StartMenuState>,
    ctx: &SurfaceContext,
    dispatcher: &ShellDispatcher,
) -> kylver_protocol::shm_ring::FrameCommitMeta {
    panel
        .cpu_runtime_mut()
        .update_state(|s, tx| s.apply_context_with_tx(ctx, Some(tx)));
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    panel
        .step_frame(FRAME, dispatcher)
        .expect("step frame")
        .expect("frame commit")
}

fn assert_translucent_state(
    panel: &RunePanelComponent<StartMenuState>,
    meta: &kylver_protocol::shm_ring::FrameCommitMeta,
    label: &str,
) {
    assert_eq!(meta.glass.blur_px, 20, "{label}: blur_px");
    assert_eq!(meta.glass.opacity_u8, 115, "{label}: opacity_u8");
    assert!(panel.blur_rect().is_some(), "{label}: blur_rect expected");
    assert!(
        filled_rect(panel.cpu_runtime(), "startmenu-panel").fill[3] < 0.50,
        "{label}: panel fill must be translucent"
    );
    assert!(
        painted_rect(panel.cpu_runtime(), "startmenu-footer").fill[3] < 0.30,
        "{label}: footer fill must be translucent"
    );
}

fn assert_opaque_state(
    panel: &RunePanelComponent<StartMenuState>,
    meta: &kylver_protocol::shm_ring::FrameCommitMeta,
    label: &str,
) {
    assert_eq!(
        meta.glass,
        PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 255,
        },
        "{label}: glass_spec"
    );
    assert_eq!(panel.blur_rect(), None, "{label}: blur_rect must be None");
    assert_filled_alpha(panel.cpu_runtime(), "startmenu-panel", 1.0, label);
    assert_painted_alpha(panel.cpu_runtime(), "startmenu-footer", 1.0, label);
}

#[test]
fn launcher_transparency_live_toggle_via_surface_context_round_trips() {
    let tokens = translucent_tokens();
    let (mut panel, initial_meta) = render_panel_with_launcher_transparency(tokens.clone(), true);
    assert_translucent_state(&panel, &initial_meta, "initial true");

    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    let off_ctx = context_with_transparency(tokens.clone(), false, 2);
    let off_meta = apply_live_context(&mut panel, &off_ctx, &dispatcher);
    assert_opaque_state(&panel, &off_meta, "toggled false");

    let on_ctx = context_with_transparency(tokens, true, 3);
    let on_meta = apply_live_context(&mut panel, &on_ctx, &dispatcher);
    assert_translucent_state(&panel, &on_meta, "restored true");
}

#[test]
fn launcher_transparency_live_toggle_via_direct_state_mutation_round_trips() {
    let tokens = translucent_tokens();
    let (mut panel, initial_meta) = render_panel_with_launcher_transparency(tokens, true);
    assert_translucent_state(&panel, &initial_meta, "initial true");

    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    panel.cpu_runtime_mut().update_state(|s, _tx| {
        s.config.transparency = false;
        true
    });
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let off_meta = panel
        .step_frame(FRAME, &dispatcher)
        .expect("step frame off")
        .expect("frame commit off");
    assert_opaque_state(&panel, &off_meta, "direct false");

    panel.cpu_runtime_mut().update_state(|s, _tx| {
        s.config.transparency = true;
        true
    });
    panel.cpu_runtime_mut().runtime_mut().settle_all();
    let on_meta = panel
        .step_frame(FRAME, &dispatcher)
        .expect("step frame on")
        .expect("frame commit on");
    assert_translucent_state(&panel, &on_meta, "direct restored true");
}

#[test]
fn component_view_desync_off_switches_to_opaque_snapshot_look() {
    let tokens = translucent_tokens();
    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.launcher = Arc::new(fixture_launcher());
    snap.theme.tokens = tokens.clone();
    snap.theme.revision = 0;
    snap.decoration.revision = 0;
    snap.config.launcher.transparency = false;

    let translucent_state = StartMenuState::new(
        KylverLook::from_tokens(&tokens),
        fixture_launcher(),
        LauncherConfig {
            transparency: false,
            ..LauncherConfig::default()
        },
    );
    let mut desynced_state = translucent_state;
    desynced_state.look = KylverLook::from_tokens(&tokens);
    assert!(desynced_state.look.transparency.enabled);

    let ctx = context(snap, true);
    let comp = StartMenu::from_state(desynced_state);
    let (tx, _rx) = mpsc::channel();
    let disp = ShellDispatcher::from_mpsc(tx);
    let host = ComponentHost::new(Box::new(comp), ctx, disp);
    let mut rt = CpuPanelRuntime::new(
        START_MENU_ID,
        host,
        |host, cx| host.component.view(&host.ctx, cx),
        VIEWPORT,
        1.0,
    )
    .expect("component host runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("step component frame");
    assert!((filled_rect(&rt, "startmenu-panel").fill[3] - 1.0).abs() < 0.01);
    assert!((painted_rect(&rt, "startmenu-footer").fill[3] - 1.0).abs() < 0.01);
}
