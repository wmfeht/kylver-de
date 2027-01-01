// SPDX-License-Identifier: MIT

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

use kylver_shell_core::{LockRuntimeConfig, LockSurfaceState, RunePanelComponent};
use kylver_shell_ui::StatusBarState;

fn context(id: &str, snapshot: ShellSnapshot, size: (f32, f32)) -> SurfaceContext {
    SurfaceContext::new(id, Arc::new(snapshot), None, size, 1.0, true)
}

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
    profile_id: &str,
    bar_decoration_effects: bool,
    shell_inherit_decorations: bool,
) -> ShellSnapshot {
    let style_override = if profile_id == "kylver.neon" {
        r##"
[window_styles.focused.border]
enabled = true
thickness = 2.5
color = "#73bade"

[window_styles.focused.glow]
enabled = true

[window_styles.focused.glow.outer]
blur = 26.0
spread = 7.0
opacity = 0.45
color = "#73bade"

[window_styles.focused.glow.inner]
blur = 6.0
spread = 0.0
opacity = 0.30
color = "#c5a3ff"

[window_styles.focused.shadow]
enabled = true
"##
    } else {
        r##"
[window_styles.focused.border]
enabled = true
thickness = 1.0
color = "#485966"

[window_styles.focused.glow]
enabled = false

[window_styles.focused.shadow]
enabled = false
"##
    };
    let payload = format!(
        "decoration = \"kylver.default\"\n\n[effects]\nbar_border = true\nbar_decoration_effects = {bar_decoration_effects}\nshell_inherit_decorations = {shell_inherit_decorations}\n{style_override}"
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

fn near(rect: [f32; 4], target: [f32; 4]) -> bool {
    rect.into_iter()
        .zip(target)
        .all(|(a, b)| (a - b).abs() < 4.0)
}

fn max_border_width_near(instances: &[rune::render::Instance], target_rect: [f32; 4]) -> f32 {
    instances
        .iter()
        .filter(|i| {
            (i.params[1] == KIND_RECT || i.params[1] == KIND_GRADIENT) && near(i.rect, target_rect)
        })
        .map(|i| i.params[0])
        .fold(0.0_f32, f32::max)
}

fn has_four_sided_border_near(instances: &[rune::render::Instance], target_rect: [f32; 4]) -> bool {
    instances.iter().any(|i| {
        if !near(i.rect, target_rect) || i.params[0] <= 0.5 {
            return false;
        }
        has_visible_border_on_all_sides(i)
    })
}

fn has_visible_border_on_all_sides(i: &rune::render::Instance) -> bool {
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
}

type MountedBar = RunePanelComponent<StatusBarState>;
const OUTPUT: (f32, f32) = (1920.0, 1080.0);

#[test]
fn docked_and_floating_bar_decoration_effects_bleed_input_region_and_border_gating() {
    let (_tmp, hub) = hub_with_bundled_decorations();
    let dispatcher = ShellDispatcher::noop();
    // 1. Default disabled state: docked bar has tight 30px height, no shadows, default full input.
    let snap_off = apply_pack_and_flags(&hub, "kylver.neon", false, false);
    let ctx_off = context("bar:DP-1", snap_off, (1920.0, 30.0));
    let mut bar = StatusBar::new()
        .with_panel_id("bar:DP-1")
        .into_rune_component(ctx_off)
        .expect("create status bar");
    assert_eq!(
        bar.desired_geometry(OUTPUT, false),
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

    check_shell_only(&mut bar, &hub, &dispatcher);
    check_docked_neon(&mut bar, &hub, &dispatcher);
    switch_to_floating_via_transparent(&mut bar, &hub, &dispatcher);
    check_floating_neon(&mut bar, &hub, &dispatcher);
    check_floating_minimal(&mut bar, &hub, &dispatcher);
    hub.stop();
}

fn assert_input_origin(rect: LogicalRect, x: f32, y: f32) {
    assert!((rect.x - x).abs() < 1e-2);
    assert!((rect.y - y).abs() < 1e-2);
}

fn assert_floating_surface(expanded_float: LogicalRect) {
    assert_eq!(expanded_float.x, 0.0);
    assert_eq!(expanded_float.y, 0.0);
    assert_eq!(expanded_float.width, 1920.0);
}

fn check_shell_only(bar: &mut MountedBar, hub: &ServiceHub, dispatcher: &ShellDispatcher) {
    // 2. #92 enabled ALONE (`shell_inherit_decorations = true`, `bar_decoration_effects = false`):
    //    docked bar must NOT get 4-sided window borders OR decoration bleed!
    let snap_shell_only = apply_pack_and_flags(hub, "kylver.neon", false, true);
    let ctx_shell_only = context("bar:DP-1", snap_shell_only, (1920.0, 30.0));
    bar.on_context(&ctx_shell_only);
    let _ = bar
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("step shell only docked");
    assert_eq!(bar.desired_geometry(OUTPUT, false).height, BAR_HEIGHT);
    assert_eq!(bar.desired_exclusive_zone(false), Some((BarEdge::Top, 30)));
    assert_eq!(bar.input_region(), None);
    assert!(
        !has_four_sided_border_near(
            bar.cpu_runtime().instances(),
            [0.0, 0.0, 1920.0, BAR_HEIGHT]
        ),
        "docked bar must NEVER receive 4-sided window borders under #92"
    );
}

fn check_docked_neon(bar: &mut MountedBar, hub: &ServiceHub, dispatcher: &ShellDispatcher) {
    // 3. #63 enabled (`bar_decoration_effects = true`) with `kylver.neon` on DOCKED bar:
    //    - surface height expands by unclipped shadow/glow bleed (30 + 46 = 76px)
    //    - exclusive zone remains strictly 30px (bar height only, NOT bleed!)
    //    - input_region covers ONLY the visible bar rect (0, 0, 1920, 30) so bleed is click-through
    //    - docked bar still has NO 4-sided window borders
    //    - Rune emits both outer shadow/glow and inner rim glow instances
    let snap_bar_on = apply_pack_and_flags(hub, "kylver.neon", true, true);
    let expanded_docked = {
        let pre_ctx = context("bar:DP-1", snap_bar_on.clone(), (1920.0, 30.0));
        bar.on_context(&pre_ctx);
        bar.desired_geometry(OUTPUT, false)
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
    let sized_docked_ctx = context(
        "bar:DP-1",
        snap_bar_on,
        (expanded_docked.width, expanded_docked.height),
    );
    bar.on_context(&sized_docked_ctx);
    let _ = bar
        .step_frame(2.0 / 60.0, dispatcher)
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
    assert_input_origin(docked_input[0], 0.0, 0.0);
    assert!((docked_input[0].width - 1920.0).abs() < 1e-2);
    assert!(
        (docked_input[0].height - BAR_HEIGHT).abs() < 1e-2,
        "input region height must match bar height (30px) so bleed below y=30 is click-through, got {:?}",
        docked_input[0]
    );
}

fn switch_to_floating_via_transparent(
    bar: &mut MountedBar,
    hub: &ServiceHub,
    dispatcher: &ShellDispatcher,
) {
    // 4. Transparent mode (`BarBackgroundMode::Transparent`) suppresses bar chrome, effects,
    //    bleed expansion, and custom input region even while #63 is enabled.
    let mut cfg = hub.snapshot().config;
    cfg.bar.background = BarBackgroundMode::Transparent;
    hub.set_config(cfg.clone());
    let snap_trans = hub.snapshot();
    let trans_ctx = context("bar:DP-1", snap_trans, (1920.0, 30.0));
    bar.on_context(&trans_ctx);
    assert_eq!(bar.desired_geometry(OUTPUT, false).height, BAR_HEIGHT);
    assert_eq!(bar.input_region(), None);
    bar.set_viewport((1920.0, BAR_HEIGHT), 1.0);
    step_and_settle(bar, dispatcher);
    assert_eq!(
        count_shadow_instances(bar.cpu_runtime().instances()),
        (0, 0),
        "Transparent bar mode must suppress inherited shadow & glow effects"
    );

    // 5. Floating bar + #92 (`shell_inherit_decorations = true`, `bar_decoration_effects = false`):
    //    inherits FULL 4-sided window border (2.5px neon gradient) + shadow + glow, expands
    //    surface for unclipped bleed on all sides, reserves 38px without bleed, and restricts
    //    input_region strictly to the floating pill rect (10, 8, 1900, 30).
    cfg.bar.background = BarBackgroundMode::Opaque;
    cfg.bar.floating = true;
    cfg.bar.floating_margin_x = 10.0;
    cfg.bar.floating_margin_y = 8.0;
    hub.set_config(cfg);
}

fn check_floating_neon(bar: &mut MountedBar, hub: &ServiceHub, dispatcher: &ShellDispatcher) {
    let snap_float = apply_pack_and_flags(hub, "kylver.neon", false, true);
    let pre_float_ctx = context("bar:DP-1", snap_float.clone(), (1920.0, 30.0));
    bar.on_context(&pre_float_ctx);
    let expanded_float = bar.desired_geometry(OUTPUT, true);
    assert_floating_surface(expanded_float);
    assert!(
        expanded_float.height >= BAR_HEIGHT + 8.0 + 46.0 - 1e-3,
        "floating bar surface must reserve outer (8px) + inward (46px) bleed, got {expanded_float:?}"
    );
    assert_eq!(bar.desired_exclusive_zone(true), Some((BarEdge::Top, 38)));
    assert_eq!(bar.desired_exclusive_zone(false), Some((BarEdge::Top, 30)));
    bar.set_viewport((expanded_float.width, expanded_float.height), 1.0);
    let sized_float_ctx = context(
        "bar:DP-1",
        snap_float,
        (expanded_float.width, expanded_float.height),
    );
    bar.on_context(&sized_float_ctx);
    let _ = bar
        .step_frame(4.0 / 60.0, dispatcher)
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
    assert_input_origin(float_input[0], 10.0, 8.0);
    assert!((float_input[0].width - 1900.0).abs() < 1e-2);
    assert!((float_input[0].height - BAR_HEIGHT).abs() < 1e-2);
}

fn check_floating_minimal(bar: &mut MountedBar, hub: &ServiceHub, dispatcher: &ShellDispatcher) {
    // 6. Live switch to `kylver.minimal` updates the mounted bar without restart:
    //    bleed drops to 0, geometry shrinks to exact pill rect (10, 8, 1900, 30), shadows vanish,
    //    input_region returns to None, and border drops to crisp 1px hairline.
    let snap_min = apply_pack_and_flags(hub, "kylver.minimal", true, true);
    let min_ctx = context("bar:DP-1", snap_min, (1900.0, BAR_HEIGHT));
    bar.on_context(&min_ctx);
    assert_eq!(
        bar.desired_geometry(OUTPUT, true),
        LogicalRect {
            x: 10.0,
            y: 8.0,
            width: 1900.0,
            height: BAR_HEIGHT,
        }
    );
    assert_eq!(bar.input_region(), None);
    bar.set_viewport((1900.0, BAR_HEIGHT), 1.0);
    step_and_settle(bar, dispatcher);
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
    let ctx_off = context(START_MENU_ID, snap_off, (1280.0, 900.0));
    panel.on_context(&ctx_off);
    let _ = panel
        .step_frame(0.0, &dispatcher)
        .expect("step start menu off");
    let (_, inner_off) = count_shadow_instances(panel.cpu_runtime().instances());
    assert_eq!(inner_off, 0, "default Start Menu has no inner rim glow");

    // 2. Enable #92 with `kylver.neon`: Start Menu inherits 2.5px neon border + outer & inner glow.
    let snap_neon = apply_pack_and_flags(&hub, "kylver.neon", false, true);
    let ctx_neon = context(START_MENU_ID, snap_neon, (1280.0, 900.0));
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
    let ctx_min = context(START_MENU_ID, snap_min, (1280.0, 900.0));
    panel.on_context(&ctx_min);
    // Rune animates retiring shadows when the new theme removes them.
    step_and_settle(&mut panel, &dispatcher);
    assert_eq!(
        count_shadow_instances(panel.cpu_runtime().instances()),
        (0, 0),
        "minimal decoration pack must remove drop shadows and glows from Start Menu live"
    );

    hub.stop();
}

fn write_demo_extension(ext_tmp: &TempDir) {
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
}

fn load_extensions(ext_tmp: &TempDir) -> Arc<Mutex<ExtensionManager>> {
    let mut mgr_raw = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(ext_tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr_raw.discover_and_load().is_empty());
    Arc::new(Mutex::new(mgr_raw))
}

struct DecorationPacks {
    off: ShellSnapshot,
    neon: ShellSnapshot,
    minimal: ShellSnapshot,
}

impl DecorationPacks {
    fn check_live_inheritance(
        &self,
        surface: impl kylver_shell_core::ShellComponent + 'static,
        id: &str,
        dispatcher: &ShellDispatcher,
    ) -> ComponentPanelDriver {
        let ctx = |snap: &ShellSnapshot| context(id, snap.clone(), (1280.0, 720.0));
        let mut driver =
            ComponentPanelDriver::new(Box::new(surface), ctx(&self.off), dispatcher.clone())
                .unwrap_or_else(|err| panic!("mount {id}: {err:?}"));
        let _ = driver.step_frame(0.0, dispatcher).expect("step off");
        assert_eq!(
            count_shadow_instances(driver.cpu_runtime().instances()).1,
            0
        );

        driver.on_context(&ctx(&self.neon));
        let _ = driver
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("step neon");
        let (outer, inner) = count_shadow_instances(driver.cpu_runtime().instances());
        assert!(
            outer >= 2 && inner >= 1,
            "{id} must inherit neon shadows + outer/inner glows, got ({outer}, {inner})"
        );

        driver.on_context(&ctx(&self.minimal));
        step_and_settle(&mut driver, dispatcher);
        assert_eq!(
            count_shadow_instances(driver.cpu_runtime().instances()),
            (0, 0)
        );
        driver
    }
}

#[test]
fn luau_panel_modal_and_hud_surfaces_inherit_window_decorations_live() {
    let (_tmp, hub) = hub_with_bundled_decorations();
    let ext_tmp = TempDir::new().expect("ext tempdir");

    write_demo_extension(&ext_tmp);
    let mgr = load_extensions(&ext_tmp);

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

    let packs = DecorationPacks {
        off: apply_pack_and_flags(&hub, "kylver.neon", false, false),
        neon: apply_pack_and_flags(&hub, "kylver.neon", false, true),
        minimal: apply_pack_and_flags(&hub, "kylver.minimal", false, true),
    };
    // 1. LuauPanelSurface
    let panel_surface =
        LuauPanelSurface::new(Arc::clone(&mgr), popups, anchors, dispatcher.clone());
    let _panel = packs.check_live_inheritance(panel_surface, LUAU_PANEL_SURFACE_ID, &dispatcher);
    // 2. LuauModalSurface
    let modal_surface = LuauModalSurface::new(Arc::clone(&mgr), active_modal, dispatcher.clone());
    let _modal = packs.check_live_inheritance(modal_surface, LUAU_MODAL_SURFACE_ID, &dispatcher);
    // 3. LuauHudSurface
    let hud_surface = LuauHudSurface::new(Arc::clone(&mgr), dispatcher.clone());
    let _hud = packs.check_live_inheritance(hud_surface, LUAU_HUD_SURFACE_ID, &dispatcher);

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
        context(NOTIFICATION_TOAST_SURFACE_ID, snap_off, (1440.0, 900.0)),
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
    driver.on_context(&context(
        NOTIFICATION_TOAST_SURFACE_ID,
        snap_neon,
        (1440.0, 900.0),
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
    driver.on_context(&context(
        NOTIFICATION_TOAST_SURFACE_ID,
        snap_min,
        (1440.0, 900.0),
    ));
    step_and_settle(&mut driver, &dispatcher);
    assert_eq!(
        count_shadow_instances(driver.cpu_runtime().instances()),
        (0, 0)
    );

    hub.stop();
}

fn write_clock_extension(ext_tmp: &TempDir) {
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
}

fn check_bar_bounds(rect: LogicalRect, geometry: LogicalRect) {
    assert!(rect.y >= 0.0 && rect.y + rect.height <= geometry.height + 1e-2);
}

struct BarPlacement {
    edge: BarEdge,
    local_y: f32,
}

#[test]
fn floating_bar_components_follow_live_edge_and_margin_changes() {
    use kylver_shell_ui::{LuauBarExtensions, LuauStatusBar};

    let tmp = TempDir::new().expect("bar ext tempdir");
    write_clock_extension(&tmp);
    let dispatcher = ShellDispatcher::noop();
    let composer = LuauBarExtensions::new(
        load_extensions(&tmp),
        Arc::new(BarAnchorRegistry::new()),
        dispatcher.clone(),
    );
    let mut snap = ServiceHub::offline().snapshot();
    let ctx = context("bar", snap.clone(), OUTPUT);
    let mut rust = StatusBar::new()
        .into_rune_component(ctx.clone())
        .expect("mount Rune bar");
    let mut component =
        ComponentPanelDriver::new(Box::new(StatusBar::new()), ctx.clone(), dispatcher.clone())
            .expect("mount component bar");
    let mut luau = ComponentPanelDriver::new(
        Box::new(LuauStatusBar::new("bar", composer)),
        ctx,
        dispatcher,
    )
    .expect("mount Luau bar");
    snap.config.bar.floating = true;
    for (edge, thickness, span) in [
        (BarEdge::Top, 30, 38),
        (BarEdge::Bottom, 30, 39),
        (BarEdge::Left, 32, 49),
        (BarEdge::Right, 32, 50),
    ] {
        snap.config.bar.position = edge;
        snap.config.bar.floating_margin_y = if edge == BarEdge::Top { 7.5 } else { 8.5 };
        snap.config.bar.floating_margin_x = if edge == BarEdge::Left { 16.5 } else { 17.5 };
        let ctx = context("bar", snap.clone(), OUTPUT);
        for driver in [&mut rust as &mut dyn PanelDriver, &mut component, &mut luau] {
            driver.on_context(&ctx);
            assert_eq!(driver.desired_exclusive_zone(true), Some((edge, span)));
            assert_eq!(
                driver.desired_exclusive_zone(false),
                Some((edge, thickness))
            );
            driver.set_visible(false);
            assert_eq!(driver.desired_exclusive_zone(true), None);
            driver.set_visible(true);
            assert_eq!(driver.desired_exclusive_zone(true), Some((edge, span)));
        }
    }
}

fn check_status_bar(
    snap: &ShellSnapshot,
    edge: BarEdge,
    dispatcher: &ShellDispatcher,
) -> (ComponentPanelDriver, f32) {
    // 1. `StatusBar` mounted via `ComponentPanelDriver`
    let sb_ctx = context("bar:DP-1", snap.clone(), (1920.0, BAR_HEIGHT));
    let mut sb_driver = ComponentPanelDriver::new(
        Box::new(StatusBar::new().with_panel_id("bar:DP-1")),
        sb_ctx,
        dispatcher.clone(),
    )
    .expect("mount StatusBar via ComponentPanelDriver");

    let sb_geom = sb_driver.desired_geometry(OUTPUT, false);
    assert!(
        sb_geom.height >= BAR_HEIGHT + 46.0 - 1e-3,
        "StatusBar ComponentPanelDriver on {edge:?} must expand height for neon bleed, got {sb_geom:?}"
    );
    assert_eq!(sb_driver.desired_exclusive_zone(false), Some((edge, 30)));
    if edge == BarEdge::Bottom {
        assert!(
            (sb_geom.y + sb_geom.height - OUTPUT.1).abs() < 1e-3,
            "Bottom StatusBar must stay flush with bottom edge: {sb_geom:?}"
        );
    }
    sb_driver.set_viewport((sb_geom.width, sb_geom.height), 1.0);
    sb_driver.on_context(&context(
        "bar:DP-1",
        snap.clone(),
        (sb_geom.width, sb_geom.height),
    ));
    step_and_settle(&mut sb_driver, dispatcher);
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
    check_bar_bounds(sb_input[0], sb_geom);
    (sb_driver, expected_local_y)
}

fn check_luau_bar(
    luau_bar: kylver_shell_ui::LuauStatusBar,
    snap: ShellSnapshot,
    placement: BarPlacement,
    dispatcher: &ShellDispatcher,
) {
    let BarPlacement {
        edge,
        local_y: expected_local_y,
    } = placement;
    let lb_ctx = context("luau-bar:DP-1", snap.clone(), (1920.0, BAR_HEIGHT));
    let mut lb_driver = ComponentPanelDriver::new(Box::new(luau_bar), lb_ctx, dispatcher.clone())
        .expect("mount LuauStatusBar via ComponentPanelDriver");

    let lb_geom = lb_driver.desired_geometry(OUTPUT, false);
    assert!(
        lb_geom.height >= BAR_HEIGHT + 46.0 - 1e-3,
        "LuauStatusBar on {edge:?} must expand height for neon bleed, got {lb_geom:?}"
    );
    assert_eq!(lb_driver.desired_exclusive_zone(false), Some((edge, 30)));
    if edge == BarEdge::Bottom {
        assert!(
            (lb_geom.y + lb_geom.height - OUTPUT.1).abs() < 1e-3,
            "Bottom LuauStatusBar must stay flush with bottom edge: {lb_geom:?}"
        );
    }
    lb_driver.set_viewport((lb_geom.width, lb_geom.height), 1.0);
    lb_driver.on_context(&context(
        "luau-bar:DP-1",
        snap,
        (lb_geom.width, lb_geom.height),
    ));
    step_and_settle(&mut lb_driver, dispatcher);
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
    check_bar_bounds(lb_input[0], lb_geom);
}

#[test]
fn component_panel_driver_bars_expand_geometry_and_clamp_input_region_on_top_and_bottom() {
    use kylver_shell_ui::{LuauBarExtensions, LuauStatusBar};

    let (_tmp, hub) = hub_with_bundled_decorations();
    let ext_tmp = TempDir::new().expect("bar ext tempdir");
    write_clock_extension(&ext_tmp);
    let mgr = load_extensions(&ext_tmp);

    let dispatcher = ShellDispatcher::noop();

    for edge in [BarEdge::Top, BarEdge::Bottom] {
        let mut cfg = hub.snapshot().config;
        cfg.bar.position = edge;
        cfg.bar.floating = false;
        cfg.bar.background = BarBackgroundMode::Opaque;
        hub.set_config(cfg);
        let snap = apply_pack_and_flags(&hub, "kylver.neon", true, false);

        let (_status_bar, expected_local_y) = check_status_bar(&snap, edge, &dispatcher);
        // 2. `LuauStatusBar` mounted via `ComponentPanelDriver`
        let composer = LuauBarExtensions::new(
            Arc::clone(&mgr),
            Arc::new(BarAnchorRegistry::new()),
            dispatcher.clone(),
        );
        let luau_bar = LuauStatusBar::new("luau-bar:DP-1", composer);
        check_luau_bar(
            luau_bar,
            snap,
            BarPlacement {
                edge,
                local_y: expected_local_y,
            },
            &dispatcher,
        );
    }

    hub.stop();
}

fn render_lock_card(cfg: &LockRuntimeConfig) -> rune::Runtime<LockSurfaceState> {
    let state = LockSurfaceState::new(1, "eDP-1".to_owned(), 1280, 720, true, cfg, None);
    let mut rt = rune::Runtime::new(
        state,
        kylver_shell_ui::lock_screen_view,
        (1280.0, 720.0),
        rune::Env::new(false, 1.0),
    );
    rt.frame(1.0 / 60.0);
    rt
}

fn apply_window_style_profile(tokens: &mut kylver_tokens::SemanticTokens, vivid: bool) {
    use kylver_tokens::{
        BorderStyleOverride, GlowLayerOverride, GlowStyleOverride, ShadowStyleOverride,
        StyleColorRef, WindowStyleState,
    };
    let ov = tokens
        .window_styles
        .overrides
        .for_state_mut(WindowStyleState::Focused);
    if vivid {
        ov.border = Some(BorderStyleOverride {
            enabled: Some(true),
            thickness: Some(2.5),
            color: Some(StyleColorRef::hex_rgb(0x73, 0xba, 0xde)),
            ..BorderStyleOverride::default()
        });
        ov.glow = Some(GlowStyleOverride {
            enabled: Some(true),
            outer: Some(GlowLayerOverride {
                blur: Some(14.0),
                spread: Some(2.0),
                opacity: Some(0.45),
                color: Some(StyleColorRef::hex_rgb(0x73, 0xba, 0xde)),
                ..GlowLayerOverride::default()
            }),
            inner: Some(GlowLayerOverride {
                blur: Some(6.0),
                spread: Some(0.0),
                opacity: Some(0.30),
                color: Some(StyleColorRef::hex_rgb(0xc5, 0xa3, 0xff)),
                ..GlowLayerOverride::default()
            }),
            ..GlowStyleOverride::default()
        });
        ov.shadow = Some(ShadowStyleOverride {
            enabled: Some(true),
            ..ShadowStyleOverride::default()
        });
    } else {
        ov.border = Some(BorderStyleOverride {
            enabled: Some(true),
            thickness: Some(1.0),
            color: Some(StyleColorRef::hex_rgb(0x48, 0x59, 0x66)),
            ..BorderStyleOverride::default()
        });
        ov.glow = Some(GlowStyleOverride {
            enabled: Some(false),
            ..GlowStyleOverride::default()
        });
        ov.shadow = Some(ShadowStyleOverride {
            enabled: Some(false),
            ..ShadowStyleOverride::default()
        });
    }
}

#[test]
fn lock_screen_view_inherits_window_decoration_chrome_when_enabled() {
    let mut tokens_off = kylver_tokens::SemanticTokens::dark_default();
    apply_window_style_profile(&mut tokens_off, true);
    tokens_off.effects.shell_inherit_decorations = false;

    let cfg_off = LockRuntimeConfig {
        tokens: tokens_off,
        ..LockRuntimeConfig::default()
    };
    let rt_off = render_lock_card(&cfg_off);
    assert_eq!(
        count_shadow_instances(&rt_off.instances).1,
        0,
        "LockScreenView must not emit inner rim glow when shell_inherit_decorations is false"
    );

    let mut tokens_on = kylver_tokens::SemanticTokens::dark_default();
    apply_window_style_profile(&mut tokens_on, true);
    tokens_on.effects.shell_inherit_decorations = true;
    let cfg_on = LockRuntimeConfig {
        tokens: tokens_on,
        ..LockRuntimeConfig::default()
    };
    let rt_on = render_lock_card(&cfg_on);
    let (out_on, in_on) = count_shadow_instances(&rt_on.instances);
    assert!(
        out_on >= 2 && in_on >= 1,
        "LockScreenView auth card must inherit focused shadows + outer/inner glows, got ({out_on}, {in_on})"
    );
    let auth_rect = rt_on
        .presented("lock-auth-card")
        .expect("lock-auth-card rect")
        .0;
    assert!(
        max_border_width_near(&rt_on.instances, auth_rect) >= 2.0,
        "LockScreenView auth card must inherit focused 2.5px border width"
    );

    let mut tokens_flat = kylver_tokens::SemanticTokens::dark_default();
    apply_window_style_profile(&mut tokens_flat, false);
    tokens_flat.effects.shell_inherit_decorations = true;
    let cfg_flat = LockRuntimeConfig {
        tokens: tokens_flat,
        ..LockRuntimeConfig::default()
    };
    let rt_flat = render_lock_card(&cfg_flat);
    assert_eq!(
        count_shadow_instances(&rt_flat.instances),
        (0, 0),
        "LockScreenView auth card with shadows and glows disabled must emit zero shadows and glows"
    );
}
