// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_services::ServiceHub;
use kylver_shell_core::{HDR_POPOVER_SURFACE_ID, PanelDriver, ShellAction, SurfaceContext};
use kylver_tokens::hdr::SaveScopeAvailability;
use rune::{Key, Mods};

use super::tests::{TestPopover, sdr_snapshot};
use super::{HdrPopoverTab, HdrSaveScope, save_colors};

fn find_element(p: &TestPopover, key: &str) -> rune::ElementInfo {
    p.surface
        .inner
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element `{key}` not found"))
}

fn has_live_element(p: &TestPopover, key: &str) -> bool {
    p.surface
        .inner
        .cpu_runtime()
        .runtime()
        .elements()
        .iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn focused_a11y_key(p: &TestPopover) -> Option<String> {
    let tree = p.surface.inner.cpu_runtime().runtime().accessibility_tree();
    tree.nodes
        .iter()
        .find(|(nid, _)| *nid == tree.focus)
        .and_then(|(_, node)| node.author_id().map(str::to_owned))
}

fn assert_submenu_open_focused_first(p: &TestPopover) {
    assert!(p.state().save_menu_open && !p.state().save_button_focused);
    assert_eq!(
        p.state().save_menu_focused_scope,
        Some(HdrSaveScope::AppGlobal)
    );
    assert_eq!(focused_a11y_key(p).as_deref(), Some("hdr-save-app-global"));
    assert!(has_live_element(p, "hdr-save-menu") && has_live_element(p, "hdr-save-esc-hint"));
}

fn assert_submenu_closed_to_save(p: &TestPopover) {
    assert!(!p.state().save_menu_open && p.state().save_button_focused);
    assert_eq!(p.state().save_menu_focused_scope, None);
    assert_eq!(focused_a11y_key(p).as_deref(), Some("hdr-btn-save-toggle"));
    assert!(!has_live_element(p, "hdr-save-menu") && !has_live_element(p, "hdr-save-esc-hint"));
    assert!(p.take_actions().is_empty());
}

fn apply_theme(hub: &ServiceHub, p: &mut TestPopover, viewport: (f32, f32), toml: &str) {
    let _ = hub.apply_theme_toml(toml).expect("apply theme");
    p.surface.set_viewport(viewport, 1.0);
    let ctx = SurfaceContext::new(
        HDR_POPOVER_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        viewport,
        1.0,
        true,
    );
    p.surface.on_context(&ctx);
    p.step();
}

#[test]
fn save_submenu_two_step_escape_via_pointer_and_keyboard() {
    let mut p = TestPopover::new();
    p.send_snapshot(&sdr_snapshot(true));
    p.take_actions();

    p.click_key("hdr-btn-save-toggle");
    assert_submenu_open_focused_first(&p);
    assert!(
        find_element(&p, "sdr-white-nits-row")
            .border_color
            .is_none()
    );
    let texts = p.element_texts();
    for label in [
        "Save",
        "App",
        "Window",
        "All Monitors",
        "This Monitor",
        "Esc",
        "Back to Save",
    ] {
        assert!(texts.iter().any(|t| t == label), "missing `{label}`");
    }
    let scope_ys: Vec<f32> = HdrSaveScope::ALL
        .iter()
        .map(|s| p.element_rect(s.key())[1])
        .collect();
    assert!(scope_ys.windows(2).all(|w| w[0] < w[1]));
    assert!(p.element_rect("hdr-save-esc-hint")[1] > scope_ys[3]);

    p.press_key(Key::Escape, Mods::default());
    assert_submenu_closed_to_save(&p);
    assert!(
        find_element(&p, "sdr-white-nits-row")
            .border_color
            .is_none()
    );

    p.press_key(Key::Enter, Mods::default());
    assert_submenu_open_focused_first(&p);

    p.press_key(Key::Escape, Mods::default());
    assert_submenu_closed_to_save(&p);

    p.press_key(Key::Escape, Mods::default());
    assert_eq!(
        p.take_actions(),
        vec![ShellAction::HidePanel(HDR_POPOVER_SURFACE_ID.to_owned())]
    );
}

#[test]
fn save_submenu_navigation_and_enter_confirmation() {
    let mut p = TestPopover::new();
    p.send_snapshot(&sdr_snapshot(true));
    let initial_row = p.state().focused_row;
    let initial_white = p.state().snapshot.resolved_window.sdr.sdr_white_nits;
    p.take_actions();

    p.click_key("hdr-btn-save-toggle");
    p.press_key(Key::Down, Mods::default());
    assert_eq!(
        p.state().save_menu_focused_scope,
        Some(HdrSaveScope::AppOutput)
    );
    p.press_key(Key::Tab, Mods::default());
    assert_eq!(
        p.state().save_menu_focused_scope,
        Some(HdrSaveScope::WindowGlobal)
    );
    assert_eq!(p.state().active_tab, HdrPopoverTab::Window);
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    p.press_key(Key::Tab, shift);
    p.press_key(Key::Up, Mods::default());
    p.press_key(Key::Up, Mods::default());
    assert_eq!(
        p.state().save_menu_focused_scope,
        Some(HdrSaveScope::WindowOutput)
    );

    for key in [Key::Left, Key::Right, Key::Backspace, Key::Delete] {
        p.press_key(key, Mods::default());
    }
    assert_eq!(p.state().focused_row, initial_row);
    assert_eq!(
        p.state().snapshot.resolved_window.sdr.sdr_white_nits,
        initial_white
    );
    assert!(p.take_actions().is_empty());

    p.press_key(Key::Enter, Mods::default());
    assert_eq!(
        p.take_actions(),
        vec![ShellAction::SaveWindowHdr {
            window_id: 101,
            scope: "window".to_owned(),
            label: "Firefox".to_owned(),
            output_scoped: true,
        }]
    );
}

#[test]
fn save_submenu_skips_shadowed_scopes_and_returns_tab_focus() {
    let mut p = TestPopover::new();
    let mut shadowed = sdr_snapshot(true);
    shadowed.save_scope_availability = SaveScopeAvailability {
        app_global: false,
        app_output: false,
        window_global: true,
        window_output: true,
    };
    p.send_snapshot(&shadowed);
    p.click_key("hdr-btn-save-toggle");
    assert_eq!(
        p.state().save_menu_focused_scope,
        Some(HdrSaveScope::WindowGlobal)
    );
    p.press_key(Key::Down, Mods::default());
    assert_eq!(
        p.state().save_menu_focused_scope,
        Some(HdrSaveScope::WindowOutput)
    );
    p.press_key(Key::Down, Mods::default());
    assert_eq!(
        p.state().save_menu_focused_scope,
        Some(HdrSaveScope::WindowGlobal)
    );
    p.press_key(Key::Escape, Mods::default());
    assert!(p.state().save_button_focused);
    p.press_key(Key::Tab, Mods::default());
    assert_eq!(p.state().active_tab, HdrPopoverTab::Output);
    assert!(!p.state().save_button_focused);
}

#[test]
fn save_button_consumes_adjust_keys_and_clears_focus_on_other_control() {
    let mut p = TestPopover::new();
    p.send_snapshot(&sdr_snapshot(true));
    let initial_white = p.state().snapshot.resolved_window.sdr.sdr_white_nits;
    p.take_actions();

    p.click_key("hdr-btn-save-toggle");
    p.press_key(Key::Escape, Mods::default());
    assert_submenu_closed_to_save(&p);
    assert!(
        find_element(&p, "sdr-white-nits-row")
            .border_color
            .is_none()
    );

    for key in [Key::Left, Key::Right, Key::Backspace, Key::Delete] {
        p.press_key(key, Mods::default());
    }
    assert!(p.state().save_button_focused);
    assert_eq!(
        p.state().snapshot.resolved_window.sdr.sdr_white_nits,
        initial_white
    );
    assert!(p.take_actions().is_empty());

    p.click_key("hdr-preset-cinema");
    assert!(!p.state().save_button_focused);
    assert!(
        find_element(&p, "sdr-white-nits-row")
            .border_color
            .is_some()
    );
    assert!(!p.take_actions().is_empty());
}

#[test]
fn save_submenu_light_card_bg_composites_over_bg_base() {
    let tokens = kylver_tokens::bundled_presets()
        .into_iter()
        .find(|t| t.name == "kylver-light")
        .expect("kylver-light preset");
    let look = kylver_kit::look::KylverLook::from_tokens(&tokens);
    let expected = crate::composite_srgb_over(
        look.transparency.panel_fill(look.bg_overlay),
        crate::composite_srgb_over(look.bg_base, rune::Color::BLACK),
    );
    let col = save_colors::save_menu_colors(&look);
    for (got, want) in [
        (col.card_bg.r, expected.r),
        (col.card_bg.g, expected.g),
        (col.card_bg.b, expected.b),
    ] {
        assert!((got - want).abs() < 0.002, "card_bg {got} != {want}");
    }
}

fn check_contrast_pairs(name: &str, col: &save_colors::SaveMenuColors) {
    let card = crate::composite_srgb_over(col.card_bg, rune::Color::BLACK);
    let menu = crate::composite_srgb_over(col.menu_bg, rune::Color::BLACK);
    let focus_bg = crate::composite_srgb_over(col.row_focus_bg, rune::Color::BLACK);
    let cap_bg = crate::composite_srgb_over(col.keycap_fill, rune::Color::BLACK);
    let save_bg = crate::composite_srgb_over(col.save_btn_fill, card);
    let save_hover_bg = crate::composite_srgb_over(col.save_btn_hover_fill, card);

    let pairs = [
        ("row_text/menu", col.row_text, menu, 4.5),
        ("row_text_focus/focus_bg", col.row_text_focus, focus_bg, 4.5),
        ("row_meta/menu", col.row_meta, menu, 5.0),
        ("row_meta_focus/focus_bg", col.row_meta_focus, focus_bg, 5.0),
        ("row_focus_border/menu", col.row_focus_border, menu, 3.0),
        (
            "row_focus_border/focus_bg",
            col.row_focus_border,
            focus_bg,
            3.0,
        ),
        ("divider/menu", col.divider, menu, 1.55),
        ("keycap_border/menu", col.keycap_border, menu, 3.0),
        ("keycap_border/cap_bg", col.keycap_border, cap_bg, 3.0),
        ("keycap_text/cap_bg", col.keycap_text, cap_bg, 4.5),
        ("hint_text/menu", col.hint_text, menu, 5.0),
        ("save_btn_text/save_bg", col.save_btn_text, save_bg, 5.0),
        (
            "save_btn_text/save_hover_bg",
            col.save_btn_text,
            save_hover_bg,
            5.0,
        ),
        ("save_btn_border/card", col.save_btn_border, card, 3.0),
        ("save_btn_border/save_bg", col.save_btn_border, save_bg, 3.0),
        (
            "save_btn_focus_border/card",
            col.save_btn_focus_border,
            card,
            3.0,
        ),
        (
            "save_btn_focus_border/save_bg",
            col.save_btn_focus_border,
            save_bg,
            3.0,
        ),
    ];
    for (pair, fg, bg, min) in pairs {
        let ratio = crate::linear_contrast_ratio(fg, bg);
        assert!(
            ratio >= min,
            "preset `{name}` `{pair}` {ratio:.2} < {min:.1}"
        );
    }
}

#[test]
fn save_submenu_contrast_holds_across_all_bundled_themes() {
    for tokens in kylver_tokens::bundled_presets() {
        let look = kylver_kit::look::KylverLook::from_tokens(&tokens);
        check_contrast_pairs(&tokens.name, &save_colors::save_menu_colors(&look));
    }
}

fn assert_menu_contained(p: &TestPopover) {
    let card = p.element_rect("hdr-popover-card");
    let menu = p.element_rect("hdr-save-menu");
    let hint = p.element_rect("hdr-save-esc-hint");
    assert!(menu[0] >= card[0] - 0.5 && menu[0] + menu[2] <= card[0] + card[2] + 0.5);
    assert!(menu[1] + menu[3] <= card[1] + card[3] + 0.5);
    assert!(hint[1] + hint[3] <= menu[1] + menu[3] + 0.5);
    for scope in HdrSaveScope::ALL {
        let r = p.element_rect(scope.key());
        assert!(r[0] >= menu[0] - 0.5 && r[0] + r[2] <= menu[0] + menu[2] + 0.5);
    }
}

#[test]
fn save_submenu_radii_narrow_viewport_and_scaled_text_fit_without_clipping() {
    let hub = ServiceHub::offline();
    let mut p = TestPopover::new();
    p.send_snapshot(&sdr_snapshot(true));
    p.click_key("hdr-btn-save-toggle");
    let keys = [
        "hdr-popover-card",
        "hdr-btn-save-toggle",
        "hdr-save-menu",
        "hdr-save-app-global",
        "hdr-save-esc-keycap",
    ];

    apply_theme(
        &hub,
        &mut p,
        (1920.0, 1080.0),
        "preset = \"kylver\"\nroundness = 0\n",
    );
    for key in keys {
        assert_eq!(find_element(&p, key).radius, 0.0, "square `{key}`");
    }

    apply_theme(
        &hub,
        &mut p,
        (1920.0, 1080.0),
        "preset = \"kylver\"\nroundness = 100\n",
    );
    for key in keys {
        assert!(find_element(&p, key).radius > 0.0, "rounded `{key}`");
    }

    apply_theme(
        &hub,
        &mut p,
        (320.0, 640.0),
        "preset = \"kylver-light\"\nroundness = 100\n[typography]\nbase_size = 15.0\n",
    );
    assert_menu_contained(&p);
    hub.stop();
}

fn render_popover_rgba(p: &TestPopover) -> image::RgbaImage {
    let rt = p.surface.inner.cpu_runtime().runtime();
    let (vw, vh) = p.state().viewport;
    let width = vw.round().max(1.0) as u32;
    let height = vh.round().max(1.0) as u32;
    let bg = p.state().look.bg_base;
    let scene = rune::render::cpu_boot::Scene::new(
        &rt.instances,
        &rt.text.atlas,
        &rt.images,
        (width, height),
        [bg.r, bg.g, bg.b, 1.0],
    )
    .fade_stops(rt.fade_stops())
    .srgb_blend(rt.srgb_blend())
    .font_smoothing(rt.font_smoothing())
    .degraded(true);
    let mut bgra = vec![0u8; width as usize * height as usize * 4];
    let mut target = rune::render::cpu_boot::Target::new(&mut bgra, width, height);
    let _ = rune::render::cpu_boot::paint(&scene, &mut target, 1).expect("cpu_boot paint");
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    image::RgbaImage::from_raw(width, height, bgra).expect("rgba image")
}

fn assert_no_default_focus_ring(img: &image::RgbaImage, tag: &str) {
    for (x, y, px) in img.enumerate_pixels() {
        let legacy =
            px[0].abs_diff(0x15) <= 2 && px[1].abs_diff(0x57) <= 2 && px[2].abs_diff(0x9a) <= 2;
        assert!(!legacy, "{tag}: stray #15579a pixel at ({x}, {y}): {px:?}");
    }
}

#[test]
fn save_submenu_renders_without_default_focus_ring_and_captures_when_requested() {
    let hub = ServiceHub::offline();
    let snap_dir = std::env::var_os("KYLVER_655_SNAP_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &snap_dir {
        let _ = std::fs::create_dir_all(dir);
    }
    let cases = [
        (
            "rounded",
            (460.0, 920.0),
            "preset = \"kylver\"\nroundness = 100\n",
        ),
        (
            "square",
            (460.0, 920.0),
            "preset = \"kylver\"\nroundness = 0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\n",
        ),
        (
            "light",
            (460.0, 920.0),
            "preset = \"kylver-light\"\nroundness = 100\n",
        ),
        (
            "scaled",
            (360.0, 920.0),
            "preset = \"kylver\"\nroundness = 100\n[typography]\nbase_size = 15.0\n",
        ),
    ];
    for (tag, viewport, toml) in cases {
        let mut p = TestPopover::new();
        apply_theme(&hub, &mut p, viewport, toml);
        p.send_snapshot(&sdr_snapshot(true));
        p.click_key("hdr-btn-save-toggle");
        p.surface.inner.cpu_runtime_mut().runtime_mut().settle_all();
        p.step();
        let img = render_popover_rgba(&p);
        assert_no_default_focus_ring(&img, tag);
        if let Some(dir) = &snap_dir {
            let card = p.element_rect("hdr-popover-card");
            let x0 = (card[0] - 8.0).max(0.0) as u32;
            let y0 = (card[1] - 8.0).max(0.0) as u32;
            let cw = ((card[2] + 16.0).ceil() as u32).min(img.width().saturating_sub(x0));
            let ch = ((card[3] + 16.0).ceil() as u32).min(img.height().saturating_sub(y0));
            image::imageops::crop_imm(&img, x0, y0, cw, ch)
                .to_image()
                .save(dir.join(format!("{tag}.png")))
                .expect("save snap PNG");
        }
    }
    hub.stop();
}
