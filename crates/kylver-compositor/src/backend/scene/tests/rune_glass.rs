// SPDX-License-Identifier: MIT

use kylver_core::rules::{
    EffectiveWindowTransparency, MAX_TRANSPARENCY_BLUR_PX, NativeTransparencySource,
};
use kylver_tokens::{ThemeStore, TransparencyMode, TransparencyRuleSection, WindowRuleStore};

use super::rune_surfaces::RuneSurfaceHarness;
use super::window_transparency::{
    TestShmWindow, argb_solid, make_trans_rule, render_frame_readback,
};
use super::*;
use crate::backend::scene::scanout::resolve_scanout_window_opacity;

const DIMS: (u32, u32) = (320, 200);
const CLEAR: [f32; 4] = [0.0, 0.0, 0.0, 0.0];

fn configure_glass_theme(state: &mut KylverState, enabled: Option<bool>, frosted: bool, blur: f32) {
    let mut tokens = state.theme_store.snapshot().tokens.clone();
    tokens.surface.base = Rgba::from_rgb8(240, 0, 0);
    tokens.space.inner_gap = 0.0;
    tokens.space.outer_gap = 0.0;
    tokens.effects.shadow_blur = 0.0;
    tokens.border.base = Rgba::from_rgba8(0, 0, 0, 0);
    tokens.border.accent = Rgba::from_rgba8(0, 0, 0, 0);
    tokens.roundness = 0.0;
    tokens.transparency.enabled = enabled;
    tokens.transparency.frosted_glass = frosted;
    tokens.transparency.backdrop_blur = blur;
    tokens.transparency.surface_opacity = 0.85;
    state.theme_store = ThemeStore::new(tokens);
}

fn split_green_blue_pixels() -> Vec<u8> {
    let mut pixels = Vec::with_capacity((DIMS.0 * DIMS.1 * 4) as usize);
    for _y in 0..DIMS.1 {
        for x in 0..DIMS.0 {
            let bgra = if x < DIMS.0 / 2 {
                [0, 255, 0, 255]
            } else {
                [255, 0, 0, 255]
            };
            pixels.extend_from_slice(&bgra);
        }
    }
    pixels
}

fn assert_seam_crisp_green_blue(rgba: &[u8], seam_x: u32, label: &str) {
    let left = pixel_at(rgba, DIMS.0, seam_x - 2, DIMS.1 / 2);
    let right = pixel_at(rgba, DIMS.0, seam_x + 2, DIMS.1 / 2);
    assert!(
        left[1] > 230 && left[2] < 20,
        "{label}: left of seam ({seam_x}) must be crisp green: {left:?}"
    );
    assert!(
        right[2] > 230 && right[1] < 20,
        "{label}: right of seam ({seam_x}) must be crisp blue: {right:?}"
    );
}

fn assert_eff_eq(
    actual: EffectiveWindowTransparency,
    expected: (bool, f32, bool, u32, NativeTransparencySource),
) {
    let (ruled, opacity, blur_enabled, blur_px, source) = expected;
    assert_eq!(
        (
            actual.ruled,
            actual.opacity_multiplier.to_bits(),
            actual.blur_enabled,
            actual.blur_px,
            actual.native_source,
        ),
        (ruled, opacity.to_bits(), blur_enabled, blur_px, source),
    );
}

#[test]
fn unruled_rune_surface_respects_last_glass_and_gates() {
    let mut h = RuneSurfaceHarness::setup("kylver-rune-glass-state", "rune-glass-state");
    h.set_app_id("kylver-settings");
    let win_id = *h.state.core.window_order().last().expect("rune window");
    let shm_pixels = argb_solid((64, 64), [0, 0, 255, 255]);
    let other = TestShmWindow::spawn(
        &mut h.display,
        &mut h.state,
        "plain-app",
        (64, 64),
        &shm_pixels,
    );

    configure_glass_theme(&mut h.state, Some(true), true, 20.0);
    h.commit_rect_frame((DIMS, [0.0, 0.0, 0.0, 0.2]), ((18, 217, 0), (0, 1)));

    let eff = h.state.resolve_window_transparency(win_id, true, false);
    assert_eff_eq(
        eff,
        (false, 1.0, true, 18, NativeTransparencySource::RuneSurface),
    );
    assert!(eff.forces_compositing());

    let (scanout_opacity, scanout_opaque) =
        resolve_scanout_window_opacity(&h.state, win_id, 1.0, true);
    assert_eq!(
        (scanout_opacity.to_bits(), scanout_opaque),
        (1.0_f32.to_bits(), false)
    );
    assert_eq!(
        h.state
            .resolve_window_transparency(other.win_id, true, false),
        EffectiveWindowTransparency::OPAQUE
    );
    assert_eq!(
        h.state.resolve_window_transparency(win_id, true, true),
        EffectiveWindowTransparency::OPAQUE
    );

    h.commit_rect_frame((DIMS, [0.0, 0.0, 0.0, 0.2]), ((120, 217, 0), (1, 2)));
    assert_eq!(
        h.state
            .resolve_window_transparency(win_id, true, false)
            .blur_px,
        MAX_TRANSPARENCY_BLUR_PX
    );

    configure_glass_theme(&mut h.state, Some(true), false, 20.0);
    assert_eq!(
        h.state.resolve_window_transparency(win_id, true, false),
        EffectiveWindowTransparency::OPAQUE
    );
    configure_glass_theme(&mut h.state, Some(false), true, 20.0);
    assert_eq!(
        h.state.resolve_window_transparency(win_id, true, false),
        EffectiveWindowTransparency::OPAQUE
    );
    configure_glass_theme(&mut h.state, Some(true), true, 20.0);
    h.commit_rect_frame((DIMS, [0.0, 0.0, 0.0, 0.2]), ((0, 217, 0), (0, 3)));
    assert_eq!(
        h.state.resolve_window_transparency(win_id, true, false),
        EffectiveWindowTransparency::OPAQUE
    );
}

#[test]
fn explicit_transparency_rule_overrides_rune_last_glass() {
    let mut h = RuneSurfaceHarness::setup("kylver-rune-glass-rules", "rune-glass-rules");
    h.set_app_id("kylver-settings");
    let win_id = *h.state.core.window_order().last().expect("rune window");
    configure_glass_theme(&mut h.state, Some(true), true, 20.0);
    h.commit_rect_frame((DIMS, [0.0, 0.0, 0.0, 0.2]), ((18, 217, 0), (0, 1)));

    h.state
        .set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
            "settings-opaque",
            "kylver-settings",
            TransparencyRuleSection {
                mode: Some(TransparencyMode::Compositor),
                opacity: Some(1.0),
                unfocused_multiplier: None,
                blur: Some(false),
                fullscreen_exempt: true,
            },
        )]));
    assert_eff_eq(
        h.state.resolve_window_transparency(win_id, true, false),
        (true, 1.0, false, 0, NativeTransparencySource::None),
    );

    h.state
        .set_rules_store(WindowRuleStore::in_memory(vec![make_trans_rule(
            "settings-comp",
            "kylver-settings",
            TransparencyRuleSection {
                mode: Some(TransparencyMode::Compositor),
                opacity: Some(0.5),
                unfocused_multiplier: None,
                blur: Some(true),
                fullscreen_exempt: true,
            },
        )]));
    assert_eff_eq(
        h.state.resolve_window_transparency(win_id, true, false),
        (true, 0.5, true, 20, NativeTransparencySource::None),
    );
}

#[test]
fn floating_rune_surface_with_last_glass_blurs_underlying_window_without_rule() {
    let _gpu = scene_gpu_guard();
    let mut h = RuneSurfaceHarness::setup("kylver-rune-glass-float", "rune-glass-float");
    configure_glass_theme(&mut h.state, Some(true), true, 20.0);
    let bg_pixels = split_green_blue_pixels();
    let bg = TestShmWindow::spawn(
        &mut h.display,
        &mut h.state,
        "opaque-bg",
        (DIMS.0 as i32, DIMS.1 as i32),
        &bg_pixels,
    );

    let rune_win = h.state.core.window_order()[0];
    h.commit_rect_frame(((160, 120), CLEAR), ((20, 217, 0), (0, 1)));
    h.state.dispatch(Action::SetFloatingRect {
        id: rune_win,
        rect: Rect::new(80.0, 40.0, 160.0, 120.0),
    });
    h.state.dispatch(Action::FocusWindow { id: rune_win });
    h.settle_spawn();

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");

    let (rep1, rgba1) = render_frame_readback(&mut scene, &mut h.state, &mut panel_host, DIMS);
    assert!(rep1.blur_stats.blur_passes_executed >= 2);
    let bg_x = h
        .state
        .visual_pose(bg.win_id)
        .expect("bg visual pose")
        .rect
        .x;
    let seam_x = (bg_x + DIMS.0 as f32 / 2.0).round() as u32;
    let seam_blurred = pixel_at(&rgba1, DIMS.0, seam_x, DIMS.1 / 2);
    assert!(
        seam_blurred[1] > 40 && seam_blurred[2] > 40,
        "floating rune surface blur must blend green and blue at seam {seam_x}: {seam_blurred:?}"
    );
    h.state.rune_surfaces.flush_frame_dones();
    h.pump();

    let (rep2, _) = render_frame_readback(&mut scene, &mut h.state, &mut panel_host, DIMS);
    assert_eq!(rep2.blur_stats.blur_passes_executed, 0);
    assert!(rep2.blur_stats.backdrop_cache_hits >= 1);

    h.commit_rect_frame(((160, 120), CLEAR), ((0, 217, 0), (1, 2)));
    let (rep3, rgba3) = render_frame_readback(&mut scene, &mut h.state, &mut panel_host, DIMS);
    assert_eq!(rep3.blur_stats.blur_passes_executed, 0);
    assert_seam_crisp_green_blue(&rgba3, seam_x, "blur_px=0");
    h.state.rune_surfaces.flush_frame_dones();
    h.pump();

    configure_glass_theme(&mut h.state, Some(true), false, 20.0);
    h.commit_rect_frame(((160, 120), CLEAR), ((20, 217, 0), (0, 3)));
    let (rep4, rgba4) = render_frame_readback(&mut scene, &mut h.state, &mut panel_host, DIMS);
    assert_eq!(rep4.blur_stats.blur_passes_executed, 0);
    assert_seam_crisp_green_blue(&rgba4, seam_x, "frosted_glass=false");
}

#[test]
fn tiled_rune_surface_with_last_glass_shares_wallpaper_blur_without_rule() {
    let _gpu = scene_gpu_guard();
    let mut h = RuneSurfaceHarness::setup("kylver-rune-glass-tiled", "rune-glass-tiled");
    configure_glass_theme(&mut h.state, Some(true), true, 20.0);

    let tmp = tempfile::tempdir().expect("tempdir");
    let wp_path = tmp.path().join("split.png");
    let img = image::RgbaImage::from_fn(DIMS.0, DIMS.1, |x, _| {
        if x < DIMS.0 / 2 {
            image::Rgba([255, 0, 0, 255])
        } else {
            image::Rgba([0, 0, 255, 255])
        }
    });
    img.save(&wp_path).expect("save wallpaper");

    let mut tokens = h.state.theme_store.snapshot().tokens.clone();
    tokens.wallpaper = Some(wp_path.to_string_lossy().into_owned());
    h.state.theme_store = ThemeStore::new(tokens);

    h.commit_rect_frame((DIMS, CLEAR), ((20, 217, 0), (0, 1)));
    h.settle_spawn();

    let ctx = VulkanHostContext::new().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let _ = scene.sync_wallpaper(&h.state);
    while scene.has_active_wallpaper_animation() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let _ = scene.sync_wallpaper(&h.state);
    }

    let out_id = h.state.core.focused_output();
    let (rep1, rgba1) = render_frame_readback(&mut scene, &mut h.state, &mut panel_host, DIMS);
    assert_eq!(rep1.blur_stats.blur_passes_executed, 2);
    assert!(scene.wallpaper_blurs.has_output(out_id));
    let seam_px = pixel_at(&rgba1, DIMS.0, DIMS.0 / 2, DIMS.1 / 2);
    assert!(
        seam_px[0] > 40 && seam_px[2] > 40,
        "tiled rune surface must blend blurred red/blue wallpaper: {seam_px:?}"
    );
    h.state.rune_surfaces.flush_frame_dones();
    h.pump();

    let (rep2, _) = render_frame_readback(&mut scene, &mut h.state, &mut panel_host, DIMS);
    assert_eq!(rep2.blur_stats.blur_passes_executed, 0);

    h.commit_rect_frame((DIMS, CLEAR), ((0, 217, 0), (1, 2)));
    let _ = render_frame_readback(&mut scene, &mut h.state, &mut panel_host, DIMS);
    assert!(!scene.wallpaper_blurs.has_output(out_id));
}
