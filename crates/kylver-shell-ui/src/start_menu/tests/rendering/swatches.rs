// SPDX-License-Identifier: MIT

use super::*;
use crate::luau_renderer::parse_hex_color;
use kylver_services::{ServicePaths, ThemePaletteSummary};
use std::collections::BTreeMap;

const THEMES: [&str; 3] = ["tokyo-night", "kylver-light", "my-sunset"];
const THEME_VIEWPORT: (f32, f32) = (1280.0, 900.0);

fn install_sunset(dir: &tempfile::TempDir) -> ServiceHub {
    let paths = ServicePaths::in_dir(dir.path());
    let user_themes = dir.path().join("config/themes");
    std::fs::create_dir_all(&user_themes).expect("mkdir user themes");
    std::fs::write(
        user_themes.join("my-sunset.toml"),
        r##"
name = "My Sunset"
is_light = false

[surface]
base = "#1c1418"
elevated = "#2f2229"
accent = "#e87a5d"

[text]
strong = "#f5e6d3"
danger = "#e05a6d"
warning = "#f2c14e"
success = "#7bc47f"
"##,
    )
    .expect("write custom sunset theme");
    std::fs::write(
        dir.path().join("config/theme.toml"),
        "preset = \"my-sunset\"\n",
    )
    .expect("write user theme.toml");

    ServiceHub::with_paths(paths)
}

fn swatch_menu(state: StartMenuState) -> MenuPanel {
    let mut menu = MenuPanel::new(state);
    menu.panel.set_viewport(THEME_VIEWPORT, 1.0);
    menu.panel.set_visible(true);
    menu
}

fn render_swatches(menu: &mut MenuPanel) {
    menu.panel.cpu_runtime_mut().runtime_mut().settle_all();
    menu.frame(FRAME);
}

fn check_swatch(menu: &MenuPanel, key: &str, hex: &str, srgb: bool) {
    let inst = painted_rect(menu.panel.cpu_runtime(), key);
    let color = parse_hex_color(hex).expect("parse swatch hex");
    let expected = expected_premul(color, srgb);
    assert!(
        approx_rgba(inst.fill, expected, 0.02),
        "{key} fill {:?} != expected {expected:?}",
        inst.fill
    );
}

fn check_palette(menu: &MenuPanel, slug: &str, palette: &ThemePaletteSummary) {
    let srgb = menu.panel.cpu_runtime().runtime().srgb_blend();
    let base_key = state::theme_swatch_key(slug);
    check_swatch(menu, &base_key, &palette.background, srgb);
    for (slot, hex) in [
        ("surface", palette.lighter_background.as_str()),
        ("fg", palette.foreground.as_str()),
        ("accent", palette.accent.as_str()),
        ("red", palette.red.as_str()),
        ("yellow", palette.yellow.as_str()),
        ("green", palette.green.as_str()),
    ] {
        let dot_key = format!("{base_key}-{slot}");
        check_swatch(menu, &dot_key, hex, srgb);
    }
}

fn check_all_palettes(menu: &MenuPanel, snap: &ShellSnapshot) {
    for slug in THEMES {
        let pal = snap
            .launcher
            .theme_palettes
            .get(slug)
            .unwrap_or_else(|| panic!("palette for {slug}"));
        check_palette(menu, slug, pal);
    }
}

fn tree_with_themes(apps: &[DesktopApp], presets: &[&str]) -> kylver_services::launcher::MenuTree {
    use kylver_services::launcher::{LauncherActionKind, MenuItem, MenuKind};
    let mut tree = build_kylver_menu_tree(apps, presets);
    let base_order = tree.order.len();
    tree.insert(MenuItem {
        id: "appearance.themes".to_owned(),
        parent: "appearance".to_owned(),
        kind: MenuKind::Menu,
        label: "Themes".to_owned(),
        action_kind: LauncherActionKind::Submenu {
            target: "appearance.themes".to_owned(),
        },
        order: base_order,
        ..MenuItem::default()
    });
    for (idx, preset) in presets.iter().enumerate() {
        tree.insert(MenuItem {
            id: format!("appearance.themes.{preset}"),
            parent: "appearance.themes".to_owned(),
            kind: MenuKind::Action,
            label: (*preset).to_owned(),
            action_kind: LauncherActionKind::SwitchTheme {
                preset: (*preset).to_owned(),
            },
            order: base_order + 1 + idx,
            ..MenuItem::default()
        });
    }
    tree
}

#[test]
fn start_menu_themes_display_inline_color_swatches_for_dark_light_and_custom_themes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hub = install_sunset(&dir);
    let mut snap = hub.snapshot();
    assert_eq!(snap.theme.active_preset, "my-sunset");
    for slug in THEMES {
        assert!(snap.launcher.theme_palettes.contains_key(slug));
    }
    let apps = snap.launcher.apps.clone();
    Arc::make_mut(&mut snap.launcher).menu_tree = tree_with_themes(&apps, &THEMES);
    let mut menu = swatch_menu(StartMenuState::from_snapshot(&snap));
    // Use the slug even though the active preset has a different display name.
    assert!(menu.state().is_active_theme("my-sunset"));
    assert!(!menu.state().is_active_theme("tokyo-night"));
    let ctx = SurfaceContext::new(
        START_MENU_ID,
        Arc::new(snap.clone()),
        None,
        THEME_VIEWPORT,
        1.0,
        true,
    );
    menu.panel.on_context(&ctx);
    menu.command("show", "appearance");
    menu.update(|s| {
        s.active_menu = "appearance.themes".to_owned();
        s.mode = ViewMode::Browse {
            route: "appearance.themes".to_owned(),
            breadcrumbs: vec!["Appearance".to_owned(), "Themes".to_owned()],
        };
        s.rebuild_all();
    });
    render_swatches(&mut menu);
    check_all_palettes(&menu, &snap);

    let state = &mut menu.panel.cpu_runtime_mut().runtime_mut().state;
    state.query.text = "sunset".to_owned();
    state.rebuild_all();
    render_swatches(&mut menu);
    let sunset_pal = snap
        .launcher
        .theme_palettes
        .get("my-sunset")
        .expect("my-sunset palette");
    check_palette(&menu, "my-sunset", sunset_pal);
    check_home_submenu(&snap);
}

fn check_home_submenu(snap: &ShellSnapshot) {
    let mut custom_launcher = fixture_launcher();
    custom_launcher.menu_tree = tree_with_themes(&custom_launcher.apps, &THEMES);
    let mut palettes = BTreeMap::new();
    for slug in THEMES {
        if let Some(pal) = snap.launcher.theme_palettes.get(slug) {
            palettes.insert(slug.to_owned(), pal.clone());
        }
    }
    custom_launcher.theme_palettes = palettes;

    let mut tree_state = StartMenuState::new(
        KylverLook::default(),
        custom_launcher,
        LauncherConfig::default(),
    );
    tree_state.visible = true;
    tree_state.mode = ViewMode::Browse {
        route: "appearance.themes".to_owned(),
        breadcrumbs: vec!["Appearance".to_owned(), "Themes".to_owned()],
    };
    tree_state.active_menu = "appearance.themes".to_owned();
    tree_state.rebuild_all();

    let mut menu = swatch_menu(tree_state);
    render_swatches(&mut menu);
    check_all_palettes(&menu, snap);
}

#[test]
fn malformed_and_non_ascii_swatches_fall_back_to_theme_colors() {
    let mut bad_launcher = fixture_launcher();
    bad_launcher.menu_tree = tree_with_themes(&bad_launcher.apps, &["broken-theme"]);
    bad_launcher.theme_palettes.insert(
        "broken-theme".to_owned(),
        ThemePaletteSummary {
            background: "#€".to_owned(),
            dark_background: "#éa".to_owned(),
            darker_background: "#😀".to_owned(),
            lighter_background: "#ééé".to_owned(),
            foreground: "#😀😀".to_owned(),
            accent: "not-a-color".to_owned(),
            selection: "   ".to_owned(),
            muted: "#12345".to_owned(),
            red: "#€".to_owned(),
            orange: "#éa".to_owned(),
            yellow: "#😀".to_owned(),
            green: "#ééé".to_owned(),
            cyan: "".to_owned(),
            blue: "#zzzzzz".to_owned(),
            magenta: "#".to_owned(),
        },
    );
    let fallback_look = KylverLook::default();
    let mut bad_state = StartMenuState::new(
        fallback_look.clone(),
        bad_launcher,
        LauncherConfig::default(),
    );
    bad_state.active_menu = "appearance.themes".to_owned();
    bad_state.mode = ViewMode::Browse {
        route: "appearance.themes".to_owned(),
        breadcrumbs: vec!["Appearance".to_owned(), "Themes".to_owned()],
    };
    bad_state.rebuild_all();
    let mut menu = swatch_menu(bad_state);
    render_swatches(&mut menu);
    let rt = menu.panel.cpu_runtime();
    let bad_srgb = rt.runtime().srgb_blend();
    let bad_base = state::theme_swatch_key("broken-theme");
    let bad_pill_inst = painted_rect(rt, &bad_base);
    assert!(
        approx_rgba(
            bad_pill_inst.fill,
            expected_premul(fallback_look.bg_base, bad_srgb),
            0.02
        ),
        "malformed background must fall back to look.bg_base"
    );
    let bad_accent_inst = painted_rect(rt, &format!("{bad_base}-accent"));
    assert!(
        approx_rgba(
            bad_accent_inst.fill,
            expected_premul(fallback_look.accent, bad_srgb),
            0.02
        ),
        "malformed accent must fall back to look.accent"
    );
}
