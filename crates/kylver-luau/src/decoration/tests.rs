// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;

use kylver_core::{
    ButtonSide, ButtonStyle, ChromeBackground, ChromeDivider, ChromeMode, ChromeProvider, ColorRef,
    TabCloseVisibility, TabStyle, TabTruncation, TitlebarAlign, TitlebarButton,
    WindowDecorationContext, WindowId,
};
use tempfile::TempDir;

use super::*;

fn bundled_decorations_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../decorations")
}

fn write_pack(root: &Path, dir_name: &str, id: &str, script: &str) -> PathBuf {
    let dir = root.join(dir_name);
    fs::create_dir_all(&dir).expect("mkdir pack");
    let manifest = format!(
        "id = \"{id}\"\nname = \"{id}\"\nversion = \"0.1.0\"\nkind = \"decoration\"\nentry = \"decoration.luau\"\n"
    );
    fs::write(dir.join("manifest.toml"), manifest).expect("write manifest");
    fs::write(dir.join("decoration.luau"), script).expect("write script");
    dir
}

#[test]
fn bundled_chrome_packs_load_in_canonical_order_and_resolve_distinct_recipes() {
    let reg = DecorationPluginRegistry::discover(vec![bundled_decorations_dir()], None);
    assert_eq!(reg.active_id(), DEFAULT_DECORATION_ID);
    assert!(reg.is_plugin_loaded());
    assert_eq!(
        reg.ordered_decoration_ids(),
        vec!["kylver.default", "kylver.compact", "kylver.left"]
    );

    let focused_ctx = WindowDecorationContext {
        window_id: WindowId(1),
        focused: true,
        chrome_mode: ChromeMode::Titlebar,
        ..WindowDecorationContext::default()
    };

    let def = reg.resolve(&focused_ctx);
    assert_eq!(def.titlebar.height, Some(41.0));
    assert_eq!(
        (def.titlebar.button_side, def.titlebar.button_style),
        (ButtonSide::Right, ButtonStyle::Icons)
    );
    assert_eq!(
        def.titlebar.buttons,
        vec![
            TitlebarButton::Pin,
            TitlebarButton::Minimize,
            TitlebarButton::Maximize,
            TitlebarButton::Close
        ]
    );
    let tabs = def.tab_strip;
    assert_eq!(tabs.style, TabStyle::Pills);
    assert_eq!(tabs.close_visibility, TabCloseVisibility::Always);

    let mut reg = reg;
    assert_eq!(
        reg.set_active("compact").expect("compact"),
        "kylver.compact"
    );
    let compact = reg.resolve(&focused_ctx);
    assert_eq!(compact.titlebar.height, Some(30.0));
    assert_eq!(compact.titlebar.button_style, ButtonStyle::Pills);
    assert_eq!(
        compact.titlebar.buttons,
        vec![
            TitlebarButton::Minimize,
            TitlebarButton::Maximize,
            TitlebarButton::Close
        ]
    );
    let tabs = compact.tab_strip;
    assert_eq!(tabs.style, TabStyle::Compact);
    assert_eq!(tabs.close_visibility, TabCloseVisibility::Hover);
    assert_eq!(tabs.close_size, Some(24.0));
}

#[test]
fn bundled_left_keeps_traffic_light_targets_adjacent_across_focus_changes() {
    let mut reg = DecorationPluginRegistry::discover(vec![bundled_decorations_dir()], None);
    assert_eq!(reg.set_active("left").expect("left"), "kylver.left");
    let focused_ctx = WindowDecorationContext {
        focused: true,
        chrome_mode: ChromeMode::Titlebar,
        ..WindowDecorationContext::default()
    };
    let left = reg.resolve(&focused_ctx);
    let inactive = reg.resolve(&WindowDecorationContext {
        focused: false,
        ..focused_ctx
    });
    for bar in [&left.titlebar, &inactive.titlebar] {
        assert_eq!(bar.height, Some(28.0));
        assert_eq!(bar.padding_x, Some(4.0));
        assert_eq!((bar.button_size, bar.button_gap), (Some(20.0), Some(0.0)));
    }
    assert_ne!(left.titlebar.background, inactive.titlebar.background);
    let inactive_light = reg.resolve(&WindowDecorationContext {
        focused: false,
        is_light: true,
        ..focused_ctx
    });
    assert_eq!(inactive_light.titlebar.background, ChromeBackground::Raised);

    let bar = left.titlebar;
    assert_eq!(bar.title_align, TitlebarAlign::Center);
    assert_eq!(
        (bar.button_side, bar.button_style),
        (ButtonSide::Left, ButtonStyle::Dots)
    );
    assert_eq!(
        bar.buttons,
        vec![
            TitlebarButton::Close,
            TitlebarButton::Minimize,
            TitlebarButton::Maximize
        ]
    );
    let tabs = left.tab_strip;
    assert_eq!(tabs.style, TabStyle::Folders);
    assert_eq!(tabs.close_visibility, TabCloseVisibility::Active);

    let urgent_ctx = WindowDecorationContext {
        urgent: true,
        ..focused_ctx
    };
    let urgent = reg.resolve(&urgent_ctx);
    assert_eq!(urgent.titlebar.divider, ChromeDivider::Accent);
    assert_eq!(urgent.tab_strip.divider, ChromeDivider::Accent);
    assert_eq!(
        urgent.tab_strip.urgent_indicator,
        Some(ColorRef::token("border.danger"))
    );
}

const CONDITIONAL_RULES: &str = r##"
--!strict
return {
	base = {
		titlebar = {
			height = 36,
			buttons = { "icon", "pin", "close" },
			background = "#112233",
		},
		tab_strip = {
			style = "underline",
			truncate = "clip",
			active_indicator = { token = "accent", alpha = 0.85 },
			hover_background = "surface.elevated",
		},
	},
	rules = {
		{
			when = { app_id = "org.example.*", floating = true, chrome = "titlebar" },
			titlebar = {
				enabled = false,
			},
		},
		{
			when = { focused = false },
			titlebar = {
				divider = "none",
				background = "transparent",
			},
		},
	},
}
"##;

#[test]
fn conditional_rules_match_app_id_floating_chrome_and_colors() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = write_pack(tmp.path(), "custom", "user.custom", CONDITIONAL_RULES);
    let plugin = LuauDecorationPlugin::load_dir(&dir).expect("load custom pack");

    let base_ctx = WindowDecorationContext {
        focused: true,
        floating: true,
        chrome_mode: ChromeMode::Titlebar,
        app_id: "org.other.app",
        ..WindowDecorationContext::default()
    };
    let base = plugin.resolve(&base_ctx);
    assert!(base.titlebar.enabled);
    assert_eq!(
        base.titlebar.buttons,
        vec![
            TitlebarButton::Icon,
            TitlebarButton::Pin,
            TitlebarButton::Close
        ]
    );
    assert!(matches!(
        base.titlebar.background,
        ChromeBackground::Color(ColorRef::Rgba(_))
    ));
    let tabs = base.tab_strip;
    assert_eq!(tabs.style, TabStyle::Underline);
    assert_eq!(tabs.truncate, TabTruncation::Clip);
    assert_eq!(
        tabs.hover_background,
        Some(ColorRef::token("surface.elevated"))
    );

    let matched_ctx = WindowDecorationContext {
        app_id: "org.example.dialog",
        ..base_ctx
    };
    assert!(!plugin.resolve(&matched_ctx).titlebar.enabled);

    let unfocused_ctx = WindowDecorationContext {
        focused: false,
        ..matched_ctx
    };
    let unfocused = plugin.resolve(&unfocused_ctx);
    assert_eq!(unfocused.titlebar.divider, ChromeDivider::None);
    assert_eq!(unfocused.titlebar.background, ChromeBackground::Transparent);
}

#[test]
fn unknown_enum_values_and_corrupt_reload_preserve_last_known_good() {
    let tmp = TempDir::new().expect("tempdir");
    let dir = write_pack(
        tmp.path(),
        "custom",
        "user.custom",
        "return { titlebar = { height = 34, button_style = 'dots' } }",
    );
    let mut reg =
        DecorationPluginRegistry::discover(vec![tmp.path().to_path_buf()], Some("user.custom"));
    assert_eq!(
        reg.resolve(&WindowDecorationContext::default())
            .titlebar
            .height,
        Some(34.0)
    );

    fs::write(
        dir.join("decoration.luau"),
        "return { titlebar = { button_style = 'sparkle' } }",
    )
    .expect("write bad pack");
    reg.rescan_and_reload();
    assert_eq!(
        reg.resolve(&WindowDecorationContext::default())
            .titlebar
            .button_style,
        ButtonStyle::Dots
    );
}

#[test]
fn root_fields_apply_alongside_base_table() {
    let tmp = TempDir::new().expect("tempdir");
    let script = r#"
return {
	base = {
		titlebar = { height = 36, button_style = "dots" },
	},
	titlebar = { padding_x = 12 },
	tab_strip = { style = "compact" },
}
"#;
    let dir = write_pack(tmp.path(), "hybrid", "user.hybrid", script);
    let plugin = LuauDecorationPlugin::load_dir(&dir).expect("load hybrid pack");
    let spec = plugin.resolve(&WindowDecorationContext::default());
    assert_eq!(
        (spec.titlebar.height, spec.titlebar.padding_x),
        (Some(36.0), Some(12.0))
    );
    assert_eq!(spec.titlebar.button_style, ButtonStyle::Dots);
    assert_eq!(spec.tab_strip.style, TabStyle::Compact);
}
