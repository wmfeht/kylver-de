use super::*;
use kylver_protocol::shm_ring::ShmRingReader;
use kylver_services::ServicePaths;
use kylver_shell_core::{PopupCoordinator, RealHostBridge};
use rune::render::KIND_IMAGE;

/// Rasterizes the live `CpuPanelRuntime` scene through Rune's CPU reference painter
/// (`rune::render::cpu_boot::paint`, which samples `runtime.images`) and returns tightly
/// packed RGBA8 pixels `(width * height * 4)`.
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
    let steady_meta = harness
        .runtime
        .step_frame(1.0 / 60.0, harness.glass)
        .expect("steady step")
        .expect("steady commit");
    let steady_delta = reader
        .read_slot_image_delta(steady_meta.slot_idx as usize)
        .expect("read steady delta")
        .expect("v2 image delta header");
    assert!(
        steady_delta.updates.is_empty(),
        "steady redraw with cached wallpaper images must emit zero dirty image records"
    );

    reader
}

fn assert_magenta_card(harness: &ModalLayoutHarness, small_wp: &std::path::Path) {
    // Rasterize frame and assert vivid magenta wallpaper pixels inside card #1!
    let small_canon = std::fs::canonicalize(small_wp).expect("canon small");
    let small_card_key = format!(
        "luau:kylver.wallpaper-picker:wp-card:{}",
        small_canon.to_string_lossy()
    );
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
    let large_card_key = format!(
        "luau:kylver.wallpaper-picker:wp-card:{}",
        large_canon.to_string_lossy()
    );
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

#[test]
fn wallpaper_picker_discovers_thumbnails_fallbacks_and_renders_vivid_wallpaper_pixels() {
    let tmp = TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let (small_wp, large_wp) = write_wallpapers(&tmp);
    let hub = ServiceHub::with_paths(paths);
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
        LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());
    let mut snap = hub.snapshot();
    snap.theme.tokens.motion.animations_enabled = false;
    let output = kylver_shell_core::OutputInfo::new(1, "DP-1", 1280.0, 720.0, 1.0, 60_000);
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snap),
        Some(output),
        (1280.0, 720.0),
        1.0,
        true,
    );
    let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);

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
