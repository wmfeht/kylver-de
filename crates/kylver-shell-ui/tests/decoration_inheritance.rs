//! End-to-end headless UI tests verifying window decoration inheritance across all shell chrome
//! surfaces for Issues #63 (top bar drop shadow & glow with unclipped bleed + click-through input
//! region) and #92 (Start Menu, Luau popups/modals/HUD, notification toasts, and floating bar).

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kylver_luau::{ExtensionManager, ModalChrome, ModalPlacement, ModalSpec, NoopHostBridge};
use kylver_services::{
    BarBackgroundMode, IncomingNotification, NotificationUrgency, ServiceHub, ServicePaths,
    ShellSnapshot,
};
use kylver_shell_core::{
    ActiveModal, ActiveModalState, BarAnchorRegistry, BarEdge, ComponentPanelDriver,
    LUAU_HUD_SURFACE_ID, LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID, LogicalRect,
    NOTIFICATION_TOAST_SURFACE_ID, PanelDriver, PopupCoordinator, ShellDispatcher, SurfaceContext,
};
use kylver_shell_ui::{
    BAR_HEIGHT, LuauHudSurface, LuauModalSurface, LuauPanelSurface, NotificationToastSurface,
    START_MENU_ID, StartMenu, StartMenuState, StatusBar,
};
use rune::render::{KIND_GRADIENT, KIND_INSET, KIND_RECT, KIND_SHADOW};
use tempfile::TempDir;

fn hub_with_bundled_decorations() -> (TempDir, ServiceHub) {
    let tmp = TempDir::new().expect("tempdir");
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../decorations");
    let mut paths = ServicePaths::in_dir(tmp.path());
    paths.decoration_dirs = vec![bundled];
    let hub = ServiceHub::with_paths(paths);
    (tmp, hub)
}

fn apply_pack_and_flags(
    hub: &ServiceHub,
    pack_id: &str,
    bar_decoration_effects: bool,
    shell_inherit_decorations: bool,
) -> ShellSnapshot {
    let payload = format!(
        "decoration = \"{pack_id}\"\n\n[effects]\nbar_decoration_effects = {bar_decoration_effects}\nshell_inherit_decorations = {shell_inherit_decorations}\n"
    );
    hub.apply_theme_toml(&payload).expect("apply theme toml");
    hub.snapshot()
}

fn step_and_settle<D: PanelDriver>(driver: &mut D, dispatcher: &ShellDispatcher) {
    let _ = driver
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("step frame");
    let mut steps = 0;
    while driver.needs_frame() && steps < 120 {
        let _ = driver
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("settle frame");
        steps += 1;
    }
}

fn count_shadow_instances(instances: &[rune::render::Instance]) -> (usize, usize) {
    let outer = instances
        .iter()
        .filter(|i| i.params[1] == KIND_SHADOW && i.fill[3] > 1e-4)
        .count();
    let inner = instances
        .iter()
        .filter(|i| i.params[1] == KIND_INSET && i.fill[3] > 1e-4)
        .count();
    (outer, inner)
}

fn max_border_width_near(instances: &[rune::render::Instance], target_rect: [f32; 4]) -> f32 {
    instances
        .iter()
        .filter(|i| {
            (i.params[1] == KIND_RECT || i.params[1] == KIND_GRADIENT)
                && (i.rect[0] - target_rect[0]).abs() < 4.0
                && (i.rect[1] - target_rect[1]).abs() < 4.0
                && (i.rect[2] - target_rect[2]).abs() < 4.0
                && (i.rect[3] - target_rect[3]).abs() < 4.0
        })
        .map(|i| i.params[0])
        .fold(0.0_f32, f32::max)
}

fn has_four_sided_border_near(instances: &[rune::render::Instance], target_rect: [f32; 4]) -> bool {
    instances.iter().any(|i| {
        let near = (i.rect[0] - target_rect[0]).abs() < 4.0
            && (i.rect[1] - target_rect[1]).abs() < 4.0
            && (i.rect[2] - target_rect[2]).abs() < 4.0
            && (i.rect[3] - target_rect[3]).abs() < 4.0;
        if !near || i.params[0] <= 0.5 {
            return false;
        }
        // Gradient borders (`El::border_gradient`) are always 4-sided.
        if i.params[1] == KIND_GRADIENT {
            return i.border[3] > 1e-4 || i.uv[3] > 1e-4;
        }
        // Solid `KIND_RECT` borders store per-side widths in `uv` when `border_sides` is used
        // (e.g. `[0.0, 0.0, 1.0, 0.0]` for a docked top bar's single bottom edge), and `[0.0; 4]`
        // when uniform 4-sided `El::border` is used.
        if i.params[1] == KIND_RECT && i.border[3] > 1e-4 {
            let uniform_four_sided = i.uv.iter().all(|&v| v == 0.0);
            let explicit_four_sided = i.uv.iter().all(|&v| v > 0.0);
            return uniform_four_sided || explicit_four_sided;
        }
        false
    })
}

#[test]
fn docked_and_floating_bar_decoration_effects_bleed_input_region_and_border_gating() {
    let (_tmp, hub) = hub_with_bundled_decorations();
    let dispatcher = ShellDispatcher::noop();
    let output = (1920.0, 1080.0);

    // 1. Default disabled state: docked bar has tight 30px height, no shadows, default full input.
    let snap_off = apply_pack_and_flags(&hub, "kylver.neon", false, false);
    let ctx_off = SurfaceContext::new(
        "bar:DP-1",
        Arc::new(snap_off),
        None,
        (1920.0, 30.0),
        1.0,
        true,
    );
    let mut bar = StatusBar::new()
        .with_panel_id("bar:DP-1")
        .into_rune_component(ctx_off)
        .expect("create status bar");
    assert_eq!(
        bar.desired_geometry(output, false),
        LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: BAR_HEIGHT,
        }
    );
    assert_eq!(bar.desired_exclusive_zone(false), Some((BarEdge::Top, 30)));
    assert_eq!(bar.input_region(), None);
    let _ = bar.step_frame(0.0, &dispatcher).expect("step off");
    assert_eq!(
        count_shadow_instances(bar.cpu_runtime().instances()),
        (0, 0)
    );

    // 2. #92 enabled ALONE (`shell_inherit_decorations = true`, `bar_decoration_effects = false`):
    //    docked bar must NOT get 4-sided window borders OR decoration bleed!
    let snap_shell_only = apply_pack_and_flags(&hub, "kylver.neon", false, true);
    let ctx_shell_only = SurfaceContext::new(
        "bar:DP-1",
        Arc::new(snap_shell_only),
        None,
        (1920.0, 30.0),
        1.0,
        true,
    );
    bar.on_context(&ctx_shell_only);
    let _ = bar
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step shell only docked");
    assert_eq!(bar.desired_geometry(output, false).height, BAR_HEIGHT);
    assert_eq!(bar.desired_exclusive_zone(false), Some((BarEdge::Top, 30)));
    assert_eq!(bar.input_region(), None);
    assert!(
        !has_four_sided_border_near(
            bar.cpu_runtime().instances(),
            [0.0, 0.0, 1920.0, BAR_HEIGHT]
        ),
        "docked bar must NEVER receive 4-sided window borders under #92"
    );

    // 3. #63 enabled (`bar_decoration_effects = true`) with `kylver.neon` on DOCKED bar:
    //    - surface height expands by unclipped shadow/glow bleed (30 + 46 = 76px)
    //    - exclusive zone remains strictly 30px (bar height only, NOT bleed!)
    //    - input_region covers ONLY the visible bar rect (0, 0, 1920, 30) so bleed is click-through
    //    - docked bar still has NO 4-sided window borders
    //    - Rune emits both outer shadow/glow and inner rim glow instances
    let snap_bar_on = apply_pack_and_flags(&hub, "kylver.neon", true, true);
    let expanded_docked = {
        let pre_ctx = SurfaceContext::new(
            "bar:DP-1",
            Arc::new(snap_bar_on.clone()),
            None,
            (1920.0, 30.0),
            1.0,
            true,
        );
        bar.on_context(&pre_ctx);
        bar.desired_geometry(output, false)
    };
    assert!(
        expanded_docked.height >= BAR_HEIGHT + 46.0 - 1e-3,
        "docked bar surface must expand for unclipped neon shadow/glow bleed, got {expanded_docked:?}"
    );
    assert_eq!(
        bar.desired_exclusive_zone(false),
        Some((BarEdge::Top, 30)),
        "exclusive zone must stay strictly equal to bar thickness (30px), not shadow bleed"
    );
    bar.set_viewport((expanded_docked.width, expanded_docked.height), 1.0);
    let sized_docked_ctx = SurfaceContext::new(
        "bar:DP-1",
        Arc::new(snap_bar_on),
        None,
        (expanded_docked.width, expanded_docked.height),
        1.0,
        true,
    );
    bar.on_context(&sized_docked_ctx);
    let _ = bar
        .step_frame(2.0 / 60.0, &dispatcher)
        .expect("step docked neon");
    let (outer_shadows, inner_glows) = count_shadow_instances(bar.cpu_runtime().instances());
    assert!(
        outer_shadows >= 2,
        "expected neon drop shadow + outer glow on docked bar, got {outer_shadows}"
    );
    assert!(
        inner_glows >= 1,
        "expected neon inner rim glow on docked bar, got {inner_glows}"
    );
    assert!(
        !has_four_sided_border_near(
            bar.cpu_runtime().instances(),
            [0.0, 0.0, 1920.0, BAR_HEIGHT]
        ),
        "docked bar must stay flush without 4-sided window borders even when both #63 and #92 are on"
    );
    let docked_input = bar
        .input_region()
        .expect("docked bar with shadow bleed must emit explicit click-through input region");
    assert_eq!(docked_input.len(), 1);
    assert!((docked_input[0].x - 0.0).abs() < 1e-2);
    assert!((docked_input[0].y - 0.0).abs() < 1e-2);
    assert!((docked_input[0].width - 1920.0).abs() < 1e-2);
    assert!(
        (docked_input[0].height - BAR_HEIGHT).abs() < 1e-2,
        "input region height must match bar height (30px) so bleed below y=30 is click-through, got {:?}",
        docked_input[0]
    );

    // 4. Transparent mode (`BarBackgroundMode::Transparent`) suppresses bar chrome, effects,
    //    bleed expansion, and custom input region even while #63 is enabled.
    let mut cfg = hub.snapshot().config;
    cfg.bar.background = BarBackgroundMode::Transparent;
    hub.set_config(cfg.clone());
    let snap_trans = hub.snapshot();
    let trans_ctx = SurfaceContext::new(
        "bar:DP-1",
        Arc::new(snap_trans),
        None,
        (1920.0, 30.0),
        1.0,
        true,
    );
    bar.on_context(&trans_ctx);
    assert_eq!(bar.desired_geometry(output, false).height, BAR_HEIGHT);
    assert_eq!(bar.input_region(), None);
    bar.set_viewport((1920.0, BAR_HEIGHT), 1.0);
    step_and_settle(&mut bar, &dispatcher);
    assert_eq!(
        count_shadow_instances(bar.cpu_runtime().instances()),
        (0, 0),
        "Transparent bar mode must suppress inherited shadow & glow effects"
    );

    // 5. Floating bar + #92 (`shell_inherit_decorations = true`, `bar_decoration_effects = false`):
    //    inherits FULL 4-sided window border (2.5px neon gradient) + shadow + glow, expands
    //    surface for unclipped bleed on all sides, keeps exclusive_zone = None, and restricts
    //    input_region strictly to the floating pill rect (10, 8, 1900, 30).
    cfg.bar.background = BarBackgroundMode::Opaque;
    cfg.bar.floating = true;
    cfg.bar.floating_margin_x = 10.0;
    cfg.bar.floating_margin_y = 8.0;
    hub.set_config(cfg);
    let snap_float = apply_pack_and_flags(&hub, "kylver.neon", false, true);
    let pre_float_ctx = SurfaceContext::new(
        "bar:DP-1",
        Arc::new(snap_float.clone()),
        None,
        (1920.0, 30.0),
        1.0,
        true,
    );
    bar.on_context(&pre_float_ctx);
    let expanded_float = bar.desired_geometry(output, true);
    assert_eq!(expanded_float.x, 0.0);
    assert_eq!(expanded_float.y, 0.0);
    assert_eq!(expanded_float.width, 1920.0);
    assert!(
        expanded_float.height >= BAR_HEIGHT + 8.0 + 46.0 - 1e-3,
        "floating bar surface must reserve outer (8px) + inward (46px) bleed, got {expanded_float:?}"
    );
    assert_eq!(bar.desired_exclusive_zone(true), None);
    bar.set_viewport((expanded_float.width, expanded_float.height), 1.0);
    let sized_float_ctx = SurfaceContext::new(
        "bar:DP-1",
        Arc::new(snap_float),
        None,
        (expanded_float.width, expanded_float.height),
        1.0,
        true,
    );
    bar.on_context(&sized_float_ctx);
    let _ = bar
        .step_frame(4.0 / 60.0, &dispatcher)
        .expect("step floating neon");
    let float_instances = bar.cpu_runtime().instances();
    let (float_outer, float_inner) = count_shadow_instances(float_instances);
    assert!(float_outer >= 2 && float_inner >= 1);
    assert!(
        max_border_width_near(float_instances, [10.0, 8.0, 1900.0, BAR_HEIGHT]) >= 2.0,
        "floating bar must inherit neon 2.5px 4-sided window border under #92"
    );
    let float_input = bar
        .input_region()
        .expect("floating bar with bleed must emit click-through input region");
    assert_eq!(float_input.len(), 1);
    assert!((float_input[0].x - 10.0).abs() < 1e-2);
    assert!((float_input[0].y - 8.0).abs() < 1e-2);
    assert!((float_input[0].width - 1900.0).abs() < 1e-2);
    assert!((float_input[0].height - BAR_HEIGHT).abs() < 1e-2);

    // 6. Live switch to `kylver.minimal` updates the mounted bar without restart:
    //    bleed drops to 0, geometry shrinks to exact pill rect (10, 8, 1900, 30), shadows vanish,
    //    input_region returns to None, and border drops to crisp 1px hairline.
    let snap_min = apply_pack_and_flags(&hub, "kylver.minimal", true, true);
    let min_ctx = SurfaceContext::new(
        "bar:DP-1",
        Arc::new(snap_min),
        None,
        (1900.0, BAR_HEIGHT),
        1.0,
        true,
    );
    bar.on_context(&min_ctx);
    assert_eq!(
        bar.desired_geometry(output, true),
        LogicalRect {
            x: 10.0,
            y: 8.0,
            width: 1900.0,
            height: BAR_HEIGHT,
        }
    );
    assert_eq!(bar.input_region(), None);
    bar.set_viewport((1900.0, BAR_HEIGHT), 1.0);
    step_and_settle(&mut bar, &dispatcher);
    assert_eq!(
        count_shadow_instances(bar.cpu_runtime().instances()),
        (0, 0)
    );
    let min_bw = max_border_width_near(
        bar.cpu_runtime().instances(),
        [0.0, 0.0, 1900.0, BAR_HEIGHT],
    );
    assert!(
        (min_bw - 1.0).abs() < 0.25,
        "minimal floating bar border should be 1px, got {min_bw}"
    );

    hub.stop();
}

#[test]
fn start_menu_inherits_window_decorations_and_live_reloads_packs() {
    let (_tmp, hub) = hub_with_bundled_decorations();
    let dispatcher = ShellDispatcher::noop();

    // 1. Default mode (`shell_inherit_decorations = false`): standard 1px border + theme effects.
    let snap_off = apply_pack_and_flags(&hub, "kylver.neon", false, false);
    let mut panel = StartMenu::from_state(StartMenuState::from_snapshot(&snap_off))
        .into_rune_panel()
        .expect("create start menu");
    panel.set_viewport((1280.0, 900.0), 1.0);
    panel.set_visible(true);
    let ctx_off = SurfaceContext::new(
        START_MENU_ID,
        Arc::new(snap_off),
        None,
        (1280.0, 900.0),
        1.0,
        true,
    );
    panel.on_context(&ctx_off);
    let _ = panel
        .step_frame(0.0, &dispatcher)
        .expect("step start menu off");
    let (_, inner_off) = count_shadow_instances(panel.cpu_runtime().instances());
    assert_eq!(inner_off, 0, "default Start Menu has no inner rim glow");

    // 2. Enable #92 with `kylver.neon`: Start Menu inherits 2.5px neon border + outer & inner glow.
    let snap_neon = apply_pack_and_flags(&hub, "kylver.neon", false, true);
    let ctx_neon = SurfaceContext::new(
        START_MENU_ID,
        Arc::new(snap_neon),
        None,
        (1280.0, 900.0),
        1.0,
        true,
    );
    panel.on_context(&ctx_neon);
    let _ = panel
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step start menu neon");
    let neon_instances = panel.cpu_runtime().instances();
    let (outer_neon, inner_neon) = count_shadow_instances(neon_instances);
    assert!(
        outer_neon >= 2,
        "expected neon drop shadow + outer glow on Start Menu, got {outer_neon}"
    );
    assert!(
        inner_neon >= 1,
        "expected neon inner rim glow on Start Menu, got {inner_neon}"
    );
    let border_rect = panel
        .cpu_runtime()
        .runtime()
        .presented("startmenu-panel-border")
        .expect("startmenu-panel-border rect")
        .0;
    assert!(
        max_border_width_near(neon_instances, border_rect) >= 2.0,
        "Start Menu must inherit neon 2.5px border width"
    );

    // 3. Live switch to `kylver.minimal`: shadows and glows vanish, border drops to 1px hairline.
    let snap_min = apply_pack_and_flags(&hub, "kylver.minimal", false, true);
    let ctx_min = SurfaceContext::new(
        START_MENU_ID,
        Arc::new(snap_min),
        None,
        (1280.0, 900.0),
        1.0,
        true,
    );
    panel.on_context(&ctx_min);
    let _ = panel
        .step_frame(2.0 / 60.0, &dispatcher)
        .expect("step start menu minimal");
    assert_eq!(
        count_shadow_instances(panel.cpu_runtime().instances()),
        (0, 0),
        "minimal decoration pack must remove drop shadows and glows from Start Menu live"
    );

    hub.stop();
}

#[test]
fn luau_panel_modal_and_hud_surfaces_inherit_window_decorations_live() {
    let (_tmp, hub) = hub_with_bundled_decorations();
    let ext_tmp = TempDir::new().expect("ext tempdir");

    // Create one minimal Luau extension providing panel + modal + hud views.
    let ext_dir = ext_tmp.path().join("demo");
    std::fs::create_dir_all(&ext_dir).expect("mkdir ext");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.demo"
name = "Demo"
version = "0.1.0"
kinds = ["panel", "modal", "hud"]
"#,
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_panel(_state, _ctx)
    return ui.col({ key = "demo-panel-body" }, { ui.text("Popup") })
end
function M.render_modal(_state, _ctx)
    return ui.col({ key = "demo-modal-body" }, { ui.text("Modal") })
end
function M.render_hud(_state, _ctx)
    return ui.col({ key = "demo-hud-root", width = 1280, height = 720, align = "center", justify = "end", padding = 24 }, {
        ui.row({
            key = "demo-hud-card",
            bg = "popup.bg",
            border_color = "popup.border",
            border_width = 1,
            radius = 12,
            padding = 12,
            surface_effects = "panel",
        }, { ui.text("OSD 75%") })
    })
end
return M
"#,
    )
    .expect("write init.luau");

    let mut mgr_raw = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(ext_tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr_raw.discover_and_load().is_empty());
    let mgr = Arc::new(Mutex::new(mgr_raw));

    let dispatcher = ShellDispatcher::noop();
    let anchors = Arc::new(BarAnchorRegistry::new());
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    {
        let mut p = popups.lock().expect("popups lock");
        let _ = p.request_anchored_card(
            "test.demo",
            LogicalRect::from_array([100.0, 0.0, 40.0, 30.0]),
            (320.0, 220.0),
            (1280.0, 720.0),
            None,
            Instant::now(),
        );
    }

    let active_modal = ActiveModalState::new();
    let _ = active_modal.set(ActiveModal {
        ext_id: "test.demo".to_owned(),
        spec: ModalSpec {
            placement: ModalPlacement::Center,
            chrome: ModalChrome::Card,
            width: Some(360.0),
            height: Some(200.0),
            ..ModalSpec::default()
        },
        args: serde_json::Value::Null,
        monitor: None,
    });

    let snap_off = apply_pack_and_flags(&hub, "kylver.neon", false, false);
    let snap_neon = apply_pack_and_flags(&hub, "kylver.neon", false, true);
    let snap_min = apply_pack_and_flags(&hub, "kylver.minimal", false, true);

    // 1. LuauPanelSurface
    let panel_surface =
        LuauPanelSurface::new(Arc::clone(&mgr), popups, anchors, dispatcher.clone());
    let mut panel_driver = ComponentPanelDriver::new(
        Box::new(panel_surface),
        SurfaceContext::new(
            LUAU_PANEL_SURFACE_ID,
            Arc::new(snap_off.clone()),
            None,
            (1280.0, 720.0),
            1.0,
            true,
        ),
        dispatcher.clone(),
    )
    .expect("mount LuauPanelSurface");
    let _ = panel_driver
        .step_frame(0.0, &dispatcher)
        .expect("step panel off");
    assert_eq!(
        count_shadow_instances(panel_driver.cpu_runtime().instances()).1,
        0
    );

    panel_driver.on_context(&SurfaceContext::new(
        LUAU_PANEL_SURFACE_ID,
        Arc::new(snap_neon.clone()),
        None,
        (1280.0, 720.0),
        1.0,
        true,
    ));
    let _ = panel_driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step panel neon");
    let (p_out, p_in) = count_shadow_instances(panel_driver.cpu_runtime().instances());
    assert!(
        p_out >= 2 && p_in >= 1,
        "LuauPanelSurface must inherit neon shadows + outer/inner glows, got ({p_out}, {p_in})"
    );

    panel_driver.on_context(&SurfaceContext::new(
        LUAU_PANEL_SURFACE_ID,
        Arc::new(snap_min.clone()),
        None,
        (1280.0, 720.0),
        1.0,
        true,
    ));
    let _ = panel_driver
        .step_frame(2.0 / 60.0, &dispatcher)
        .expect("step panel minimal");
    assert_eq!(
        count_shadow_instances(panel_driver.cpu_runtime().instances()),
        (0, 0)
    );

    // 2. LuauModalSurface
    let modal_surface = LuauModalSurface::new(Arc::clone(&mgr), active_modal, dispatcher.clone());
    let mut modal_driver = ComponentPanelDriver::new(
        Box::new(modal_surface),
        SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(snap_off.clone()),
            None,
            (1280.0, 720.0),
            1.0,
            true,
        ),
        dispatcher.clone(),
    )
    .expect("mount LuauModalSurface");
    let _ = modal_driver
        .step_frame(0.0, &dispatcher)
        .expect("step modal off");
    assert_eq!(
        count_shadow_instances(modal_driver.cpu_runtime().instances()).1,
        0
    );

    modal_driver.on_context(&SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snap_neon.clone()),
        None,
        (1280.0, 720.0),
        1.0,
        true,
    ));
    let _ = modal_driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step modal neon");
    let (m_out, m_in) = count_shadow_instances(modal_driver.cpu_runtime().instances());
    assert!(
        m_out >= 2 && m_in >= 1,
        "LuauModalSurface must inherit neon shadows + outer/inner glows, got ({m_out}, {m_in})"
    );

    modal_driver.on_context(&SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snap_min.clone()),
        None,
        (1280.0, 720.0),
        1.0,
        true,
    ));
    let _ = modal_driver
        .step_frame(2.0 / 60.0, &dispatcher)
        .expect("step modal minimal");
    assert_eq!(
        count_shadow_instances(modal_driver.cpu_runtime().instances()),
        (0, 0)
    );

    // 3. LuauHudSurface
    let hud_surface = LuauHudSurface::new(Arc::clone(&mgr), dispatcher.clone());
    let mut hud_driver = ComponentPanelDriver::new(
        Box::new(hud_surface),
        SurfaceContext::new(
            LUAU_HUD_SURFACE_ID,
            Arc::new(snap_off),
            None,
            (1280.0, 720.0),
            1.0,
            true,
        ),
        dispatcher.clone(),
    )
    .expect("mount LuauHudSurface");
    let _ = hud_driver
        .step_frame(0.0, &dispatcher)
        .expect("step hud off");
    assert_eq!(
        count_shadow_instances(hud_driver.cpu_runtime().instances()).1,
        0
    );

    hud_driver.on_context(&SurfaceContext::new(
        LUAU_HUD_SURFACE_ID,
        Arc::new(snap_neon),
        None,
        (1280.0, 720.0),
        1.0,
        true,
    ));
    let _ = hud_driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step hud neon");
    let (h_out, h_in) = count_shadow_instances(hud_driver.cpu_runtime().instances());
    assert!(
        h_out >= 2 && h_in >= 1,
        "LuauHudSurface OSD card must inherit neon shadows + glows, got ({h_out}, {h_in})"
    );

    hud_driver.on_context(&SurfaceContext::new(
        LUAU_HUD_SURFACE_ID,
        Arc::new(snap_min),
        None,
        (1280.0, 720.0),
        1.0,
        true,
    ));
    let _ = hud_driver
        .step_frame(2.0 / 60.0, &dispatcher)
        .expect("step hud minimal");
    assert_eq!(
        count_shadow_instances(hud_driver.cpu_runtime().instances()),
        (0, 0)
    );

    hub.stop();
}

#[test]
fn notification_toast_surface_inherits_window_decorations_and_preserves_card_input_region() {
    let (_tmp, hub) = hub_with_bundled_decorations();
    let dispatcher = ShellDispatcher::noop();

    let outcome = hub.notifications().ingest(IncomingNotification {
        app_name: "Kylver".to_owned(),
        summary: "Build finished".to_owned(),
        body: "All tests passed.".to_owned(),
        urgency: NotificationUrgency::Normal,
        expire_timeout: -1,
        ..IncomingNotification::default()
    });
    assert!(outcome.id > 0);

    let snap_off = apply_pack_and_flags(&hub, "kylver.neon", false, false);
    let surface = NotificationToastSurface::new(hub.clone());
    let mut driver = ComponentPanelDriver::new(
        Box::new(surface),
        SurfaceContext::new(
            NOTIFICATION_TOAST_SURFACE_ID,
            Arc::new(snap_off),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        ),
        dispatcher.clone(),
    )
    .expect("mount NotificationToastSurface");
    let _ = driver.step_frame(0.0, &dispatcher).expect("step toast off");
    assert_eq!(
        count_shadow_instances(driver.cpu_runtime().instances()).1,
        0
    );

    // Enable #92 with `kylver.neon`: toast inherits shadows + outer/inner glows, while input
    // region stays strictly scoped to the toast card rect (not the shadow bleed).
    let snap_neon = apply_pack_and_flags(&hub, "kylver.neon", false, true);
    driver.on_context(&SurfaceContext::new(
        NOTIFICATION_TOAST_SURFACE_ID,
        Arc::new(snap_neon),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    ));
    let _ = driver
        .step_frame(1.0 / 60.0, &dispatcher)
        .expect("step toast neon");
    let (t_out, t_in) = count_shadow_instances(driver.cpu_runtime().instances());
    assert!(
        t_out >= 2 && t_in >= 1,
        "toast card must inherit neon shadows + outer/inner glows, got ({t_out}, {t_in})"
    );
    let toast_input = driver
        .input_region()
        .expect("toast surface must maintain explicit card-only input region");
    assert_eq!(toast_input.len(), 1);
    assert!(toast_input[0].width >= 300.0 && toast_input[0].width <= 440.0);

    // Live switch to `kylver.minimal`: shadows and glows clear cleanly.
    let snap_min = apply_pack_and_flags(&hub, "kylver.minimal", false, true);
    driver.on_context(&SurfaceContext::new(
        NOTIFICATION_TOAST_SURFACE_ID,
        Arc::new(snap_min),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    ));
    let _ = driver
        .step_frame(2.0 / 60.0, &dispatcher)
        .expect("step toast minimal");
    assert_eq!(
        count_shadow_instances(driver.cpu_runtime().instances()),
        (0, 0)
    );

    hub.stop();
}

#[test]
fn component_panel_driver_bars_expand_geometry_and_clamp_input_region_on_top_and_bottom() {
    use kylver_shell_ui::{LuauBarExtensions, LuauStatusBar};

    let (_tmp, hub) = hub_with_bundled_decorations();
    let ext_tmp = TempDir::new().expect("bar ext tempdir");
    let ext_dir = ext_tmp.path().join("clock");
    std::fs::create_dir_all(&ext_dir).expect("mkdir bar ext");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        r#"
id = "test.clock"
name = "Clock"
version = "0.1.0"
kinds = ["bar"]
bar_section = "center"
"#,
    )
    .expect("write manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.init(_ctx) return {} end
function M.render_bar(_state, _ctx)
    return ui.text("12:00", { key = "clock-label" })
end
return M
"#,
    )
    .expect("write init.luau");

    let mut mgr_raw = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(ext_tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr_raw.discover_and_load().is_empty());
    let mgr = Arc::new(Mutex::new(mgr_raw));

    let dispatcher = ShellDispatcher::noop();
    let output = (1920.0, 1080.0);

    for edge in [BarEdge::Top, BarEdge::Bottom] {
        let mut cfg = hub.snapshot().config;
        cfg.bar.position = edge;
        cfg.bar.floating = false;
        cfg.bar.background = BarBackgroundMode::Opaque;
        hub.set_config(cfg);
        let snap = apply_pack_and_flags(&hub, "kylver.neon", true, false);

        // 1. `StatusBar` mounted via `ComponentPanelDriver`
        let sb_ctx = SurfaceContext::new(
            "bar:DP-1",
            Arc::new(snap.clone()),
            None,
            (1920.0, BAR_HEIGHT),
            1.0,
            true,
        );
        let mut sb_driver = ComponentPanelDriver::new(
            Box::new(StatusBar::new().with_panel_id("bar:DP-1")),
            sb_ctx,
            dispatcher.clone(),
        )
        .expect("mount StatusBar via ComponentPanelDriver");

        let sb_geom = sb_driver.desired_geometry(output, false);
        assert!(
            sb_geom.height >= BAR_HEIGHT + 46.0 - 1e-3,
            "StatusBar ComponentPanelDriver on {edge:?} must expand height for neon bleed, got {sb_geom:?}"
        );
        assert_eq!(sb_driver.desired_exclusive_zone(false), Some((edge, 30)));
        if edge == BarEdge::Bottom {
            assert!(
                (sb_geom.y + sb_geom.height - output.1).abs() < 1e-3,
                "Bottom StatusBar must stay flush with bottom edge: {sb_geom:?}"
            );
        }
        sb_driver.set_viewport((sb_geom.width, sb_geom.height), 1.0);
        sb_driver.on_context(&SurfaceContext::new(
            "bar:DP-1",
            Arc::new(snap.clone()),
            None,
            (sb_geom.width, sb_geom.height),
            1.0,
            true,
        ));
        step_and_settle(&mut sb_driver, &dispatcher);
        let sb_input = sb_driver
            .input_region()
            .expect("StatusBar ComponentPanelDriver must expose click-through input_region");
        assert_eq!(sb_input.len(), 1);
        assert!((sb_input[0].height - BAR_HEIGHT).abs() < 1e-2);
        let expected_local_y = match edge {
            BarEdge::Top => 0.0,
            BarEdge::Bottom => sb_geom.height - BAR_HEIGHT,
            _ => unreachable!(),
        };
        assert!(
            (sb_input[0].y - expected_local_y).abs() < 1e-2,
            "StatusBar on {edge:?}: visible bar chrome must sit at local y={expected_local_y}, got {:?}",
            sb_input[0]
        );
        // Verify bar chrome sits completely inside the expanded surface bounds (never off-screen!).
        assert!(
            sb_input[0].y >= 0.0 && sb_input[0].y + sb_input[0].height <= sb_geom.height + 1e-2
        );

        // 2. `LuauStatusBar` mounted via `ComponentPanelDriver`
        let composer = LuauBarExtensions::new(
            Arc::clone(&mgr),
            Arc::new(BarAnchorRegistry::new()),
            dispatcher.clone(),
        );
        let luau_bar = LuauStatusBar::new("luau-bar:DP-1", composer);
        let lb_ctx = SurfaceContext::new(
            "luau-bar:DP-1",
            Arc::new(snap.clone()),
            None,
            (1920.0, BAR_HEIGHT),
            1.0,
            true,
        );
        let mut lb_driver =
            ComponentPanelDriver::new(Box::new(luau_bar), lb_ctx, dispatcher.clone())
                .expect("mount LuauStatusBar via ComponentPanelDriver");

        let lb_geom = lb_driver.desired_geometry(output, false);
        assert!(
            lb_geom.height >= BAR_HEIGHT + 46.0 - 1e-3,
            "LuauStatusBar on {edge:?} must expand height for neon bleed, got {lb_geom:?}"
        );
        assert_eq!(lb_driver.desired_exclusive_zone(false), Some((edge, 30)));
        if edge == BarEdge::Bottom {
            assert!(
                (lb_geom.y + lb_geom.height - output.1).abs() < 1e-3,
                "Bottom LuauStatusBar must stay flush with bottom edge: {lb_geom:?}"
            );
        }
        lb_driver.set_viewport((lb_geom.width, lb_geom.height), 1.0);
        lb_driver.on_context(&SurfaceContext::new(
            "luau-bar:DP-1",
            Arc::new(snap),
            None,
            (lb_geom.width, lb_geom.height),
            1.0,
            true,
        ));
        step_and_settle(&mut lb_driver, &dispatcher);
        let lb_input = lb_driver
            .input_region()
            .expect("LuauStatusBar must expose click-through input_region");
        assert_eq!(lb_input.len(), 1);
        assert!((lb_input[0].height - BAR_HEIGHT).abs() < 1e-2);
        assert!(
            (lb_input[0].y - expected_local_y).abs() < 1e-2,
            "LuauStatusBar on {edge:?}: visible bar chrome must sit at local y={expected_local_y}, got {:?}",
            lb_input[0]
        );
        assert!(
            lb_input[0].y >= 0.0 && lb_input[0].y + lb_input[0].height <= lb_geom.height + 1e-2
        );
    }

    hub.stop();
}

#[test]
fn lock_screen_view_inherits_window_decoration_chrome_when_enabled() {
    use kylver_services::resolve_shell_decoration_from_roots;
    use kylver_shell_core::{LockRuntimeConfig, LockSurfaceState};
    use kylver_shell_ui::lock_screen_view;
    use rune::{Env, Runtime};

    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../decorations");

    // 1. Disabled (`shell_inherit_decorations = false`): no inner rim glow on auth card.
    let mut tokens_off = kylver_tokens::SemanticTokens::dark_default();
    tokens_off.decoration = "kylver.neon".to_owned();
    tokens_off.effects.shell_inherit_decorations = false;
    let neon_dec = resolve_shell_decoration_from_roots(vec![bundled.clone()], &tokens_off);
    assert_eq!(neon_dec.pack_id, "kylver.neon");

    let cfg_off = LockRuntimeConfig {
        tokens: tokens_off,
        ..LockRuntimeConfig::default()
    }
    .with_decoration(Some(neon_dec.clone()));
    let state_off = LockSurfaceState::new(1, "eDP-1".to_owned(), 1280, 720, true, &cfg_off, None);
    let mut rt_off = Runtime::new(
        state_off,
        lock_screen_view,
        (1280.0, 720.0),
        Env::new(false, 1.0),
    );
    rt_off.frame(1.0 / 60.0);
    assert_eq!(
        count_shadow_instances(&rt_off.instances).1,
        0,
        "LockScreenView must not emit inner rim glow when shell_inherit_decorations is false"
    );

    // 2. Enabled with `kylver.neon`: auth card inherits neon drop shadow + outer & inner glow +
    //    2.5px gradient border!
    let mut tokens_on = kylver_tokens::SemanticTokens::dark_default();
    tokens_on.decoration = "kylver.neon".to_owned();
    tokens_on.effects.shell_inherit_decorations = true;
    let cfg_on = LockRuntimeConfig {
        tokens: tokens_on,
        ..LockRuntimeConfig::default()
    }
    .with_decoration(Some(neon_dec));
    let state_on = LockSurfaceState::new(1, "eDP-1".to_owned(), 1280, 720, true, &cfg_on, None);
    let mut rt_on = Runtime::new(
        state_on,
        lock_screen_view,
        (1280.0, 720.0),
        Env::new(false, 1.0),
    );
    rt_on.frame(1.0 / 60.0);
    let (out_on, in_on) = count_shadow_instances(&rt_on.instances);
    assert!(
        out_on >= 2 && in_on >= 1,
        "LockScreenView auth card must inherit neon shadows + outer/inner glows, got ({out_on}, {in_on})"
    );
    let auth_rect = rt_on
        .presented("lock-auth-card")
        .expect("lock-auth-card rect")
        .0;
    assert!(
        max_border_width_near(&rt_on.instances, auth_rect) >= 2.0,
        "LockScreenView auth card must inherit neon 2.5px border width"
    );

    // 3. Enabled with `kylver.minimal`: zero drop shadows & glows on auth card.
    let mut tokens_min = kylver_tokens::SemanticTokens::dark_default();
    tokens_min.decoration = "kylver.minimal".to_owned();
    tokens_min.effects.shell_inherit_decorations = true;
    let min_dec = resolve_shell_decoration_from_roots(vec![bundled], &tokens_min);
    assert_eq!(min_dec.pack_id, "kylver.minimal");
    let cfg_min = LockRuntimeConfig {
        tokens: tokens_min,
        ..LockRuntimeConfig::default()
    }
    .with_decoration(Some(min_dec));
    let state_min = LockSurfaceState::new(1, "eDP-1".to_owned(), 1280, 720, true, &cfg_min, None);
    let mut rt_min = Runtime::new(
        state_min,
        lock_screen_view,
        (1280.0, 720.0),
        Env::new(false, 1.0),
    );
    rt_min.frame(1.0 / 60.0);
    assert_eq!(
        count_shadow_instances(&rt_min.instances),
        (0, 0),
        "LockScreenView auth card with kylver.minimal must emit zero shadows and glows"
    );
}
