// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::ServicePaths;
use kylver_shell_core::{PopupCoordinator, RealHostBridge};
use rune::Key;

const MIN_TARGET_PX: f32 = 24.0;
const MARK_PX: f32 = 6.0;
const LIBRARY_COUNT: usize = 20;
const MAX_DOTS: usize = 15;

#[derive(Clone, Copy)]
struct PickerSpec {
    modal_id: &'static str,
    prefix: &'static str,
}

const THEME_PICKER: PickerSpec = PickerSpec {
    modal_id: "kylver.theme-picker",
    prefix: "luau:kylver.theme-picker:theme-",
};

const WALLPAPER_PICKER: PickerSpec = PickerSpec {
    modal_id: "kylver.wallpaper-picker",
    prefix: "luau:kylver.wallpaper-picker:wp-",
};

fn seed_library(root: &std::path::Path, count: usize) -> ServiceHub {
    let themes_dir = root.join("config/themes");
    let wallpapers_dir = root.join("config/wallpapers");
    std::fs::create_dir_all(&themes_dir).expect("create themes dir");
    std::fs::create_dir_all(&wallpapers_dir).expect("create wallpapers dir");
    for i in 1..=count {
        std::fs::write(
            themes_dir.join(format!("dot-theme-{i:02}.toml")),
            "[surface]\naccent = \"#7aa2f7\"\n",
        )
        .expect("write theme");
        image::RgbaImage::from_pixel(16, 9, image::Rgba([20, 40, 80, 255]))
            .save(wallpapers_dir.join(format!("dot-wp-{i:02}.png")))
            .expect("write wallpaper");
    }
    ServiceHub::with_paths(ServicePaths::in_dir(root))
}

fn open_picker(hub: &ServiceHub, size: (f32, f32), spec: PickerSpec) -> ModalLayoutHarness {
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
    bridge.attach_extensions(&exts);
    let errs = exts.lock().expect("lock mgr").discover_and_load();
    assert!(errs.is_empty(), "bundled extension load errors: {errs:?}");
    let surface = LuauModalSurface::new(exts, active_modal, dispatcher.clone());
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
    let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);
    harness.open_modal(&[spec.modal_id.to_owned()]);
    harness.step(1.0 / 60.0);
    harness.settle_and_step();
    harness
}

fn press_key(harness: &mut ModalLayoutHarness, key: Key) {
    let _ = harness.runtime.update_state(|host, tx_rune| {
        let ev = KeyEvent {
            key,
            mods: rune::Mods::default(),
        };
        host.component
            .on_key(&host.ctx, &ev, tx_rune, &host.dispatcher);
        true
    });
    harness.step(1.0 / 60.0);
    harness.settle_and_step();
}

fn assert_dot_target_and_mark(
    harness: &ModalLayoutHarness,
    spec: PickerSpec,
    index: usize,
) -> [f32; 4] {
    let target = harness.element_rect(&format!("{}dot:{index}", spec.prefix));
    let mark = harness.element_rect(&format!("{}dot-mark:{index}", spec.prefix));
    assert!(
        target[2] >= MIN_TARGET_PX && target[3] >= MIN_TARGET_PX,
        "{}dot:{index} target too small: {target:?}",
        spec.prefix
    );
    assert!(
        (mark[2] - MARK_PX).abs() <= 0.5 && (mark[3] - MARK_PX).abs() <= 0.5,
        "{}dot-mark:{index} should stay {MARK_PX}x{MARK_PX}: {mark:?}",
        spec.prefix
    );
    let tcx = target[0] + target[2] * 0.5;
    let tcy = target[1] + target[3] * 0.5;
    let mcx = mark[0] + mark[2] * 0.5;
    let mcy = mark[1] + mark[3] * 0.5;
    assert!(
        (tcx - mcx).abs() <= 0.5 && (tcy - mcy).abs() <= 0.5,
        "{}dot-mark:{index} ({mcx},{mcy}) not centered in target ({tcx},{tcy})",
        spec.prefix
    );
    target
}

fn assert_active_slot(harness: &ModalLayoutHarness, spec: PickerSpec) {
    let slot = harness.element_rect(&format!("{}dot-active-slot", spec.prefix));
    let pill = harness.element_rect(&format!("{}dot-active", spec.prefix));
    assert!(
        slot[2] >= MIN_TARGET_PX && slot[3] >= MIN_TARGET_PX,
        "{}dot-active-slot too small: {slot:?}",
        spec.prefix
    );
    assert!(
        pill[0] >= slot[0] && pill[0] + pill[2] <= slot[0] + slot[2] + 0.5,
        "{}dot-active overflows slot horizontally: pill={pill:?} slot={slot:?}",
        spec.prefix
    );
}

fn dot_name(harness: &ModalLayoutHarness, spec: PickerSpec, index: usize) -> String {
    let label = harness
        .element_info(&format!("{}dot:{index}", spec.prefix))
        .label
        .unwrap_or_default();
    let trimmed = label.strip_prefix("Go to ").unwrap_or(&label);
    trimmed.split(',').next().unwrap_or(trimmed).to_owned()
}

fn active_label(harness: &ModalLayoutHarness, spec: PickerSpec) -> String {
    harness
        .element_info(&format!("{}dot-active", spec.prefix))
        .label
        .unwrap_or_default()
}

fn click_beside_mark(
    harness: &mut ModalLayoutHarness,
    spec: PickerSpec,
    index: usize,
    left_side: bool,
) -> String {
    let expected = dot_name(harness, spec, index);
    let target = harness.element_rect(&format!("{}dot:{index}", spec.prefix));
    let mark = harness.element_rect(&format!("{}dot-mark:{index}", spec.prefix));
    let x = if left_side {
        target[0] + 2.0
    } else {
        target[0] + target[2] - 2.0
    };
    let y = target[1] + 2.0;
    assert!(
        x < mark[0] || x > mark[0] + mark[2],
        "test point x={x} should lie outside visual mark {mark:?}"
    );
    harness.click(x, y);
    harness.settle_and_step();
    expected
}

fn visible_inactive_indices(harness: &ModalLayoutHarness, spec: PickerSpec) -> Vec<usize> {
    let needle = format!("{}dot:", spec.prefix);
    let mut indices: Vec<usize> = harness
        .runtime
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter_map(|el| {
            el.key
                .as_deref()
                .and_then(|k| k.strip_prefix(&needle))
                .and_then(|s| s.parse::<usize>().ok())
        })
        .collect();
    indices.sort_unstable();
    indices.dedup();
    indices
}

fn selected_card_labels(harness: &ModalLayoutHarness, spec: PickerSpec) -> Vec<String> {
    let card_prefix = format!("{}card:", spec.prefix);
    harness
        .runtime
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| !el.exiting)
        .filter(|el| {
            el.key
                .as_deref()
                .is_some_and(|k| k.starts_with(&card_prefix))
        })
        .filter_map(|el| el.label)
        .filter(|label| label.contains(", selected"))
        .collect()
}

fn verify_target_clicks_and_arrows(spec: PickerSpec) {
    let tmp = TempDir::new().expect("tempdir");
    let hub = seed_library(tmp.path(), 5);
    let mut harness = open_picker(&hub, (1920.0, 1080.0), spec);
    assert_active_slot(&harness, spec);
    let indices = visible_inactive_indices(&harness, spec);
    let pair = indices
        .windows(2)
        .find(|w| w[1] == w[0] + 1)
        .unwrap_or_else(|| panic!("need adjacent inactive dots: {indices:?}"));
    let (a, b) = (pair[0], pair[1]);
    let ra = assert_dot_target_and_mark(&harness, spec, a);
    let rb = assert_dot_target_and_mark(&harness, spec, b);
    assert!(
        ra[0] + ra[2] < rb[0],
        "adjacent targets must stay separate: ra={ra:?} rb={rb:?}"
    );

    let before_gap = active_label(&harness, spec);
    harness.click((ra[0] + ra[2] + rb[0]) * 0.5, ra[1] + ra[3] * 0.5);
    harness.settle_and_step();
    assert_eq!(active_label(&harness, spec), before_gap);

    let first_expected = click_beside_mark(&mut harness, spec, a, true);
    let after_first = active_label(&harness, spec);
    assert!(
        after_first.starts_with(&format!("{first_expected},")),
        "expected {first_expected} after left-edge click, got {after_first}"
    );
    let first_cards = selected_card_labels(&harness, spec);
    assert_eq!(first_cards.len(), 1, "selected cards: {first_cards:?}");
    assert!(first_cards[0].contains(&first_expected), "{first_cards:?}");

    let second_expected = click_beside_mark(&mut harness, spec, b, false);
    let after_second = active_label(&harness, spec);
    assert!(
        after_second.starts_with(&format!("{second_expected},")),
        "expected {second_expected} after right-edge click, got {after_second}"
    );
    let second_cards = selected_card_labels(&harness, spec);
    assert_eq!(second_cards.len(), 1, "selected cards: {second_cards:?}");
    assert!(
        second_cards[0].contains(&second_expected),
        "{second_cards:?}"
    );

    press_key(&mut harness, Key::Right);
    assert_ne!(active_label(&harness, spec), after_second);
    press_key(&mut harness, Key::Left);
    assert_eq!(active_label(&harness, spec), after_second);
    hub.stop();
}

fn verify_long_library_window(spec: PickerSpec) {
    let tmp = TempDir::new().expect("tempdir");
    let hub = seed_library(tmp.path(), LIBRARY_COUNT);
    let mut desktop = open_picker(&hub, (1920.0, 1080.0), spec);
    let initial = visible_inactive_indices(&desktop, spec);
    assert!(
        initial.len() < MAX_DOTS && !initial.is_empty(),
        "desktop window must stay bounded: {initial:?}"
    );
    let first_seen = initial[0];
    assert!(!initial.contains(&LIBRARY_COUNT));
    press_key(&mut desktop, Key::End);
    let shifted = visible_inactive_indices(&desktop, spec);
    assert!(
        shifted.len() < MAX_DOTS
            && !shifted.contains(&first_seen)
            && shifted.last() > initial.last(),
        "window should shift toward the end: initial={initial:?} shifted={shifted:?}"
    );
    let rail = desktop.element_rect(&format!("{}dot-rail", spec.prefix));
    assert!(rail[2] <= 1920.0 * 0.94 + 1.0);

    let narrow = open_picker(&hub, (320.0, 240.0), spec);
    let narrow_indices = visible_inactive_indices(&narrow, spec);
    assert!(
        narrow_indices.len() + 1 < MAX_DOTS,
        "narrow viewport should shorten dot window: {narrow_indices:?}"
    );
    let narrow_rail = narrow.element_rect(&format!("{}dot-rail", spec.prefix));
    assert!(
        narrow_rail[2] <= 320.0 * 0.94 + 1.0,
        "narrow dot rail overflows modal width: {narrow_rail:?}"
    );
    for idx in narrow_indices {
        assert_dot_target_and_mark(&narrow, spec, idx);
    }
    hub.stop();
}

#[test]
fn theme_carousel_dots_enlarge_targets_and_select_on_off_center_click() {
    verify_target_clicks_and_arrows(THEME_PICKER);
}

#[test]
fn wallpaper_carousel_dots_enlarge_targets_and_select_on_off_center_click() {
    verify_target_clicks_and_arrows(WALLPAPER_PICKER);
}

#[test]
fn theme_carousel_dot_rail_windows_long_library_and_fits_narrow_viewport() {
    verify_long_library_window(THEME_PICKER);
}

#[test]
fn wallpaper_carousel_dot_rail_windows_long_library_and_fits_narrow_viewport() {
    verify_long_library_window(WALLPAPER_PICKER);
}
