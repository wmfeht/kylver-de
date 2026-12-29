// SPDX-License-Identifier: MIT

use super::*;
use kylver_shell_core::{ComponentPanelDriver, PanelDriver};

fn theme_context(
    panel_id: &str,
    transparency: (f32, bool, f32),
    fonts: (&str, &str),
    rev: u64,
) -> SurfaceContext {
    let (surface_opacity, frosted_glass, backdrop_blur) = transparency;
    let (sans, mono) = fonts;
    let hub = kylver_services::ServiceHub::offline();
    let mut snap = hub.snapshot();
    snap.theme.tokens.transparency.enabled = Some(surface_opacity < 1.0);
    snap.theme.tokens.transparency.surface_opacity = surface_opacity;
    snap.theme.tokens.transparency.raised_opacity = if surface_opacity >= 1.0 { 1.0 } else { 0.96 };
    snap.theme.tokens.transparency.frosted_glass = frosted_glass;
    snap.theme.tokens.transparency.backdrop_blur = backdrop_blur;
    snap.theme.tokens.typography.sans = sans.to_owned();
    snap.theme.tokens.typography.mono = mono.to_owned();
    snap.theme.revision = rev;
    snap.slices.theme = rev;
    SurfaceContext::new(panel_id, Arc::new(snap), None, (1440.0, 900.0), 1.0, true)
}

fn check_panel_theme(panel_surface: LuauPanelSurface, dispatcher: &ShellDispatcher) {
    let disabled_ctx = theme_context(
        LUAU_PANEL_SURFACE_ID,
        (1.0, false, 24.0),
        ("IBM Plex Sans", "Fira Code"),
        1,
    );
    let mut panel_driver =
        ComponentPanelDriver::new(Box::new(panel_surface), disabled_ctx, dispatcher.clone())
            .expect("mount LuauPanelSurface");

    // Disabled transparency -> opaque zero-blur glass_spec (never static 16/238).
    let meta_disabled = panel_driver
        .step_frame(0.0, dispatcher)
        .expect("step disabled")
        .expect("commit disabled");
    assert_eq!(panel_driver.glass_spec(), PanelGlassSpec::default());
    assert_eq!(meta_disabled.glass, PanelGlassSpec::default());

    // Plain translucent (frosted_glass = false, surface_opacity = 0.40) -> blur_px = 0, opacity_u8 = 102.
    let plain_ctx = theme_context(
        LUAU_PANEL_SURFACE_ID,
        (0.40, false, 20.0),
        ("Ubuntu", "JetBrains Mono"),
        2,
    );
    panel_driver.on_context(&plain_ctx);
    let meta_plain = panel_driver
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("step plain")
        .expect("commit plain");
    assert_eq!(
        meta_plain.glass,
        PanelGlassSpec {
            blur_px: 0,
            opacity_u8: 102,
        }
    );
    let (sans, mono) = panel_driver
        .cpu_runtime()
        .runtime()
        .state
        .component
        .font_families(&plain_ctx)
        .expect("LuauPanelSurface font_families");
    assert!(sans.contains("Ubuntu"), "expected Ubuntu in {sans}");
    assert!(
        mono.contains("JetBrains Mono"),
        "expected JetBrains Mono in {mono}"
    );

    // Frosted translucent (frosted_glass = true, backdrop_blur = 22.0, surface_opacity = 0.60).
    let frosted_ctx = theme_context(
        LUAU_PANEL_SURFACE_ID,
        (0.60, true, 22.0),
        ("Source Sans 3", "Hack"),
        3,
    );
    panel_driver.on_context(&frosted_ctx);
    let meta_frosted = panel_driver
        .step_frame(1.0 / 60.0, dispatcher)
        .expect("step frosted")
        .expect("commit frosted");
    assert_eq!(
        meta_frosted.glass,
        PanelGlassSpec {
            blur_px: 22,
            opacity_u8: 153,
        }
    );
}

#[test]
fn luau_panel_and_hud_dynamically_inherit_transparency_glass_and_live_fonts() {
    let mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::new(kylver_luau::NoopHostBridge),
        None,
        None,
    )));
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let anchors = Arc::new(BarAnchorRegistry::new());
    let dispatcher = ShellDispatcher::noop();

    // 1. LuauPanelSurface mounted via ComponentPanelDriver updates glass_spec and font_families live.
    let panel_surface = LuauPanelSurface::new(
        Arc::clone(&mgr),
        Arc::clone(&popups),
        Arc::clone(&anchors),
        dispatcher.clone(),
    );
    check_panel_theme(panel_surface, &dispatcher);
    // 2. LuauHudSurface keeps zero-blur full-surface alpha (`PanelGlassSpec::default()`) even
    //    under frosted themes so fullscreen HUD containers never blur the entire display or
    //    block KMS overlay promotion, while still live-propagating font families.
    let hud_surface = LuauHudSurface::new(Arc::clone(&mgr), dispatcher.clone());
    let hud_disabled = theme_context(
        LUAU_HUD_SURFACE_ID,
        (1.0, false, 18.0),
        ("IBM Plex Sans", "Fira Code"),
        1,
    );
    let mut hud_driver =
        ComponentPanelDriver::new(Box::new(hud_surface), hud_disabled, dispatcher.clone())
            .expect("mount LuauHudSurface");
    assert_eq!(hud_driver.glass_spec(), PanelGlassSpec::default());

    let hud_frosted = theme_context(
        LUAU_HUD_SURFACE_ID,
        (0.50, true, 18.0),
        ("Cantarell", "Cascadia Code"),
        2,
    );
    hud_driver.on_context(&hud_frosted);
    let hud_meta = hud_driver
        .step_frame(0.0, &dispatcher)
        .expect("step hud frosted")
        .expect("commit hud frosted");
    assert_eq!(
        hud_meta.glass,
        PanelGlassSpec::default(),
        "fullscreen LuauHudSurface must keep blur_px=0, opacity_u8=255 even under frosted themes"
    );
    let (hud_sans, hud_mono) = hud_driver
        .cpu_runtime()
        .runtime()
        .state
        .component
        .font_families(&hud_frosted)
        .expect("LuauHudSurface font_families");
    assert!(hud_sans.contains("Cantarell"));
    assert!(hud_mono.contains("Cascadia Code"));
}
