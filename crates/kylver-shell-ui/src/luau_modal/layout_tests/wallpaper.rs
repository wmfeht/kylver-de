// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::shm_ring::ShmRingReader;
use kylver_services::ServicePaths;
use kylver_shell_core::{PopupCoordinator, RealHostBridge};
use rune::render::KIND_IMAGE;

const WP: &str = "wp-";

fn open_empty_wallpaper_harness(hub: &ServiceHub, size: (f32, f32)) -> ModalLayoutHarness {
    let active_modal = ActiveModalState::new();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let (tx, _rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher.clone(), popups)
            .with_active_modal(active_modal.clone())
            .with_virtual_timers(true),
    );
    let exts = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn kylver_luau::HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    )));
    let surface =
        LuauModalSurface::new(exts, active_modal, dispatcher.clone()).with_service_hub(hub.clone());
    let wp_state = surface.native_wallpaper_picker.state_handle();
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
    harness.open_modal(&["kylver.wallpaper-picker".into()]);
    let _ = wp_state
        .lock()
        .expect("wp state")
        .reduce(crate::wallpaper_picker::WallpaperPickerAction::SyncWallpapers(Vec::new()));
    harness.step(1.0 / 60.0);
    harness.settle_and_step();
    harness
}

fn rendered_a11y_node_text(tree: &str, key_suffix: &str) -> String {
    let nodes: Vec<serde_json::Value> = serde_json::from_str(tree).expect("valid a11y json");
    let node = nodes
        .iter()
        .find(|n| {
            n.get("p")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|p| p.ends_with(key_suffix))
        })
        .unwrap_or_else(|| panic!("missing `{key_suffix}` in a11y json: {tree}"));
    node.get("t")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            node.get("u")
                .and_then(serde_json::Value::as_array)
                .map(|runs| {
                    runs.iter()
                        .filter_map(|r| r.get("t").and_then(serde_json::Value::as_str))
                        .collect::<String>()
                })
        })
        .unwrap_or_default()
}

#[test]
fn empty_wallpaper_hint_wraps_both_paths_inside_the_panel() {
    let tmp = TempDir::new().expect("tempdir");
    let custom_cfg = tmp.path().join("custom-xdg-config/kylver/wallpapers");
    let custom_pics = tmp.path().join("CustomPictures/Wallpapers");
    let mut paths = ServicePaths::in_dir(tmp.path());
    paths.wallpaper_dirs = vec![
        custom_cfg.clone(),
        custom_pics.clone(),
        std::path::PathBuf::from(kylver_services::SYSTEM_WALLPAPERS_DIR),
    ];
    let hub = ServiceHub::with_paths(paths);
    let size = (360.0, 720.0);
    let harness = open_empty_wallpaper_harness(&hub, size);

    let panel = harness.element_rect(&format!("{WP}empty-state"));
    assert_centered_in_viewport("empty wallpaper panel", panel, size, 1.0);
    let [x, y, w, h] = harness.element_rect(&format!("{WP}empty-hint"));
    assert!(x > panel[0] && x + w < panel[0] + panel[2]);
    let [_, btn_y, _, _] = harness.element_rect(&format!("{WP}empty-open-folder"));
    assert!(h > 20.0 && y + h <= btn_y);
    let tree = harness.runtime.runtime().a11y_json();
    let hint_rendered = rendered_a11y_node_text(&tree, &format!("{WP}empty-hint"));
    for path in [custom_cfg, custom_pics] {
        let s = path.to_string_lossy();
        assert!(
            hint_rendered.contains(s.as_ref()),
            "missing {s} in rendered hint `{hint_rendered}`: {tree}"
        );
    }
    assert!(
        !tree.contains(kylver_services::SYSTEM_WALLPAPERS_DIR),
        "empty hint should not prompt adding images to system dir: {tree}"
    );
    hub.stop();
}

fn click_dot(harness: &mut ModalLayoutHarness, index: usize) {
    let [x, y, w, h] = harness.element_rect(&format!("{WP}dot:{index}"));
    harness.click(x + w / 2.0, y + h / 2.0);
    harness.settle_and_step();
}

fn check_selected_preview(harness: &ModalLayoutHarness, size: (f32, f32), index: usize) {
    let root = harness.element_rect(&format!("{WP}picker-root"));
    assert_centered_in_viewport("wallpaper carousel", root, size, 1.0);
    assert!(root[2] <= size.0 * 0.94 + 1.0 && root[3] <= size.1 * 0.85 + 1.0);
    let [sx, sy, sw, sh] = harness.element_rect(&format!("{WP}carousel-stage"));
    let [x, y, w, h] =
        harness.element_rect(&format!("{WP}card:/nonexistent/wallpaper-{index}.png"));
    assert!(x > sx && x + w < sx + sw, "card {x}+{w} in stage {sx}+{sw}");
    assert!((x + w / 2.0 - size.0 / 2.0).abs() <= 1.0);
    assert!((w * 9.0 / 16.0 - h).abs() < 1.0 && y >= sy && y + h <= sy + sh);
    let [rx, ry, rw, rh] = harness.element_rect(&format!("{WP}dot-rail"));
    assert!((rx + rw / 2.0 - size.0 / 2.0).abs() <= 1.0);
    assert!(ry >= sy + sh && rh > 0.0 && ry + rh <= root[1] + root[3] + 1.0);
}

#[test]
fn compact_wallpaper_picker_fits_preview_and_navigable_rail() {
    let hub = ServiceHub::offline();
    for size in [(400.0, 720.0), (1280.0, 360.0), (320.0, 240.0)] {
        let mut harness = compact_picker(&hub, size, &["kylver.wallpaper-picker".into()]);
        check_selected_preview(&harness, size, 3);
        click_dot(&mut harness, 5);
        check_selected_preview(&harness, size, 5);
    }
    hub.stop();
}

#[test]
fn wallpaper_controls_identify_selection_separately_from_applied_background() {
    let hub = ServiceHub::offline();
    let mut harness = compact_picker(&hub, (1280.0, 360.0), &["kylver.wallpaper-picker".into()]);
    click_dot(&mut harness, 5);
    let tree = harness.runtime.runtime().a11y_json();
    for (key, label) in [
        (
            "card:/nonexistent/wallpaper-5.png",
            "Apply Wallpaper 5, 5 of 5, selected",
        ),
        (
            "card:/nonexistent/wallpaper-3.png",
            "Select Wallpaper 3, 3 of 5, not selected, applied",
        ),
        ("dot-active", "Wallpaper 5, 5 of 5, selected"),
        ("dot:3", "Go to Wallpaper 3, 3 of 5, not selected, applied"),
    ] {
        let info = harness.element_info(&format!("{WP}{key}"));
        assert_eq!(info.label.as_deref(), Some(label), "{key}");
        assert!(tree.contains(&format!("\"{label}\"")), "missing {label}");
    }
    hub.stop();
}

#[test]
fn wallpaper_images_fade_at_both_stage_edges_and_keep_rounded_corners() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = tmp.path().join("config/wallpapers");
    std::fs::create_dir_all(&dir).expect("create wallpaper directory");
    for (name, color) in [
        ("1-red", [255, 0, 0, 255]),
        ("2-lime", [0, 255, 0, 255]),
        ("3-mint", [0, 255, 128, 255]),
        ("4-blue", [0, 0, 255, 255]),
    ] {
        image::RgbaImage::from_pixel(160, 90, image::Rgba(color))
            .save(dir.join(format!("{name}.png")))
            .expect("save solid wallpaper");
    }
    let hub = ServiceHub::with_paths(ServicePaths::in_dir(tmp.path()));
    let (mut harness, _bridge, _rx) = wallpaper_harness(&hub, (1440.0, 900.0));
    harness.open_modal(&["kylver.wallpaper-picker".into()]);
    harness.step(1.0 / 60.0);
    harness.settle_and_step();
    check_wallpaper_pixels(&harness, &dir.join("1-red.png"), 0, |w, dx| w - dx);
    click_dot(&mut harness, 4);
    check_wallpaper_pixels(&harness, &dir.join("4-blue.png"), 2, |_, dx| dx);
    hub.stop();
}

fn check_wallpaper_pixels(
    harness: &ModalLayoutHarness,
    path: &std::path::Path,
    channel: usize,
    from_edge: impl Fn(f32, f32) -> f32,
) {
    let rgba = rasterize_modal_rgba(harness, 1440, 900);
    let sample = |x: f32, y: f32, c: usize| rgba[(y as usize * 1440 + x as usize) * 4 + c];
    let path = path.canonicalize().expect("canonical wallpaper path");
    let [x, y, w, h] = harness.element_rect(&format!("{WP}card:{}", path.display()));
    let mid = y + h / 2.0;
    assert!(sample(x + w / 2.0, mid, channel) > 230);
    assert!(sample(x, y, channel) < 150, "square image corner");

    // The two middle wallpapers are green. Sample them from the outer edge inward.
    let [left, _, width, _] = harness.element_rect(&format!("{WP}carousel-stage"));
    let green = [4.0, 44.0, 90.0].map(|dx| sample(left + from_edge(width, dx), mid, 1));
    assert!(green[0] < green[1] && green[1] < green[2], "{green:?}");
}

fn rasterize_modal_rgba(harness: &ModalLayoutHarness, width: u32, height: u32) -> Vec<u8> {
    let rt = harness.runtime.runtime();
    let scene = rune::render::cpu_boot::Scene::new(
        &rt.instances,
        &rt.text.atlas,
        &rt.images,
        (width, height),
        [0.0, 0.0, 0.0, 1.0],
    )
    .fade_stops(rt.fade_stops())
    .srgb_blend(rt.srgb_blend())
    .font_smoothing(rt.font_smoothing())
    .degraded(true);

    let mut bgra = vec![0_u8; (width as usize) * (height as usize) * 4];
    let mut target = rune::render::cpu_boot::Target::new(&mut bgra, width, height);
    let _report =
        rune::render::cpu_boot::paint(&scene, &mut target, 1).expect("cpu_boot paint modal scene");
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    bgra
}

fn write_wallpapers(tmp: &TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let wp_dir = tmp.path().join("config/wallpapers");
    std::fs::create_dir_all(&wp_dir).expect("mkdir wallpapers");

    // 1. Standard local PNG wallpaper (vivid magenta: R~235, G~35, B~195).
    let small_wp = wp_dir.join("01-vivid-magenta.png");
    let small_img = image::RgbaImage::from_pixel(320, 180, image::Rgba([235, 35, 195, 255]));
    small_img.save(&small_wp).expect("save small png");

    // 2. Large (> 1 MiB) and high-resolution (> 4096px wide, 5K-class 4480x2520) noisy PNG
    //    wallpaper in vivid emerald green (R~20..50, G~210..245, B~40..70) so it exceeds
    //    both `LARGE_IMAGE_BYTES` (1 MiB) and the old 4096px `MAX_DECODE_SOURCE_DIMENSION`!
    let large_wp = wp_dir.join("02-large-emerald.png");
    let mut large_img = image::RgbaImage::new(4480, 2520);
    let mut rng: u32 = 0x1234_5678;
    for px in large_img.pixels_mut() {
        rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let n = (rng >> 24) as u8;
        *px = image::Rgba([
            20 + (n & 0x1f),
            205 + ((n >> 3) & 0x2f),
            40 + (n & 0x1f),
            255,
        ]);
    }
    large_img.save(&large_wp).expect("save large high-res png");
    let large_size = std::fs::metadata(&large_wp).expect("stat large").len();
    assert!(
        large_size > 1_048_576,
        "large wallpaper must exceed 1 MiB LARGE_IMAGE_BYTES gate, got {large_size} bytes"
    );

    (small_wp, large_wp)
}

fn open_wallpaper_picker(harness: &mut ModalLayoutHarness) -> ShmRingReader {
    // Open Wallpaper Picker: triggers `shell.theme.backgrounds` discovery + background
    // `prefetch_thumbnails` + fallback timer for the >1 MiB wallpaper.
    harness.open_modal(&["kylver.wallpaper-picker".to_owned()]);
    harness.step(1.0 / 60.0);
    harness.settle_and_step();

    // Active card #1 (01-vivid-magenta.png) renders immediately with KIND_IMAGE + v2 ring.
    assert!(
        harness
            .runtime
            .instances()
            .iter()
            .any(|inst| inst.params[1] == KIND_IMAGE),
        "wallpaper picker must emit KIND_IMAGE instances"
    );
    assert!(
        harness.runtime.ring_layout().image_region_bytes() > 0,
        "CpuPanelRuntime must upgrade memfd ring to v2 with RGBA8 image region"
    );
    let reader = ShmRingReader::from_fd(
        harness.runtime.try_clone_ring_fd().expect("clone ring fd"),
        harness.runtime.ring_layout().total_byte_size(),
    )
    .expect("open v2 ShmRingReader");

    // Verify steady-state next frame sends zero dirty image records (stable `Pixels` handle).
    harness.runtime.mark_dirty();
    if let Some(steady_meta) = harness
        .runtime
        .step_frame(1.0 / 60.0, harness.glass)
        .expect("steady step")
    {
        let steady_delta = reader
            .read_slot_image_delta(steady_meta.slot_idx as usize)
            .expect("read steady delta")
            .expect("v2 image delta header");
        assert!(
            steady_delta.updates.is_empty(),
            "steady redraw with cached wallpaper images must emit zero dirty image records"
        );
    }

    reader
}

fn assert_magenta_card(harness: &ModalLayoutHarness, small_wp: &std::path::Path) {
    // Rasterize frame and assert vivid magenta wallpaper pixels inside card #1!
    let small_canon = std::fs::canonicalize(small_wp).expect("canon small");
    let small_card_key = format!("wp-card:{}", small_canon.to_string_lossy());
    let card1_rect = harness.element_rect(&small_card_key);
    let rgba1 = rasterize_modal_rgba(harness, 1280, 720);
    let cx1 = (card1_rect[0] + card1_rect[2] * 0.5).round() as usize;
    let cy1 = (card1_rect[1] + card1_rect[3] * 0.5).round() as usize;
    let px1 = &rgba1[(cy1 * 1280 + cx1) * 4..(cy1 * 1280 + cx1) * 4 + 4];
    assert!(
        px1[0] > 180 && px1[1] < 80 && px1[2] > 150 && px1[3] > 240,
        "expected vivid magenta wallpaper pixels at center of active card #1 ({cx1}, {cy1}), got {px1:?}"
    );
}

fn navigate_to_large_card(
    harness: &mut ModalLayoutHarness,
    bridge: &RealHostBridge,
    large_wp: &std::path::Path,
) -> (usize, usize) {
    // Now navigate right to card #2 (4480x2520, > 1 MiB vivid emerald wallpaper).
    // First trigger virtual fallback timer so even before/without thumbnail completion the
    // large >4096px wallpaper displays directly, AND wait for background thumbnail generation
    // to emit `theme.thumbnail_ready` + `RequestRedraw`!
    let _ = bridge.advance_virtual_timers(700);
    let _ = harness.runtime.update_state(|host, tx_rune| {
        let right = KeyEvent {
            key: Key::Right,
            mods: rune::Mods::default(),
        };
        host.component
            .on_key(&host.ctx, &right, tx_rune, &host.dispatcher);
        true
    });
    harness.step(1.0 / 60.0);
    harness.settle_and_step();

    let large_canon = std::fs::canonicalize(large_wp).expect("canon large");
    let large_card_key = format!("wp-card:{}", large_canon.to_string_lossy());
    let card2_rect = harness.element_rect(&large_card_key);
    let rgba2 = rasterize_modal_rgba(harness, 1280, 720);
    let cx2 = (card2_rect[0] + card2_rect[2] * 0.5).round() as usize;
    let cy2 = (card2_rect[1] + card2_rect[3] * 0.5).round() as usize;
    let px2 = &rgba2[(cy2 * 1280 + cx2) * 4..(cy2 * 1280 + cx2) * 4 + 4];
    assert!(
        px2[0] < 90 && px2[1] > 170 && px2[2] < 100 && px2[3] > 240,
        "expected vivid emerald pixels for >1 MiB / >4096px wallpaper card #2 ({cx2}, {cy2}), got {px2:?}"
    );

    (cx2, cy2)
}

fn wait_for_thumbnails(hub: &ServiceHub, rx: &mpsc::Receiver<ShellAction>) {
    // Wait (bounded) for background thumbnail worker to cache thumbnails for BOTH wallpapers
    // and deliver `theme.thumbnail_ready` + `RequestRedraw`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut saw_redraw = false;
    while std::time::Instant::now() < deadline {
        while let Ok(action) = rx.try_recv() {
            if action == ShellAction::RequestRedraw {
                saw_redraw = true;
            }
        }
        let entries = hub.list_wallpapers(None, false);
        if entries.len() == 2 && entries.iter().all(|e| e.thumbnail_path.is_some()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    let catalog = hub.list_wallpapers(None, false);
    assert_eq!(catalog.len(), 2, "must discover both local wallpapers");
    assert!(
        catalog.iter().all(|e| e.thumbnail_path.is_some()),
        "background thumbnailer must generate cached thumbnails for both small and >4096px wallpapers: {catalog:?}"
    );
    assert!(
        saw_redraw,
        "theme.thumbnail_ready delivery must dispatch ShellAction::RequestRedraw"
    );
}

fn wallpaper_harness(
    hub: &ServiceHub,
    size: (f32, f32),
) -> (
    ModalLayoutHarness,
    Arc<RealHostBridge>,
    mpsc::Receiver<ShellAction>,
) {
    let active_modal = ActiveModalState::new();
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher.clone(), popups)
            .with_active_modal(active_modal.clone())
            .with_virtual_timers(true),
    );
    let exts = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn kylver_luau::HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    )));
    bridge.attach_extensions(&exts);
    {
        let mut mgr = exts.lock().expect("lock mgr");
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "bundled extension load errors: {errs:?}");
        bridge.refresh_modal_cache_from(&mgr);
    }

    let surface =
        LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone())
            .with_service_hub(hub.clone());
    let mut snap = hub.snapshot();
    snap.theme.tokens.motion.animations_enabled = false;
    let output = kylver_shell_core::OutputInfo::new(1, "DP-1", size.0, size.1, 1.0, 60_000);
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snap),
        Some(output),
        size,
        1.0,
        true,
    );
    (
        ModalLayoutHarness::new(surface, ctx, dispatcher),
        bridge,
        rx,
    )
}

#[test]
fn wallpaper_picker_discovers_thumbnails_fallbacks_and_renders_vivid_wallpaper_pixels() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let (small_wp, large_wp) = write_wallpapers(&tmp);
    let hub = ServiceHub::with_paths(paths);
    let (mut harness, bridge, rx) = wallpaper_harness(&hub, (1280.0, 720.0));

    let _reader = open_wallpaper_picker(&mut harness);
    assert_magenta_card(&harness, &small_wp);
    let (cx2, cy2) = navigate_to_large_card(&mut harness, &bridge, &large_wp);
    wait_for_thumbnails(&hub, &rx);
    // Re-step after thumbnail_ready updates entry.thumbnail_path and verify card #2 still
    // renders vivid emerald pixels from its cached JPEG thumbnail!
    harness.runtime.mark_dirty();
    harness.step(1.0 / 60.0);
    harness.settle_and_step();
    let rgba2_thumb = rasterize_modal_rgba(&harness, 1280, 720);
    let px2_thumb = &rgba2_thumb[(cy2 * 1280 + cx2) * 4..(cy2 * 1280 + cx2) * 4 + 4];
    assert!(
        px2_thumb[0] < 100 && px2_thumb[1] > 165 && px2_thumb[2] < 110 && px2_thumb[3] > 240,
        "expected vivid emerald pixels from cached thumbnail for card #2, got {px2_thumb:?}"
    );

    hub.stop();
}

fn click_element(harness: &mut ModalLayoutHarness, key: &str) {
    let [x, y, w, h] = harness.element_rect(key);
    harness.click(x + w / 2.0, y + h / 2.0);
    harness.settle_and_step();
}

fn has_element(harness: &ModalLayoutHarness, key: &str) -> bool {
    harness
        .runtime
        .runtime()
        .elements()
        .into_iter()
        .any(|el| el.key.as_deref() == Some(key) && !el.exiting)
}

fn setup_per_monitor_fixture(
    outputs: Vec<kylver_protocol::ipc::OutputSummary>,
) -> (TempDir, ServiceHub, String, String) {
    let tmp = TempDir::new().expect("tempdir");
    let wp_dir = tmp.path().join("config/wallpapers");
    std::fs::create_dir_all(&wp_dir).expect("mkdir wallpapers");
    let wp_a = wp_dir.join("a-green.png");
    let wp_b = wp_dir.join("b-orange.png");
    image::RgbaImage::from_pixel(160, 90, image::Rgba([0, 200, 60, 255]))
        .save(&wp_a)
        .expect("save green");
    image::RgbaImage::from_pixel(160, 90, image::Rgba([240, 120, 20, 255]))
        .save(&wp_b)
        .expect("save orange");
    let canon_a = std::fs::canonicalize(&wp_a)
        .expect("canon a")
        .to_string_lossy()
        .into_owned();
    let canon_b = std::fs::canonicalize(&wp_b)
        .expect("canon b")
        .to_string_lossy()
        .into_owned();

    let hub = ServiceHub::with_paths(ServicePaths::in_dir(tmp.path()));
    hub.set_wallpaper_targeted(
        &canon_a,
        None,
        Some("all"),
        Some(kylver_tokens::WallpaperMode::PerMonitor),
    )
    .expect("set default wallpaper A");
    hub.set_wallpaper_targeted(
        &canon_b,
        None,
        Some("eDP-1"),
        Some(kylver_tokens::WallpaperMode::PerMonitor),
    )
    .expect("set eDP-1 override B");
    hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
        outputs,
        ..kylver_protocol::ipc::CompositorSnapshot::default()
    });
    (tmp, hub, canon_a, canon_b)
}

#[test]
fn offline_per_monitor_picker_mounts_targets_and_updates_applied_checkmark() {
    use kylver_protocol::ipc::OutputSummary;
    let outputs = vec![
        OutputSummary {
            name: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            x: 0,
            enabled: true,
            focused: true,
            ..OutputSummary::default()
        },
        OutputSummary {
            name: "eDP-1".to_owned(),
            width: 1920,
            height: 1080,
            x: 1920,
            enabled: true,
            ..OutputSummary::default()
        },
    ];
    let (_tmp, hub, canon_a, canon_b) = setup_per_monitor_fixture(outputs);
    let (mut harness, _bridge, _rx) = wallpaper_harness(&hub, (1280.0, 720.0));
    harness.open_modal(&["kylver.wallpaper-picker".into()]);
    harness.step(1.0 / 60.0);
    harness.settle_and_step();

    assert!(has_element(&harness, &format!("{WP}output-selector")));
    assert!(has_element(&harness, &format!("{WP}target:all")));
    assert!(has_element(&harness, &format!("{WP}target:DP-1")));
    assert!(has_element(&harness, &format!("{WP}target:eDP-1")));

    let badge_a = format!("{WP}active-badge:{canon_a}");
    let badge_b = format!("{WP}active-badge:{canon_b}");

    click_element(&mut harness, &format!("{WP}target:DP-1"));
    assert!(has_element(&harness, &badge_a), "DP-1 must mark A");
    assert!(!has_element(&harness, &badge_b), "DP-1 must not mark B");

    click_element(&mut harness, &format!("{WP}target:eDP-1"));
    assert!(has_element(&harness, &badge_b), "eDP-1 must mark B");
    assert!(!has_element(&harness, &badge_a), "eDP-1 must not mark A");

    click_element(&mut harness, &format!("{WP}target:all"));
    assert!(has_element(&harness, &badge_a), "All must mark A");
    assert!(!has_element(&harness, &badge_b), "All must not mark B");

    hub.stop();
}

#[test]
fn offline_per_monitor_picker_shows_single_independent_target_without_mirror() {
    use kylver_protocol::ipc::OutputSummary;
    let outputs = vec![
        OutputSummary {
            name: "DP-1".to_owned(),
            width: 1920,
            height: 1080,
            x: 0,
            enabled: true,
            focused: true,
            ..OutputSummary::default()
        },
        OutputSummary {
            name: "HDMI-A-1".to_owned(),
            width: 1920,
            height: 1080,
            x: 0,
            enabled: true,
            mirror_of: Some("DP-1".to_owned()),
            ..OutputSummary::default()
        },
    ];
    let (_tmp, hub, canon_a, canon_b) = setup_per_monitor_fixture(outputs);
    let (mut harness, _bridge, _rx) = wallpaper_harness(&hub, (1280.0, 720.0));
    harness.open_modal(&["kylver.wallpaper-picker".into()]);
    harness.step(1.0 / 60.0);
    harness.settle_and_step();

    assert!(has_element(&harness, &format!("{WP}output-selector")));
    assert!(has_element(&harness, &format!("{WP}target:all")));
    assert!(has_element(&harness, &format!("{WP}target:DP-1")));
    assert!(!has_element(&harness, &format!("{WP}target:HDMI-A-1")));
    assert!(has_element(
        &harness,
        &format!("{WP}active-badge:{canon_a}")
    ));
    assert!(!has_element(
        &harness,
        &format!("{WP}active-badge:{canon_b}")
    ));

    hub.stop();
}
