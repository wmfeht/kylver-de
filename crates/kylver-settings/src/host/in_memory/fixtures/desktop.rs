// SPDX-License-Identifier: MIT

use kylver_luau::{DefaultValue, EnumOption, FocusPolicy, SettingFieldKind, SettingFieldSchema};
use kylver_services::{EditorTarget, ThemeOwnership};
use kylver_tokens::{DEFAULT_DECORATION_ID, SemanticTokens, bundled_presets};
use serde_json::Value;
use std::path::PathBuf;

use crate::host::{
    DecorationPackSummary, ExtensionHealth, ExtensionSettingsDescriptor, LayoutPluginSummary,
    PinnedItemSummary, ThemeCatalogEntry, format_theme_display_name,
};

pub(super) fn catalog() -> Vec<ThemeCatalogEntry> {
    let mut catalog: Vec<ThemeCatalogEntry> = bundled_presets()
        .into_iter()
        .map(|tokens| {
            let slug = tokens.name.clone();
            let name = format_theme_display_name(&slug);
            let is_light = tokens.is_light;
            ThemeCatalogEntry {
                slug,
                name,
                is_light,
                is_custom: false,
                ownership: ThemeOwnership::Stock,
                origin_stock: None,
                cloned_from: None,
                stock_available: true,
                path: None,
                tokens,
            }
        })
        .collect();

    // Add one custom theme entry to exercise "Custom" badge & edit icon in Appearance.
    let mut custom_tokens = SemanticTokens::dark_default();
    custom_tokens.name = "everforest".to_owned();
    custom_tokens.surface.base = kylver_tokens::Rgba::from_rgb8(45, 53, 59);
    custom_tokens.surface.accent = kylver_tokens::Rgba::from_rgb8(127, 187, 179);
    catalog.push(ThemeCatalogEntry {
        slug: "everforest".to_owned(),
        name: "Everforest".to_owned(),
        is_light: false,
        is_custom: true,
        ownership: ThemeOwnership::Custom,
        origin_stock: None,
        cloned_from: None,
        stock_available: false,
        path: Some(PathBuf::from(
            "/virtual/config/kylver/themes/everforest.toml",
        )),
        tokens: custom_tokens,
    });

    catalog
}

pub(super) fn extensions() -> Vec<ExtensionSettingsDescriptor> {
    let clock_ext = clock();
    let mut broken_ext = make_fixture_ext("kylver.broken", "Broken Script", true, false);
    broken_ext.health = ExtensionHealth::Error(
            "runtime error: attempt to index nil with 'render'\nstack traceback:\n  init.luau:42: in function 'render'".to_owned(),
        );

    vec![
        make_fixture_ext("kylver.workspaces", "Workspaces", true, true),
        make_fixture_ext("kylver.media", "Media Player", true, true),
        clock_ext,
        make_fixture_ext("kylver.indicators", "Status Indicators", true, true),
        make_fixture_ext("kylver.stay-awake", "Stay Awake", true, true),
        make_fixture_ext("kylver.tray", "System Tray", true, true),
        make_fixture_ext("kylver.keyboard-layout", "Keyboard Layout", true, true),
        make_fixture_ext("kylver.bluetooth", "Bluetooth", true, true),
        make_fixture_ext("kylver.audio", "Audio", true, true),
        make_fixture_ext("kylver.network", "Network", true, true),
        make_fixture_ext("kylver.notifications", "Notifications", true, true),
        make_fixture_ext("kylver.power", "Power", true, true),
        make_fixture_ext("kylver.perf", "Performance", true, true),
        make_fixture_ext("kylver.osd", "On-Screen Display", true, false),
        broken_ext,
    ]
}

fn time_format() -> SettingFieldSchema {
    SettingFieldSchema {
        key: "format".to_owned(),
        label: "Time format".to_owned(),
        description: Some("Choose 12-hour or 24-hour clock format.".to_owned()),
        section: None,
        kind: SettingFieldKind::Enum {
            options: vec![
                EnumOption {
                    value: "24h".to_owned(),
                    label: "24-hour".to_owned(),
                    description: None,
                },
                EnumOption {
                    value: "12h".to_owned(),
                    label: "12-hour".to_owned(),
                    description: None,
                },
            ],
        },
    }
}

fn timezone() -> SettingFieldSchema {
    SettingFieldSchema {
        key: "timezone".to_owned(),
        label: "Timezone".to_owned(),
        description: Some("Select primary display timezone.".to_owned()),
        section: None,
        kind: SettingFieldKind::Enum {
            options: vec![
                EnumOption {
                    value: "local".to_owned(),
                    label: "System Local".to_owned(),
                    description: None,
                },
                EnumOption {
                    value: "UTC".to_owned(),
                    label: "UTC".to_owned(),
                    description: None,
                },
                EnumOption {
                    value: "America/New_York".to_owned(),
                    label: "New York".to_owned(),
                    description: None,
                },
                EnumOption {
                    value: "Asia/Tokyo".to_owned(),
                    label: "Tokyo".to_owned(),
                    description: None,
                },
            ],
        },
    }
}

fn custom_prefix() -> SettingFieldSchema {
    SettingFieldSchema {
        key: "custom_prefix".to_owned(),
        label: "Custom prefix".to_owned(),
        description: Some("Optional prefix rendered before the clock.".to_owned()),
        section: None,
        kind: SettingFieldKind::String {
            placeholder: Some("e.g. UTC".to_owned()),
            secret: false,
        },
    }
}

fn custom_rules() -> SettingFieldSchema {
    SettingFieldSchema {
        key: "custom_rules".to_owned(),
        label: "Custom formatting rules".to_owned(),
        description: Some("Structured formatting rules edited in Luau.".to_owned()),
        section: None,
        kind: SettingFieldKind::ObjectList {
            item_fields: vec![SettingFieldSchema {
                key: "pattern".to_owned(),
                label: "Pattern".to_owned(),
                description: None,
                section: None,
                kind: SettingFieldKind::String {
                    placeholder: None,
                    secret: false,
                },
            }],
        },
    }
}

fn make_fixture_ext(
    id: &str,
    name: &str,
    enabled: bool,
    is_bar_widget: bool,
) -> ExtensionSettingsDescriptor {
    ExtensionSettingsDescriptor {
        id: id.to_owned(),
        name: name.to_owned(),
        version: "0.1.0".to_owned(),
        description: format!("{name} built-in Kylver extension"),
        enabled,
        is_bar_widget,
        health: if enabled {
            ExtensionHealth::Active
        } else {
            ExtensionHealth::Disabled
        },
        settings_schema: Vec::new(),
        values: Value::Object(serde_json::Map::new()),
        bundled_dir: Some(PathBuf::from(format!("/usr/share/kylver/extensions/{id}"))),
        user_dir: Some(PathBuf::from(format!(
            "/virtual/config/kylver/extensions/{id}"
        ))),
        entry_file: "init.luau".to_owned(),
    }
}

pub(super) fn pinned_items() -> Vec<PinnedItemSummary> {
    vec![
        PinnedItemSummary {
            id: "apps.foot".to_owned(),
            label: "Foot Terminal".to_owned(),
            original_label: None,
            icon_override: None,
            color_override: None,
            folder_id: None,
            folder_name: None,
            available: true,
        },
        PinnedItemSummary {
            id: "apps.firefox".to_owned(),
            label: "Firefox".to_owned(),
            original_label: None,
            icon_override: None,
            color_override: None,
            folder_id: None,
            folder_name: None,
            available: true,
        },
    ]
}

pub(super) fn layouts() -> Vec<LayoutPluginSummary> {
    vec![
        master_layout(),
        dwindle_layout(),
        scroll_layout(),
        floating_layout(),
    ]
}

fn master_layout() -> LayoutPluginSummary {
    let mut layout = bundled_layout(
        "kylver.master",
        "Master Stack",
        "Default master-stack tiling layout.",
        FocusPolicy::Hover,
    );
    layout.icon = Some("layout-master".to_owned());
    layout
        .defaults
        .insert("min_master_ratio".to_owned(), DefaultValue::Float(0.20));
    layout
        .defaults
        .insert("max_master_ratio".to_owned(), DefaultValue::Float(0.80));
    layout.settings_schema = vec![SettingFieldSchema {
        key: "min_master_ratio".to_owned(),
        label: "Minimum master ratio".to_owned(),
        description: Some("Smallest allowed width fraction for the master window.".to_owned()),
        section: None,
        kind: SettingFieldKind::Float {
            min: Some(0.1),
            max: Some(0.5),
            step: Some(0.05),
            unit: None,
        },
    }];
    layout
}

fn dwindle_layout() -> LayoutPluginSummary {
    let mut layout = bundled_layout(
        "kylver.dwindle",
        "Dwindle",
        "Binary space partitioning Fibonacci dwindle layout.",
        FocusPolicy::Hover,
    );
    layout.icon = Some("layout-dwindle".to_owned());
    layout
        .defaults
        .insert("subsplit_ratio".to_owned(), DefaultValue::Float(0.50));
    layout
}

fn scroll_layout() -> LayoutPluginSummary {
    let mut layout = bundled_layout(
        "kylver.scroll",
        "Scroll",
        "Horizontal scrolling column layout with vertical stacks.",
        FocusPolicy::Hover,
    );
    layout.icon = Some("layout-scroll".to_owned());
    layout.defaults.insert(
        "default_column_width".to_owned(),
        DefaultValue::String("0.5".to_owned()),
    );
    layout.defaults.insert(
        "always_center_single_column".to_owned(),
        DefaultValue::Bool(true),
    );
    layout
}

fn floating_layout() -> LayoutPluginSummary {
    let mut layout = bundled_layout(
        "kylver.floating",
        "Floating",
        "Free-floating cascaded window layout with click focus.",
        FocusPolicy::Click,
    );
    layout.icon = Some("layout-floating".to_owned());
    layout
        .defaults
        .insert("cascade_step_px".to_owned(), DefaultValue::Int(36));
    layout
}

fn bundled_layout(
    id: &str,
    name: &str,
    description: &str,
    focus_policy: FocusPolicy,
) -> LayoutPluginSummary {
    let slug = id.strip_prefix("kylver.").unwrap_or(id);
    let user_dir = PathBuf::from(format!("/virtual/config/kylver/layouts/{slug}"));
    let bundled_dir = PathBuf::from(format!("/usr/share/kylver/layouts/{slug}"));
    LayoutPluginSummary {
        id: id.to_owned(),
        name: name.to_owned(),
        version: "0.1.0".to_owned(),
        description: description.to_owned(),
        icon: None,
        focus_policy,
        is_bundled: true,
        is_override: false,
        enabled: true,
        entry_file: "layout.luau".to_owned(),
        manifest_target: EditorTarget::BundledPlugin {
            bundled_dir: bundled_dir.clone(),
            user_dir: user_dir.clone(),
            entry_file: "manifest.toml".to_owned(),
        },
        script_target: EditorTarget::BundledPlugin {
            bundled_dir,
            user_dir,
            entry_file: "layout.luau".to_owned(),
        },
        defaults: std::collections::BTreeMap::new(),
        settings_schema: Vec::new(),
    }
}

pub(super) fn decorations() -> Vec<DecorationPackSummary> {
    vec![
        DecorationPackSummary {
            id: DEFAULT_DECORATION_ID.to_owned(),
            name: "Default".to_owned(),
            is_custom: false,
            editor_target: EditorTarget::File(PathBuf::from(
                "/virtual/config/kylver/decorations/default/decoration.luau",
            )),
        },
        DecorationPackSummary {
            id: "kylver.neon".to_owned(),
            name: "Neon".to_owned(),
            is_custom: false,
            editor_target: EditorTarget::File(PathBuf::from(
                "/virtual/config/kylver/decorations/neon/decoration.luau",
            )),
        },
        DecorationPackSummary {
            id: "kylver.minimal".to_owned(),
            name: "Minimal".to_owned(),
            is_custom: false,
            editor_target: EditorTarget::File(PathBuf::from(
                "/virtual/config/kylver/decorations/minimal/decoration.luau",
            )),
        },
    ]
}

fn clock() -> ExtensionSettingsDescriptor {
    let mut clock_ext = make_fixture_ext("kylver.clock", "Clock", true, true);
    clock_ext.settings_schema = vec![
        SettingFieldSchema {
            key: "show_seconds".to_owned(),
            label: "Show seconds".to_owned(),
            description: Some("Display seconds in the bar clock.".to_owned()),
            section: None,
            kind: SettingFieldKind::Bool,
        },
        SettingFieldSchema {
            key: "refresh_interval".to_owned(),
            label: "Refresh interval".to_owned(),
            description: Some("Polling interval in seconds.".to_owned()),
            section: None,
            kind: SettingFieldKind::Int {
                min: Some(1),
                max: Some(60),
                step: Some(1),
                unit: Some("s".to_owned()),
            },
        },
        SettingFieldSchema {
            key: "scale".to_owned(),
            label: "Clock scale".to_owned(),
            description: Some("Relative text scale multiplier.".to_owned()),
            section: None,
            kind: SettingFieldKind::Float {
                min: Some(0.5),
                max: Some(2.0),
                step: Some(0.1),
                unit: Some("x".to_owned()),
            },
        },
        time_format(),
        timezone(),
        custom_prefix(),
        SettingFieldSchema {
            key: "world_clocks".to_owned(),
            label: "World clocks".to_owned(),
            description: Some("Additional timezones shown in the calendar popup.".to_owned()),
            section: None,
            kind: SettingFieldKind::StringList,
        },
        custom_rules(),
    ];
    clock_ext.values = serde_json::json!({
        "show_seconds": false,
        "refresh_interval": 1,
        "scale": 1.0,
        "format": "24h",
        "timezone": "local",
        "custom_prefix": "",
        "world_clocks": ["UTC", "Tokyo"],
        "custom_rules": [{ "pattern": "%H:%M" }],
    });

    clock_ext
}
