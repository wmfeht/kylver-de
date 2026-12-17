// SPDX-License-Identifier: MIT

//! Plugin settings and representative sync outcomes.

use kylver_luau::{
    EnumOption, ManifestSource, SettingFieldKind, SettingFieldSchema, SyncCategory, SyncDefaultMode,
};
use kylver_protocol::ipc::{SyncTargetMode, SyncTargetState};
use kylver_services::SyncPluginDescriptor;
use kylver_tokens::ThemeTone;
use serde_json::Value;
use std::path::PathBuf;

pub(super) fn targets() -> Vec<SyncPluginDescriptor> {
    vec![gtk(), kitty(), ghostty(), zed(), neovim(), btop()]
}

fn kitty_schema() -> Vec<SettingFieldSchema> {
    vec![
        SettingFieldSchema {
            key: "sync_font".to_owned(),
            label: "Sync Monospace Font".to_owned(),
            description: Some(
                "Write Kylver's monospace typography token into Kitty's theme include.".to_owned(),
            ),
            section: Some("Appearance".to_owned()),
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "sync_opacity".to_owned(),
            label: "Sync Background Opacity".to_owned(),
            description: Some(
                "Mirror Kylver's surface opacity token to Kitty's background_opacity.".to_owned(),
            ),
            section: Some("Appearance".to_owned()),
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "opacity_override".to_owned(),
            label: "Custom Opacity Override".to_owned(),
            description: Some(
                "Leave at 0 to follow Kylver's surface opacity token, or set an explicit opacity."
                    .to_owned(),
            ),
            section: Some("Appearance".to_owned()),
            kind: SettingFieldKind::Float {
                min: Some(0.0),
                max: Some(1.0),
                step: Some(0.05),
                unit: None,
            },
        },
        SettingFieldSchema {
            key: "font_size_delta".to_owned(),
            label: "Font Size Offset".to_owned(),
            description: Some("Relative font size adjustment for Kitty terminal.".to_owned()),
            section: Some("Appearance".to_owned()),
            kind: SettingFieldKind::Int {
                min: Some(-4),
                max: Some(8),
                step: Some(1),
                unit: Some("pt".to_owned()),
            },
        },
        palette_style(),
        SettingFieldSchema {
            key: "extra_includes".to_owned(),
            label: "Extra Include Files".to_owned(),
            description: Some("Additional Kitty include snippets appended after theme.".to_owned()),
            section: Some("Advanced".to_owned()),
            kind: SettingFieldKind::StringList,
        },
    ]
}

fn palette_style() -> SettingFieldSchema {
    SettingFieldSchema {
        key: "palette_style".to_owned(),
        label: "Palette Style".to_owned(),
        description: Some(
            "Choose between full semantic colors or desaturated muted accents.".to_owned(),
        ),
        section: Some("Colors".to_owned()),
        kind: SettingFieldKind::Enum {
            options: vec![
                EnumOption {
                    value: "semantic".to_owned(),
                    label: "Semantic".to_owned(),
                    description: Some("Match Kylver theme colors directly".to_owned()),
                },
                EnumOption {
                    value: "muted".to_owned(),
                    label: "Muted".to_owned(),
                    description: Some("Soften ANSI saturation for long sessions".to_owned()),
                },
            ],
        },
    }
}

fn gtk() -> SyncPluginDescriptor {
    let mut gtk_defaults = serde_json::Map::new();
    gtk_defaults.insert("sync_font".to_owned(), Value::Bool(true));
    gtk_defaults.insert("sync_cursor".to_owned(), Value::Bool(true));
    gtk_defaults.insert("custom_css_note".to_owned(), Value::String(String::new()));
    let gtk_schema = vec![
        SettingFieldSchema {
            key: "sync_font".to_owned(),
            label: "Sync Interface Font".to_owned(),
            description: Some("Apply Kylver's sans-serif font to GTK3/GTK4 settings.".to_owned()),
            section: Some("Typography".to_owned()),
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "sync_cursor".to_owned(),
            label: "Sync Cursor Theme".to_owned(),
            description: Some(
                "Mirror cursor theme and size into GSettings and GTK INI.".to_owned(),
            ),
            section: Some("Pointer".to_owned()),
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "custom_css_note".to_owned(),
            label: "Custom CSS Comment".to_owned(),
            description: Some("Optional header comment written into kylver-colors.css.".to_owned()),
            section: Some("Advanced".to_owned()),
            kind: SettingFieldKind::String {
                placeholder: Some("Managed by Kylver".to_owned()),
                secret: false,
            },
        },
    ];
    SyncPluginDescriptor {
        status: SyncTargetState::Ok,
        last_run_unix: Some(1_797_200_000),
        owned_file_count: 3,
        defaults: gtk_defaults.clone(),
        settings_schema: gtk_schema,
        resolved_settings: gtk_defaults,
        ..bundled_plugin(
            "kylver.gtk",
            "GTK 3 / 4 & GSettings",
            SyncCategory::Toolkit,
            "Syncs Kylver theme colors, font, cursor, and color-scheme to GTK and GSettings.",
        )
    }
}

fn kitty() -> SyncPluginDescriptor {
    let mut kitty_defaults = serde_json::Map::new();
    kitty_defaults.insert("sync_font".to_owned(), Value::Bool(true));
    kitty_defaults.insert("sync_opacity".to_owned(), Value::Bool(true));
    kitty_defaults.insert("opacity_override".to_owned(), serde_json::json!(0.0));
    kitty_defaults.insert("font_size_delta".to_owned(), serde_json::json!(0));
    kitty_defaults.insert(
        "palette_style".to_owned(),
        Value::String("semantic".to_owned()),
    );
    kitty_defaults.insert("extra_includes".to_owned(), serde_json::json!([]));

    let kitty_schema = kitty_schema();
    SyncPluginDescriptor {
        status: SyncTargetState::Ok,
        last_run_unix: Some(1_797_200_000),
        owned_file_count: 2,
        defaults: kitty_defaults.clone(),
        settings_schema: kitty_schema,
        resolved_settings: kitty_defaults,
        ..bundled_plugin(
            "kylver.kitty",
            "Kitty Terminal",
            SyncCategory::Terminal,
            "Syncs Kylver theme colors, ANSI 16 palette, font, and opacity to Kitty.",
        )
    }
}

fn bundled_plugin(
    id: &str,
    name: &str,
    category: SyncCategory,
    description: &str,
) -> SyncPluginDescriptor {
    let plugin_dir = PathBuf::from("/usr/share/kylver/sync").join(id);
    SyncPluginDescriptor {
        id: id.to_owned(),
        name: name.to_owned(),
        version: "0.1.0".to_owned(),
        category,
        description: description.to_owned(),
        default_mode: SyncDefaultMode::Auto,
        source: ManifestSource::Bundled,
        entry_path: plugin_dir.join("sync.luau"),
        plugin_dir,
        mode: SyncTargetMode::Auto,
        tone_override: None,
        effective_tone: ThemeTone::Default,
        detected: true,
        active: true,
        status: SyncTargetState::NeverRun,
        last_run_unix: None,
        last_error: None,
        conflict_paths: Vec::new(),
        owned_file_count: 0,
        defaults: serde_json::Map::new(),
        settings_schema: Vec::new(),
        user_settings: serde_json::Map::new(),
        resolved_settings: serde_json::Map::new(),
        uses_commands: false,
        trusted_for_commands: true,
    }
}

fn ghostty() -> SyncPluginDescriptor {
    SyncPluginDescriptor {
        tone_override: Some(ThemeTone::Darker),
        effective_tone: ThemeTone::Darker,
        status: SyncTargetState::Conflict,
        last_run_unix: Some(1_797_199_900),
        conflict_paths: vec!["/virtual/config/ghostty/kylver-theme".to_owned()],
        owned_file_count: 2,
        ..bundled_plugin(
            "kylver.ghostty",
            "Ghostty Terminal",
            SyncCategory::Terminal,
            "Syncs Kylver palette and ANSI 16 colors to Ghostty with live SIGUSR2 reload.",
        )
    }
}

fn zed() -> SyncPluginDescriptor {
    SyncPluginDescriptor {
        detected: false,
        active: false,
        status: SyncTargetState::NotDetected,
        ..bundled_plugin(
            "kylver.zed",
            "Zed Editor",
            SyncCategory::Editor,
            "Merges Kylver theme hints and typography into Zed settings.json.",
        )
    }
}

fn neovim() -> SyncPluginDescriptor {
    SyncPluginDescriptor {
        mode: SyncTargetMode::Disabled,
        active: false,
        status: SyncTargetState::Disabled,
        ..bundled_plugin(
            "kylver.neovim",
            "Neovim",
            SyncCategory::Editor,
            "Writes lua/kylver_theme.lua palette module and optional colorscheme hint.",
        )
    }
}

fn btop() -> SyncPluginDescriptor {
    SyncPluginDescriptor {
        id: "kylver.btop".to_owned(),
        name: "btop System Monitor".to_owned(),
        version: "0.1.0".to_owned(),
        category: SyncCategory::Cli,
        description: "Generates btop theme file and sends SIGUSR2 to running btop sessions."
            .to_owned(),
        default_mode: SyncDefaultMode::Auto,
        source: ManifestSource::User,
        plugin_dir: PathBuf::from("/virtual/config/kylver/sync/kylver.btop"),
        entry_path: PathBuf::from("/virtual/config/kylver/sync/kylver.btop/sync.luau"),
        mode: SyncTargetMode::Enabled,
        tone_override: None,
        effective_tone: ThemeTone::Default,
        detected: true,
        active: true,
        status: SyncTargetState::Error,
        last_run_unix: Some(1_797_199_800),
        last_error: Some("sync.luau:14: attempt to index nil with 'accent'".to_owned()),
        conflict_paths: Vec::new(),
        owned_file_count: 1,
        defaults: serde_json::Map::new(),
        settings_schema: Vec::new(),
        user_settings: serde_json::Map::new(),
        resolved_settings: serde_json::Map::new(),
        uses_commands: false,
        trusted_for_commands: false,
    }
}
