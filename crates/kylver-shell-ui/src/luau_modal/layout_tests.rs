// SPDX-License-Identifier: MIT

use std::sync::mpsc;

use kylver_luau::{ModalChrome, ModalPlacement, NoopHostBridge};
use kylver_services::ServiceHub;
use serde_json::json;
use tempfile::TempDir;

use super::picker_fixture::PickerMockBridge;
use super::*;

mod menu_dialog;
mod polkit;

fn test_component_host_view(host: &ComponentHost, cx: &mut Cx<ComponentHost>) -> El {
    host.component.view(&host.ctx, cx)
}

struct ModalLayoutHarness {
    runtime: kylver_shell_core::CpuPanelRuntime<ComponentHost>,
    dispatcher: ShellDispatcher,
    glass: kylver_protocol::shm_ring::PanelGlassSpec,
}

impl ModalLayoutHarness {
    fn new(
        surface: LuauModalSurface,
        initial_ctx: SurfaceContext,
        dispatcher: ShellDispatcher,
    ) -> Self {
        let glass = surface.spec().glass_spec();
        let logical_size = initial_ctx.logical_size;
        let scale = initial_ctx.scale;
        let mut component: Box<dyn ShellComponent> = Box::new(surface);
        component.on_context(&initial_ctx);
        let host = ComponentHost::new(component, initial_ctx, dispatcher.clone());
        let runtime = kylver_shell_core::CpuPanelRuntime::new(
            LUAU_MODAL_SURFACE_ID,
            host,
            test_component_host_view,
            logical_size,
            scale,
        )
        .expect("create modal CpuPanelRuntime");
        Self {
            runtime,
            dispatcher,
            glass,
        }
    }

    fn set_viewport_and_context(&mut self, ctx: SurfaceContext) {
        self.runtime.set_viewport(ctx.logical_size, ctx.scale);
        let _ = self.runtime.update_state(|host, _tx| {
            host.ctx = ctx;
            host.component.on_context(&host.ctx);
            true
        });
    }

    fn open_modal(&mut self, args: &[String]) {
        let dispatcher = self.dispatcher.clone();
        let mut result = None;
        let _ = self.runtime.update_state(|host, _tx| {
            result = Some(host.component.on_command("open", args, &dispatcher));
            true
        });
        let res = result
            .expect("command executed")
            .unwrap_or_else(|e| panic!("open modal {args:?} failed: {e}"));
        assert_eq!(res["visible"], json!(true));
    }

    fn step(&mut self, dt: f64) {
        let _ = self
            .runtime
            .step_frame(dt, self.glass)
            .expect("step modal frame");
    }

    fn settle_and_step(&mut self) {
        self.runtime.runtime_mut().settle_all();
        self.runtime.mark_dirty();
        self.step(1.0 / 60.0);
    }

    fn click(&mut self, x: f32, y: f32) {
        self.runtime.pointer_move(x, y);
        self.runtime
            .pointer_button(x, y, rune::PointerButton::Primary, true);
        self.runtime
            .pointer_button(x, y, rune::PointerButton::Primary, false);
        self.step(1.0 / 60.0);
    }

    fn element_info(&self, key: &str) -> rune::ElementInfo {
        self.runtime
            .runtime()
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some(key) && !el.exiting)
            .unwrap_or_else(|| {
                let keys: Vec<String> = self
                    .runtime
                    .runtime()
                    .elements()
                    .into_iter()
                    .filter_map(|e| e.key)
                    .collect();
                panic!("missing element `{key}`; present keys: {keys:?}")
            })
    }

    fn element_rect(&self, key: &str) -> [f32; 4] {
        self.element_info(key).rect
    }

    fn element_target(&self, key: &str) -> [f32; 4] {
        self.element_info(key).target
    }
}

fn bundled_extensions_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn assert_centered_in_viewport(label: &str, rect: [f32; 4], viewport: (f32, f32), tolerance: f32) {
    let [x, y, w, h] = rect;
    assert!(
        w > 0.0 && h > 0.0,
        "{label}: expected positive dimensions, got rect={rect:?}"
    );
    assert!(
        x >= -tolerance
            && y >= -tolerance
            && x + w <= viewport.0 + tolerance
            && y + h <= viewport.1 + tolerance,
        "{label}: rect={rect:?} overflowed viewport={viewport:?}"
    );
    let center_x = x + w * 0.5;
    let center_y = y + h * 0.5;
    let expected_cx = viewport.0 * 0.5;
    let expected_cy = viewport.1 * 0.5;
    assert!(
        (center_x - expected_cx).abs() <= tolerance,
        "{label}: horizontally off-center: rect={rect:?} center_x={center_x} expected={expected_cx} viewport={viewport:?}"
    );
    assert!(
        (center_y - expected_cy).abs() <= tolerance,
        "{label}: vertically off-center: rect={rect:?} center_y={center_y} expected={expected_cy} viewport={viewport:?}"
    );
}

fn check_picker_layout(harness: &mut ModalLayoutHarness, tag: &str, size: (f32, f32)) {
    for (modal_id, frame_key, stage_key, expected_fade, hugs_stage) in [
        (
            "kylver.wallpaper-picker",
            "luau-modal-frameless:kylver.wallpaper-picker",
            "wp-carousel-stage",
            96.0_f32,
            true,
        ),
        (
            "kylver.theme-picker",
            "luau-modal-frameless:kylver.theme-picker",
            "theme-carousel-stage",
            40.0_f32,
            false,
        ),
    ] {
        harness.open_modal(&[modal_id.to_owned()]);
        harness.step(1.0 / 60.0);

        // Immediate layout target must already be centered on frame 0.
        assert_centered_in_viewport(
            &format!("{modal_id} target ({tag})"),
            harness.element_target(frame_key),
            size,
            1.5,
        );

        // Settled rendered rect must match target and keep the full carousel stage centered.
        harness.settle_and_step();
        let frame_rect = harness.element_rect(frame_key);
        let stage_rect = harness.element_rect(stage_key);
        if tag == "1080p@1x" {
            let instances = &harness.runtime.runtime().instances;
            assert!(
                instances.iter().any(|instance| {
                    rune::render::unpack_fade(instance.fade).0
                        == [expected_fade, 0.0, expected_fade, 0.0]
                }),
                "{modal_id} must paint both horizontal fades"
            );
        }

        assert_centered_in_viewport(&format!("{modal_id} frame ({tag})"), frame_rect, size, 1.5);
        assert!(
            (stage_rect[0] + stage_rect[2] * 0.5 - size.0 * 0.5).abs() <= 1.5,
            "{modal_id} stage ({tag}) horizontally off-center: stage={stage_rect:?} viewport={size:?}"
        );
        assert!(
            stage_rect[0] >= -1.0 && stage_rect[0] + stage_rect[2] <= size.0 + 1.0,
            "{modal_id} stage ({tag}) overflowed viewport horizontally: stage={stage_rect:?} viewport={size:?}"
        );
        // Frame width must hug the carousel stage (or stage + flanked nav gutters for theme-picker).
        let width_matches = if hugs_stage {
            (frame_rect[2] - stage_rect[2]).abs() <= 2.0
        } else {
            frame_rect[2] >= stage_rect[2]
        };
        assert!(
            width_matches && frame_rect[2] > 1000.0,
            "{modal_id} frame ({tag}) width should hug carousel stage: frame={frame_rect:?} stage={stage_rect:?}"
        );
    }
}

#[test]
fn wallpaper_and_theme_pickers_are_centered_across_standard_and_hidpi_viewports() {
    let bridge = Arc::new(PickerMockBridge::populated());
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
    let errs = mgr.discover_and_load();
    assert!(errs.is_empty(), "bundled extension load errors: {errs:?}");

    let exts = Arc::new(Mutex::new(mgr));
    let active_modal = ActiveModalState::new();
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface =
        LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

    let hub = ServiceHub::offline();
    seed_picker_surface_fixtures(&surface);
    let mut snap = hub.snapshot();
    snap.theme.tokens.motion.animations_enabled = false;
    let snap = Arc::new(snap);

    let initial_output = kylver_shell_core::OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let initial_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::clone(&snap),
        Some(initial_output),
        (1920.0, 1080.0),
        1.0,
        true,
    );
    let mut harness = ModalLayoutHarness::new(surface, initial_ctx, dispatcher);

    // Standard 1080p, 1440p @ 1.5x (logical 1707x960 and 2560x1440), and 4K @ 2.0x / 1.0x.
    let viewports = [
        ("1080p@1x", "DP-1", (1920.0_f32, 1080.0_f32), 1.0_f32),
        ("1440p@1.5x-logical", "DP-2", (1707.0, 960.0), 1.5),
        ("1440p@1.5x-native", "DP-2", (2560.0, 1440.0), 1.5),
        ("4K@2x-logical", "HDMI-A-1", (1920.0, 1080.0), 2.0),
        ("4K@1x-native", "HDMI-A-1", (3840.0, 2160.0), 1.0),
    ];

    for (tag, out_name, size, scale) in viewports {
        let output = kylver_shell_core::OutputInfo::new(1, out_name, size.0, size.1, scale, 60_000);
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::clone(&snap),
            Some(output),
            size,
            scale,
            true,
        );
        harness.set_viewport_and_context(ctx);

        check_picker_layout(&mut harness, tag, size);
    }

    hub.stop();
}

fn seed_picker_surface_fixtures(surface: &LuauModalSurface) {
    let themes = ["tokyo-night", "catppuccin", "gruvbox", "nord", "rose-pine"]
        .into_iter()
        .enumerate()
        .map(|(idx, slug)| kylver_services::ThemeCatalogEntry {
            slug: slug.to_owned(),
            name: slug.to_owned(),
            dir: format!("/nonexistent/themes/{slug}"),
            is_user: false,
            is_stock: true,
            ownership: kylver_services::ThemeOwnership::Stock,
            origin_stock: None,
            cloned_from: None,
            deletable: false,
            is_active: idx == 2,
            is_light: false,
            preview_path: None,
            preview_file_size: None,
            thumbnail_path: None,
            background_count: 1,
            palette: kylver_services::ThemePaletteSummary::from_tokens(
                &kylver_tokens::SemanticTokens::dark_default(),
            ),
        })
        .collect();
    let wallpapers = (1..=5)
        .map(|i| kylver_services::WallpaperCatalogEntry {
            path: format!("/nonexistent/wallpaper-{i}.png"),
            filename: format!("wallpaper-{i}.png"),
            label: format!("Wallpaper {i}"),
            theme_slug: "tokyo-night".to_owned(),
            is_user: false,
            is_video: false,
            is_hdr: false,
            is_active: i == 3,
            thumbnail_path: None,
            width: Some(1920),
            height: Some(1080),
            file_size: Some(128_000),
        })
        .collect();
    let _ = surface
        .native_theme_picker
        .state_handle()
        .lock()
        .expect("theme state")
        .reduce(crate::theme_picker::ThemePickerAction::SyncThemes(themes));
    let _ = surface
        .native_wallpaper_picker
        .state_handle()
        .lock()
        .expect("wp state")
        .reduce(crate::wallpaper_picker::WallpaperPickerAction::SyncWallpapers(wallpapers));
}

fn compact_picker(hub: &ServiceHub, size: (f32, f32), args: &[String]) -> ModalLayoutHarness {
    let bridge = Arc::new(PickerMockBridge::populated());
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
    assert!(mgr.discover_and_load().is_empty());
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface = LuauModalSurface::new(
        Arc::new(Mutex::new(mgr)),
        ActiveModalState::new(),
        dispatcher.clone(),
    );
    seed_picker_surface_fixtures(&surface);
    let output = kylver_shell_core::OutputInfo::new(1, "DP-1", size.0, size.1, 1.0, 60_000);
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(hub.snapshot()),
        Some(output),
        size,
        1.0,
        true,
    );
    let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);
    harness.open_modal(args);
    harness.step(1.0 / 60.0);
    harness.settle_and_step();
    harness
}

#[test]
fn narrow_wallpaper_fades_stop_before_the_selected_card() {
    let hub = ServiceHub::offline();
    let harness = compact_picker(&hub, (480.0, 480.0), &["kylver.wallpaper-picker".into()]);
    let [x, _, width, _] = harness.element_rect("wp-carousel-stage");
    let [left, _, card_width, _] = harness.element_rect("wp-card:/nonexistent/wallpaper-3.png");
    let margin = (left - x).min(x + width - left - card_width);
    let fades = harness
        .runtime
        .runtime()
        .instances
        .iter()
        .map(|instance| rune::render::unpack_fade(instance.fade).0);
    let mut saw_fade = false;
    for [l, _, r, _] in fades {
        assert!(
            l <= margin && r <= margin,
            "fades {l}/{r} exceed {margin}px"
        );
        saw_fade |= l > 0.0 && r > 0.0;
    }
    assert!(saw_fade, "narrow stage lost its edge fades");
    hub.stop();
}

#[test]
fn compact_theme_picker_keeps_named_choices_and_rail_inside_its_height_budget() {
    let hub = ServiceHub::offline();
    let harness = compact_picker(
        &hub,
        (640.0, 360.0),
        &["kylver.theme-picker".into(), r#"{"filter":"o"}"#.into()],
    );
    assert_compact_theme_layout(&harness);
    let names = harness.runtime.runtime().a11y_json();
    for (part, label) in [
        ("card:gruvbox", "Apply gruvbox, selected"),
        ("card:nord", "Select nord, not selected"),
        ("dot-active", "gruvbox, selected"),
        ("dot:3", "Go to nord, not selected"),
    ] {
        let key = format!("theme-{part}");
        assert_eq!(
            harness.element_info(&key).label.as_deref(),
            Some(label),
            "{key}"
        );
        assert!(
            names.contains(&format!("\"{label}\"")),
            "missing {label}: {names}"
        );
    }
    hub.stop();
}

#[test]
fn compact_theme_footer_fits_enlarged_name_above_swatches() {
    let hub = ServiceHub::offline();
    let mut harness = compact_picker(
        &hub,
        (640.0, 360.0),
        &["kylver.theme-picker".into(), r#"{"filter":"o"}"#.into()],
    );
    let _ = harness.runtime.update_state(|host, _| {
        let snap = Arc::make_mut(&mut host.ctx.snapshot);
        snap.theme.tokens.typography.base_size = 12.0 * 2.5;
        host.component.on_context(&host.ctx);
        true
    });
    harness.settle_and_step();
    assert_compact_theme_layout(&harness);

    let part = |id| harness.element_info(&format!("theme-{id}:gruvbox"));
    let [_, top, _, height] = part("footer").rect;
    let name = part("name");
    let [_, y, _, h] = name.rect;
    let style = harness
        .runtime
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| el.path.starts_with(&name.path) && !el.exiting)
        .find_map(|el| el.text_style)
        .expect("theme name typography");
    let [_, swatches, _, strip] = part("swatches").rect;
    assert_eq!(style.size, 37.5);
    assert!(h >= style.line_height, "name height {h} clips {style:?}");
    assert!(
        y >= top && y + h <= swatches,
        "name outside footer or overlapping swatches"
    );
    assert!(strip > 0.0 && swatches + strip <= top + height);
    hub.stop();
}

fn assert_compact_theme_layout(harness: &ModalLayoutHarness) {
    let mut bottom = 27.0; // the centered 85% of 360px is [27, 333]
    for part in ["filter-pill", "card:gruvbox", "dot-rail"] {
        let key = format!("theme-{part}");
        let [_, y, _, h] = harness.element_rect(&key);
        assert!(h > 0.0 && y >= bottom, "{part} overlaps previous content");
        bottom = y + h;
        assert!(bottom <= 333.0, "{part} extends to {bottom}");
    }
}

fn assert_hide_dispatched(rx: &mpsc::Receiver<ShellAction>, modal_id: &str, side: &str) {
    let mut saw_hide = false;
    while let Ok(action) = rx.try_recv() {
        if action == ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()) {
            saw_hide = true;
        }
    }
    assert!(
        saw_hide,
        "{modal_id}: {side} scrim click must dispatch HidePanel"
    );
}

fn check_picker_clicks(
    harness: &mut ModalLayoutHarness,
    active_modal: &ActiveModalState,
    rx: &mpsc::Receiver<ShellAction>,
    picker: (&str, &str),
) {
    let (modal_id, frame_key) = picker;
    harness.open_modal(&[modal_id.to_owned()]);
    harness.step(1.0 / 60.0);
    while rx.try_recv().is_ok() {}

    let frame_rect = harness.element_rect(frame_key);
    assert_centered_in_viewport(modal_id, frame_rect, (1920.0, 1080.0), 1.5);

    // Click on non-interactive bottom-right corner inside the frameless wrapper
    // (well beyond the legacy 560px wrapper edge) -> must NOT dismiss.
    let inside_x = frame_rect[0] + frame_rect[2] - 8.0;
    let inside_y = frame_rect[1] + frame_rect[3] - 4.0;
    harness.click(inside_x, inside_y);
    assert!(
        active_modal.is_open(),
        "{modal_id}: clicking inside centered frameless modal at ({inside_x}, {inside_y}) must not dismiss"
    );

    // Click outside on the dimmed scrim (top, left, and right margins) -> must dismiss.
    let scrim_points = [
        ("top", 960.0_f32, (frame_rect[1] * 0.5).max(8.0)),
        ("left", (frame_rect[0] * 0.5).max(4.0), 540.0),
        (
            "right",
            (frame_rect[0] + frame_rect[2] + (1920.0 - (frame_rect[0] + frame_rect[2])) * 0.5)
                .min(1916.0),
            540.0,
        ),
    ];
    for (side, scrim_x, scrim_y) in scrim_points {
        if !active_modal.is_open() {
            harness.open_modal(&[modal_id.to_owned()]);
            harness.step(1.0 / 60.0);
            harness.settle_and_step();
            while rx.try_recv().is_ok() {}
        }
        harness.click(scrim_x, scrim_y);
        assert!(
            !active_modal.is_open(),
            "{modal_id}: clicking {side} scrim at ({scrim_x}, {scrim_y}) must dismiss"
        );
        assert_hide_dispatched(rx, modal_id, side);
    }
}

#[test]
fn frameless_pickers_dismiss_on_scrim_click_and_preserve_on_interior_click() {
    let bridge = Arc::new(PickerMockBridge::populated());
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
    assert!(mgr.discover_and_load().is_empty());

    let exts = Arc::new(Mutex::new(mgr));
    let active_modal = ActiveModalState::new();
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface =
        LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

    let hub = ServiceHub::offline();
    seed_picker_surface_fixtures(&surface);
    let mut snap = hub.snapshot();
    snap.theme.tokens.motion.animations_enabled = false;
    let output = kylver_shell_core::OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snap),
        Some(output),
        (1920.0, 1080.0),
        1.0,
        true,
    );
    let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);

    for (modal_id, frame_key) in [
        (
            "kylver.wallpaper-picker",
            "luau-modal-frameless:kylver.wallpaper-picker",
        ),
        (
            "kylver.theme-picker",
            "luau-modal-frameless:kylver.theme-picker",
        ),
    ] {
        check_picker_clicks(&mut harness, &active_modal, &rx, (modal_id, frame_key));
    }

    hub.stop();
}

fn check_menu_widths(harness: &mut ModalLayoutHarness) {
    // `kylver.menu-dialog` omits manifest width/height and sizes itself per mode:
    // power = 440px inner, confirm = 440px inner, keybindings = 740px inner (+~28px card chrome).
    for (alias, min_expected_w, max_expected_w) in [
        ("menu.power", 450.0_f32, 490.0_f32),
        ("menu.confirm", 450.0, 490.0),
        ("menu.keybindings", 750.0, 790.0),
    ] {
        harness.open_modal(&[alias.to_owned(), "{}".to_owned()]);
        harness.step(1.0 / 60.0);
        assert_centered_in_viewport(
            &format!("{alias} target"),
            harness.element_target("luau-modal-card:kylver.menu-dialog"),
            (1920.0, 1080.0),
            1.5,
        );
        harness.settle_and_step();

        let card_rect = harness.element_rect("luau-modal-card:kylver.menu-dialog");
        assert_centered_in_viewport(alias, card_rect, (1920.0, 1080.0), 1.5);
        assert!(
            card_rect[2] >= min_expected_w && card_rect[2] <= max_expected_w,
            "{alias}: expected intrinsic card width in [{min_expected_w}, {max_expected_w}], got {card_rect:?}"
        );
    }
}

#[test]
fn card_modals_with_intrinsic_and_explicit_sizes_are_centered_vertically_and_horizontally() {
    let bridge = Arc::new(PickerMockBridge::default());
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
    assert!(mgr.discover_and_load().is_empty());

    let exts = Arc::new(Mutex::new(mgr));
    let active_modal = ActiveModalState::new();
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface =
        LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

    let hub = ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.theme.tokens.motion.animations_enabled = false;
    let snap = Arc::new(snap);
    let output = kylver_shell_core::OutputInfo::new(2, "DP-2", 1920.0, 1080.0, 1.5, 60_000);
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::clone(&snap),
        Some(output),
        (1920.0, 1080.0),
        1.5,
        true,
    );
    let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);

    check_menu_widths(&mut harness);
    // `kylver.wallpaper-picker` empty state (0 wallpapers) must also center cleanly.
    harness.open_modal(&["kylver.wallpaper-picker".to_owned()]);
    harness.step(1.0 / 60.0);
    let empty_rect = harness.element_rect("luau-modal-frameless:kylver.wallpaper-picker");
    assert_centered_in_viewport(
        "wallpaper-picker empty state",
        empty_rect,
        (1920.0, 1080.0),
        1.5,
    );

    // Explicit-width + auto-height bundled card modals must honor explicit widths and center
    // both horizontally and vertically according to their intrinsic content heights.
    for (modal_id, expected_w) in [
        ("kylver.polkit", 500.0_f32),
        ("kylver.emojis", 480.0),
        ("kylver.portal-picker", 560.0),
        ("kylver.clipboard", 760.0),
    ] {
        harness.open_modal(&[modal_id.to_owned()]);
        harness.step(1.0 / 60.0);
        harness.settle_and_step();
        let card_rect = harness.element_rect(&format!("luau-modal-card:{modal_id}"));
        assert_centered_in_viewport(modal_id, card_rect, (1920.0, 1080.0), 1.5);
        assert!(
            (card_rect[2] - expected_w).abs() <= 1.0,
            "{modal_id} must honor explicit width {expected_w}: {card_rect:?}"
        );
    }

    hub.stop();
}

fn assert_modal_blur_matches_card(
    harness: &ModalLayoutHarness,
    label: &str,
    card_rect: [f32; 4],
    tolerance: f32,
) {
    let elements = harness.runtime.runtime().elements();
    let host = &harness.runtime.runtime().state;
    let blur = host
        .component
        .blur_rect(&host.ctx, &elements)
        .unwrap_or_else(|| panic!("{label}: expected blur_rect for card modal"));
    let blur_rect = [
        f64::from(blur.x),
        f64::from(blur.y),
        f64::from(blur.width),
        f64::from(blur.height),
    ];
    for (idx, axis) in ["x", "y", "w", "h"].into_iter().enumerate() {
        let actual = blur_rect[idx];
        let expected = f64::from(card_rect[idx]);
        assert!(
            (actual - expected).abs() <= f64::from(tolerance),
            "{label}: blur_rect.{axis}={actual} != card_rect.{axis}={expected} (blur={blur_rect:?}, card={card_rect:?})"
        );
    }
}

struct ModalCaseSpec<'a> {
    dir_name: &'a str,
    id: &'a str,
    placement: &'a str,
    chrome: &'a str,
    extra: &'a str,
}

fn install_modal_case(tmp: &TempDir, spec: &ModalCaseSpec<'_>) {
    let ext_dir = tmp.path().join(spec.dir_name);
    std::fs::create_dir_all(&ext_dir).expect("mkdir");
    std::fs::write(
        ext_dir.join("manifest.toml"),
        format!(
            r#"
id = "{}"
name = "{}"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "{}"
chrome = "{}"
{}
"#,
            spec.id, spec.id, spec.placement, spec.chrome, spec.extra
        ),
    )
    .expect("manifest");
    std::fs::write(
        ext_dir.join("init.luau"),
        r#"
local M = {}
function M.render_modal(_state, _ctx)
    return ui.col({ ui.text("Modal Body") })
end
return M
"#,
    )
    .expect("script");
}

fn install_placement_cases(tmp: &TempDir) {
    for (dir_name, id, placement, chrome, extra) in [
        (
            "center-fixed",
            "test.center-fixed",
            "center",
            "card",
            "width = 480\nheight = 360",
        ),
        (
            "frameless-clamped",
            "test.frameless-clamped",
            "center",
            "frameless",
            "width = 1280\nheight = 800",
        ),
        (
            "top-dock",
            "test.top-dock",
            "top-dock",
            "card",
            "width = 500\nheight = 240",
        ),
        (
            "bottom-dock",
            "test.bottom-dock",
            "bottom-dock",
            "card",
            "width = 520\nheight = 200",
        ),
        ("fullscreen", "test.fullscreen", "fullscreen", "card", ""),
    ] {
        install_modal_case(
            tmp,
            &ModalCaseSpec {
                dir_name,
                id,
                placement,
                chrome,
                extra,
            },
        );
    }
}

fn check_unsized_envelope() {
    // 5. `resolve_modal_rect` returns max-fraction envelope when width/height are omitted.
    let unsized_spec = ModalSpec {
        placement: ModalPlacement::Center,
        width: None,
        height: None,
        max_width_fraction: 0.94,
        max_height_fraction: 0.85,
        chrome: ModalChrome::Frameless,
        ..ModalSpec::default()
    };
    let env_rect = resolve_modal_rect(&unsized_spec, (1920.0, 1080.0));
    assert!((env_rect.width - 1920.0 * 0.94).abs() <= 0.1);
    assert!((env_rect.height - 1080.0 * 0.85).abs() <= 0.1);
    assert_envelope_center(env_rect);
}

fn assert_envelope_center(env_rect: LogicalRect) {
    assert!((env_rect.x + env_rect.width * 0.5 - 960.0).abs() <= 0.1);
    assert!((env_rect.y + env_rect.height * 0.5 - 540.0).abs() <= 0.1);
}

fn check_docked_cards(harness: &mut ModalLayoutHarness) {
    // 2. TopDock 500x240 -> horizontally centered, y = 44.0.
    harness.open_modal(&["test.top-dock".to_owned()]);
    harness.step(1.0 / 60.0);
    let top_rect = harness.element_rect("luau-modal-card:test.top-dock");
    assert!((top_rect[0] + top_rect[2] * 0.5 - 720.0).abs() <= 1.0);
    assert!(
        (top_rect[1] - 44.0).abs() <= 1.0,
        "top-dock should sit 44px from top: {top_rect:?}"
    );

    // 3. BottomDock 520x200 -> horizontally centered, bottom 24px above viewport bottom.
    harness.open_modal(&["test.bottom-dock".to_owned()]);
    harness.step(1.0 / 60.0);
    let bot_rect = harness.element_rect("luau-modal-card:test.bottom-dock");
    assert!((bot_rect[0] + bot_rect[2] * 0.5 - 720.0).abs() <= 1.0);
    assert!(
        ((bot_rect[1] + bot_rect[3]) - (900.0 - 24.0)).abs() <= 1.0,
        "bottom-dock should sit 24px above bottom: {bot_rect:?}"
    );
}

#[test]
fn explicit_sized_and_docked_modal_placements_and_resolve_modal_rect() {
    let tmp = TempDir::new().expect("tempdir");
    install_placement_cases(&tmp);
    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let exts = Arc::new(Mutex::new(mgr));
    let active_modal = ActiveModalState::new();
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface =
        LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

    let hub = ServiceHub::offline();
    seed_picker_surface_fixtures(&surface);
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);

    // 1. Explicit Center 480x360 on 1440x900 -> [480, 270, 480, 360].
    harness.open_modal(&["test.center-fixed".to_owned()]);
    harness.step(1.0 / 60.0);
    let center_rect = harness.element_rect("luau-modal-card:test.center-fixed");
    assert_centered_in_viewport("center-fixed", center_rect, (1440.0, 900.0), 1.0);
    assert!((center_rect[2] - 480.0).abs() <= 1.0 && (center_rect[3] - 360.0).abs() <= 1.0);

    check_docked_cards(&mut harness);
    // 4. Fullscreen -> covers full [0, 0, 1440, 900].
    harness.open_modal(&["test.fullscreen".to_owned()]);
    harness.step(1.0 / 60.0);
    let fs_rect = harness.element_rect("luau-modal-card:test.fullscreen");
    assert!(
        fs_rect[0].abs() <= 1.0
            && fs_rect[1].abs() <= 1.0
            && (fs_rect[2] - 1440.0).abs() <= 1.0
            && (fs_rect[3] - 900.0).abs() <= 1.0,
        "fullscreen modal must span viewport: {fs_rect:?}"
    );

    check_unsized_envelope();
    hub.stop();
}

struct ReopenCheck<'a> {
    modal_id: &'a str,
    frame_key: &'a str,
    expected_sizes: [(f32, f32); 3],
    check_blur: bool,
}

fn check_modal_reopen_across_outputs(
    harness: &mut ModalLayoutHarness,
    active_modal: &ActiveModalState,
    snap: &Arc<kylver_services::ShellSnapshot>,
    check: &ReopenCheck<'_>,
) {
    for (idx, (out_id, out_name, size, scale)) in [
        (1, "DP-1", (1920.0, 1080.0), 1.0),
        (2, "DP-2", (2560.0, 1440.0), 1.0),
        (3, "eDP-1", (1280.0, 720.0), 1.5),
    ]
    .into_iter()
    .enumerate()
    {
        let out =
            kylver_shell_core::OutputInfo::new(out_id, out_name, size.0, size.1, scale, 60_000);
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::clone(snap),
            Some(out),
            size,
            scale,
            true,
        );
        harness.set_viewport_and_context(ctx);
        harness.open_modal(&[check.modal_id.to_owned()]);
        harness.step(1.0 / 60.0);

        let label = format!("{} reopen on {out_name} {size:?}@{scale}", check.modal_id);
        let pos_rect = harness.element_rect(&format!("luau-modal-pos:{}", check.modal_id));
        assert_centered_in_viewport(&format!("{label} pos"), pos_rect, size, 1.0);
        let frame_rect = harness.element_rect(check.frame_key);
        assert_centered_in_viewport(&format!("{label} frame"), frame_rect, size, 1.0);
        let expected_size = check.expected_sizes[idx];
        assert!(
            (frame_rect[2] - expected_size.0).abs() <= 1.0
                && (frame_rect[3] - expected_size.1).abs() <= 1.0,
            "{label}: expected frame size {expected_size:?} on frame 0, got {frame_rect:?}"
        );
        if check.check_blur {
            assert_modal_blur_matches_card(harness, &label, frame_rect, 1.0);
        }

        let _ = harness.runtime.update_state(|host, _tx| {
            host.component.on_hide();
            true
        });
        active_modal.clear();
    }
}

#[test]
fn reopening_same_modal_on_another_monitor_snaps_centered_on_first_frame() {
    let tmp = TempDir::new().expect("tempdir");
    install_placement_cases(&tmp);

    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(tmp.path().to_path_buf()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());

    let exts = Arc::new(Mutex::new(mgr));
    let active_modal = ActiveModalState::new();
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface =
        LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

    let hub = ServiceHub::offline();
    seed_picker_surface_fixtures(&surface);
    let snap = Arc::new(hub.snapshot());
    let initial_ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::clone(&snap),
        None,
        (1920.0, 1080.0),
        1.0,
        true,
    );
    let mut harness = ModalLayoutHarness::new(surface, initial_ctx, dispatcher);

    check_modal_reopen_across_outputs(
        &mut harness,
        &active_modal,
        &snap,
        &ReopenCheck {
            modal_id: "test.center-fixed",
            frame_key: "luau-modal-card:test.center-fixed",
            expected_sizes: [(480.0, 360.0), (480.0, 360.0), (480.0, 360.0)],
            check_blur: true,
        },
    );
    check_modal_reopen_across_outputs(
        &mut harness,
        &active_modal,
        &snap,
        &ReopenCheck {
            modal_id: "test.frameless-clamped",
            frame_key: "luau-modal-frameless:test.frameless-clamped",
            expected_sizes: [
                (1280.0, 800.0),
                (1280.0, 800.0),
                (1280.0 * 0.92, 720.0 * 0.85),
            ],
            check_blur: false,
        },
    );

    hub.stop();
}

fn make_test_theme_entry(
    slug: &str,
    name: &str,
    active: bool,
    user: bool,
) -> kylver_services::ThemeCatalogEntry {
    kylver_services::ThemeCatalogEntry {
        slug: slug.to_owned(),
        name: name.to_owned(),
        dir: format!("/nonexistent/themes/{slug}"),
        is_user: user,
        is_stock: !user,
        ownership: if user {
            kylver_services::ThemeOwnership::Custom
        } else {
            kylver_services::ThemeOwnership::Stock
        },
        origin_stock: None,
        cloned_from: None,
        deletable: user,
        is_active: active,
        is_light: false,
        preview_path: None,
        preview_file_size: None,
        thumbnail_path: None,
        background_count: 1,
        palette: kylver_services::ThemePaletteSummary::from_tokens(
            &kylver_tokens::SemanticTokens::dark_default(),
        ),
    }
}

fn open_delete_confirm_harness(
    hub: &ServiceHub,
) -> (
    ModalLayoutHarness,
    Arc<Mutex<crate::theme_picker::ThemePickerState>>,
) {
    let bridge = Arc::new(PickerMockBridge::populated());
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
    assert!(mgr.discover_and_load().is_empty());
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let surface = LuauModalSurface::new(
        Arc::new(Mutex::new(mgr)),
        ActiveModalState::new(),
        dispatcher.clone(),
    );
    let theme_state = surface.native_theme_picker.state_handle();
    let _ = theme_state.lock().expect("theme state").reduce(
        crate::theme_picker::ThemePickerAction::SyncThemes(vec![
            make_test_theme_entry("nord", "Nord", true, false),
            make_test_theme_entry("custom-test", "Custom Test", false, true),
        ]),
    );
    let output = kylver_shell_core::OutputInfo::new(1, "DP-1", 1280.0, 720.0, 1.0, 60_000);
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(hub.snapshot()),
        Some(output),
        (1280.0, 720.0),
        1.0,
        true,
    );
    let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);
    harness.open_modal(&["kylver.theme-picker".into()]);
    let _ = theme_state
        .lock()
        .expect("theme state")
        .reduce(crate::theme_picker::ThemePickerAction::End);
    let _ = theme_state
        .lock()
        .expect("theme state")
        .reduce(crate::theme_picker::ThemePickerAction::RequestDelete);
    harness.step(1.0 / 60.0);
    harness.settle_and_step();
    (harness, theme_state)
}

#[test]
fn theme_delete_overlay_covers_layout_and_swallows_background_clicks() {
    let hub = ServiceHub::offline();
    let (mut harness, theme_state) = open_delete_confirm_harness(&hub);

    let layout_rect = harness.element_rect("theme-picker-layout");
    let overlay_rect = harness.element_rect("theme-delete-overlay");
    assert!((overlay_rect[0] - layout_rect[0]).abs() <= 1.0);
    assert!((overlay_rect[1] - layout_rect[1]).abs() <= 1.0);
    assert!((overlay_rect[2] - layout_rect[2]).abs() <= 1.0);
    assert!((overlay_rect[3] - layout_rect[3]).abs() <= 1.0);

    // Clicking the scrim corner dismisses confirm without changing selection.
    harness.click(overlay_rect[0] + 6.0, overlay_rect[1] + 6.0);
    let st = theme_state.lock().expect("theme state");
    assert!(st.confirm_delete.is_none());
    assert_eq!(st.selected, 1);
    drop(st);
    hub.stop();
}

#[test]
fn compact_320x240_theme_picker_keeps_footer_and_swatches_inside_bounds() {
    let hub = ServiceHub::offline();
    let harness = compact_picker(&hub, (320.0, 240.0), &["kylver.theme-picker".into()]);
    let layout_rect = harness.element_rect("theme-picker-layout");
    assert!(layout_rect[2] <= 320.0 * 0.94 + 1.0 && layout_rect[3] <= 240.0 * 0.85 + 1.0);
    let card_rect = harness.element_rect("theme-card:gruvbox");
    for key in ["theme-swatches:gruvbox", "theme-poster-bars:gruvbox"] {
        let r = harness.element_rect(key);
        assert!(
            r[0] >= card_rect[0] - 1.0 && r[0] + r[2] <= card_rect[0] + card_rect[2] + 1.0,
            "{key} {r:?} overflows card {card_rect:?}"
        );
    }
    let footer = harness.element_rect("theme-footer-hints");
    assert!(
        footer[0] >= layout_rect[0] - 1.0
            && footer[0] + footer[2] <= layout_rect[0] + layout_rect[2] + 1.0,
        "footer {footer:?} overflows layout {layout_rect:?}"
    );
    assert!(
        !harness
            .runtime
            .runtime()
            .elements()
            .iter()
            .any(|el| el.key.as_deref() == Some("theme-hint-browse") && !el.exiting),
        "secondary Browse hint must hide at 320px width"
    );
    assert!(
        !harness
            .runtime
            .runtime()
            .elements()
            .iter()
            .any(|el| el.key.as_deref() == Some("theme-filter-pill") && !el.exiting),
        "filter pill must stay hidden when query is empty"
    );
    hub.stop();
}

mod carousel_dots;
mod emojis;
mod wallpaper;
