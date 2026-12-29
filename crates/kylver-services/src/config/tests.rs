// SPDX-License-Identifier: MIT

mod appearance;
mod bar;
mod clipboard;
mod hidden_apps;
mod layers;
mod osd;
mod patch;
mod power;

use crate::idle::{DEFAULT_LOCK_SECS, DEFAULT_SCREENSAVER_SECS};
use crate::notifications::{
    MAX_NOTIFICATION_HISTORY_LIMIT, MAX_NOTIFICATION_MAX_VISIBLE, MAX_NOTIFICATION_TIMEOUT_MS,
    MAX_NOTIFICATION_WIDTH, NotificationAnchor,
};

use super::*;

#[test]
fn parses_defaults_and_partial_toml_overrides() {
    let defaults = ShellConfig::from_toml_str("").expect("empty toml parses");
    assert_eq!(defaults, ShellConfig::default());
    assert_eq!(defaults.general.editor, None);
    assert_eq!(defaults.general.terminal, None);
    assert_default_bar_position(&defaults.bar);
    assert_eq!(defaults.bar.background, BarBackgroundMode::Opaque);
    assert_default_bar_floating_margins(&defaults.bar);
    assert_default_bar_contents(&defaults.bar);
    assert!(defaults.bar.fullscreen_passthrough);
    assert!(!defaults.bar.display_cutouts_enabled);
    assert_default_bar_outputs(&defaults.bar);
    assert_launcher_layout(&defaults.launcher);
    assert!(defaults.launcher.show_open_windows);
    assert_launcher_backdrop(&defaults.launcher);
    assert!(defaults.scrollbars.expand_on_hover);
    assert_eq!(
        defaults.scrollbars.hover_width,
        DEFAULT_SCROLLBAR_HOVER_WIDTH
    );
    assert_default_notifications_and_idle(&defaults);
    assert!(defaults.extensions.disabled.is_empty());
    assert!(defaults.extensions.settings.is_empty());
}

#[test]
fn parses_partial_shell_overrides() {
    let custom = ShellConfig::from_toml_str(
        r#"
[general]
editor = "  zed --wait  "
terminal = "  ghostty --gtk-single-instance=false  "

[bar]
position = "left"
background = "glassy"
floating = true
floating_margin_x = 16.0
floating_margin_y = 12.0
show_clock = false
bar_height_scale = 1.25
fullscreen_passthrough = false
display_cutouts_enabled = true

[bar.layout]
left = ["kylver.workspaces"]
center_begin = ["kylver.perf"]
center = ["kylver.clock"]
center_end = ["kylver.capture"]
right = ["kylver.audio", "kylver.power"]

[launcher]
layout = "start-menu"
pinned_layout = "tiles"
max_recent = 12
show_open_windows = false
top_inset_auto = false
top_inset_px = 48.0
backdrop_dim = 55

[scrollbars]
expand_on_hover = false
hover_width = 14

[notifications]
anchor = "bottom-left"
max_visible = 6
width = 380
default_timeout_ms = 6000
group_by_app = false
sound_enabled = true
muted_apps = ["Slack", "Discord"]

[idle]
screensaver_secs = 240
lock_secs = 600

[extensions]
disabled = ["kylver.perf", " kylver.perf ", ""]

[extensions.settings."kylver.clock"]
format_24h = true
show_seconds = false
"#,
    )
    .expect("custom toml parses");

    assert_custom_general(&custom.general);
    assert_custom_bar_appearance(&custom.bar);
    assert_custom_bar_margins(&custom.bar);
    assert_custom_bar_contents(&custom.bar);
    assert_custom_bar_layout(&custom.bar);
    assert_launcher_custom_layout(&custom.launcher);
    assert!(!custom.launcher.show_open_windows);
    assert_launcher_custom_backdrop(&custom.launcher);
    assert!(!custom.scrollbars.expand_on_hover);
    assert_eq!(custom.scrollbars.hover_width, 14);
    assert_notification_placement(&custom.notifications);
    assert_eq!(custom.notifications.default_timeout_ms, 6000);
    assert_notification_preferences(&custom.notifications);
    assert_eq!(custom.idle.screensaver_secs, 240);
    assert_eq!(custom.idle.lock_secs, 600);
    assert_custom_extensions(&custom.extensions);
}

#[test]
fn clamps_numeric_bounds_and_round_trips_atomically() {
    let clamped = ShellConfig::from_toml_str(
        r#"
[general]
editor = "   "
terminal = "  \t  "

[bar]
bar_height_scale = 9.0
floating_margin_x = 120.0
floating_margin_y = -4.0
background = "transparent"

[launcher]
max_recent = 999
top_inset_px = 500.0
backdrop_dim = 200

[scrollbars]
hover_width = 99

[notifications]
width = 999
maxVisible = 50
defaultTimeoutMs = 999999
historyLimit = 9999

[idle]
screensaver_secs = 999999
lock_secs = 999999
"#,
    )
    .expect("clamped parse");

    assert_eq!(clamped.general.editor, None);
    assert_eq!(clamped.general.terminal, None);
    assert_bar_bounds(&clamped.bar);
    assert_eq!(clamped.bar.background, BarBackgroundMode::Transparent);
    assert_launcher_limits(&clamped.launcher);
    assert_eq!(clamped.scrollbars.hover_width, MAX_SCROLLBAR_HOVER_WIDTH);
    assert_notification_size_limits(&clamped.notifications);
    assert_notification_retention_limits(&clamped.notifications);
    assert_eq!(clamped.idle.screensaver_secs, MAX_IDLE_TIMEOUT_SECS);
    assert_eq!(clamped.idle.lock_secs, MAX_IDLE_TIMEOUT_SECS);

    let mut full = clamped;
    configure_widgets_for_round_trip(&mut full);

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("kylver/shell.toml");
    assert_eq!(
        ShellConfig::load_from_path(&path).expect("missing returns default"),
        ShellConfig::default()
    );

    full.save_atomic(&path).expect("save atomic");
    let reloaded = ShellConfig::load_from_path(&path).expect("reload saved");
    assert_eq!(reloaded, full);
    assert_eq!(
        reloaded.extensions.extension_settings_json("kylver.clock"),
        serde_json::json!({ "format": "%H:%M", "nested": { "keep": 1 } })
    );
    let saved_toml = full.to_toml_string_pretty().expect("serialize shell.toml");
    assert!(!saved_toml.contains("\nlayout ="));
    assert!(!saved_toml.contains("\npinned_layout ="));
}

#[test]
fn extensions_config_helpers_toggle_and_clear_settings() {
    let mut ext = ExtensionsConfig::default();
    ext.set_disabled("kylver.perf", true);
    ext.set_disabled("kylver.perf", true);
    assert_eq!(ext.disabled, vec!["kylver.perf"]);
    assert!(ext.is_disabled("kylver.perf"));

    ext.set_disabled("kylver.perf", false);
    assert!(!ext.is_disabled("kylver.perf"));
    assert!(ext.disabled.is_empty());

    set_audio_step(&mut ext);
    // Setting Null deletes key and prunes empty table.
    assert!(ext.set_extension_setting("kylver.audio", "step", serde_json::Value::Null,));
    assert!(ext.extension_settings("kylver.audio").is_none());
    assert!(ext.settings.is_empty());
}

#[test]
fn non_finite_floats_reset_to_safe_defaults_and_nested_table_before_scalar_round_trips() {
    let non_finite = ShellConfig::from_toml_str(
        r#"
[bar]
bar_height_scale = nan
floating_margin_x = inf
floating_margin_y = -inf

[launcher]
top_inset_px = nan
"#,
    )
    .expect("non-finite TOML floats parse and normalize");
    assert_finite_bar_fallbacks(&non_finite.bar);
    assert_eq!(
        non_finite.launcher.top_inset_px,
        DEFAULT_LAUNCHER_TOP_INSET_PX
    );

    // Nested table key ("alpha") sorting lexicographically before a scalar key ("zebra")
    // must serialize to valid TOML and round-trip identically.
    let mut cfg = ShellConfig::default();
    assert!(cfg.extensions.set_extension_setting(
        "kylver.demo",
        "alpha",
        serde_json::json!({ "keep": 1 }),
    ));
    assert!(cfg.extensions.set_extension_setting(
        "kylver.demo",
        "zebra",
        serde_json::json!("value"),
    ));

    let serialized = cfg
        .to_toml_string_pretty()
        .expect("serialize nested table + trailing scalar");
    let reparsed = ShellConfig::from_toml_str(&serialized).expect("reparse nested table + scalar");
    assert_eq!(reparsed, cfg);
    assert_eq!(
        reparsed.extensions.extension_settings_json("kylver.demo"),
        serde_json::json!({ "alpha": { "keep": 1 }, "zebra": "value" })
    );
}

fn assert_default_bar_position(bar: &BarConfig) {
    assert_eq!(bar.position, BarPosition::Top);
    assert!(bar.position.is_horizontal());
    assert!(!bar.position.is_vertical());
}

fn assert_default_bar_floating_margins(bar: &BarConfig) {
    assert!(!bar.floating);
    assert_eq!(bar.floating_margin_x, DEFAULT_FLOATING_MARGIN_X);
    assert_eq!(bar.floating_margin_y, DEFAULT_FLOATING_MARGIN_Y);
}

fn assert_default_bar_contents(bar: &BarConfig) {
    assert!(bar.show_clock);
    assert!(bar.show_window_title);
    assert_eq!(bar.bar_height_scale, 1.0);
}

fn assert_default_bar_outputs(bar: &BarConfig) {
    assert_eq!(bar.display_mode, BarDisplayMode::All);
    assert_eq!(bar.display_output, None);
    assert!(bar.layout.is_none());
}

fn assert_launcher_layout(launcher: &LauncherConfig) {
    assert_eq!(launcher.max_recent, DEFAULT_MAX_RECENT);
}

fn assert_launcher_backdrop(launcher: &LauncherConfig) {
    assert!(launcher.top_inset_auto);
    assert_eq!(launcher.top_inset_px, DEFAULT_LAUNCHER_TOP_INSET_PX);
    assert_eq!(launcher.backdrop_dim, DEFAULT_LAUNCHER_BACKDROP_DIM);
}

fn assert_launcher_custom_layout(launcher: &LauncherConfig) {
    assert_eq!(launcher.max_recent, 12);
}

fn assert_launcher_custom_backdrop(launcher: &LauncherConfig) {
    assert!(!launcher.top_inset_auto);
    assert_eq!(launcher.top_inset_px, 48.0);
    assert_eq!(launcher.backdrop_dim, 55);
}

fn assert_launcher_limits(launcher: &LauncherConfig) {
    assert_eq!(launcher.max_recent, MAX_RECENT_LIMIT);
    assert_eq!(launcher.top_inset_px, MAX_LAUNCHER_TOP_INSET_PX);
    assert_eq!(launcher.backdrop_dim, MAX_LAUNCHER_BACKDROP_DIM);
}

fn assert_default_notifications_and_idle(defaults: &ShellConfig) {
    assert_eq!(defaults.notifications, NotificationsConfig::default());
    assert_eq!(defaults.idle.screensaver_secs, DEFAULT_SCREENSAVER_SECS);
    assert_eq!(defaults.idle.lock_secs, DEFAULT_LOCK_SECS);
}

fn assert_custom_general(general: &GeneralConfig) {
    assert_eq!(general.editor.as_deref(), Some("zed --wait"));
    assert_eq!(
        general.terminal.as_deref(),
        Some("ghostty --gtk-single-instance=false")
    );
}

fn assert_custom_bar_appearance(bar: &BarConfig) {
    assert_eq!(bar.position, BarPosition::Left);
    assert!(bar.position.is_vertical());
    assert_eq!(bar.background, BarBackgroundMode::Glassy);
}

fn assert_custom_bar_margins(bar: &BarConfig) {
    assert!(bar.floating);
    assert_eq!(bar.floating_margin_x, 16.0);
    assert_eq!(bar.floating_margin_y, 12.0);
}

fn assert_custom_bar_contents(bar: &BarConfig) {
    assert!(!bar.show_clock);
    assert!(bar.show_window_title);
    assert_eq!(bar.bar_height_scale, 1.25);
}

fn assert_custom_bar_layout(bar: &BarConfig) {
    assert!(!bar.fullscreen_passthrough);
    assert!(bar.display_cutouts_enabled);
    let layout = bar.layout.as_ref().expect("bar layout parsed");
    assert_eq!(layout.contains("kylver.clock"), Some(BarZone::Center));
    assert_eq!(layout.contains("kylver.power"), Some(BarZone::Right));
}

fn assert_notification_placement(notifications: &NotificationsConfig) {
    assert_eq!(notifications.anchor, NotificationAnchor::BottomLeft);
    assert_eq!(notifications.max_visible, 6);
    assert_eq!(notifications.width, 380);
}

fn assert_notification_preferences(notifications: &NotificationsConfig) {
    assert!(!notifications.group_by_app);
    assert!(notifications.sound_enabled);
    assert_eq!(notifications.muted_apps, vec!["Slack", "Discord"]);
}

fn assert_custom_extensions(extensions: &ExtensionsConfig) {
    assert_eq!(extensions.disabled, vec!["kylver.perf"]);
    assert!(extensions.is_disabled("kylver.perf"));
    assert_eq!(
        extensions.extension_settings_json("kylver.clock"),
        serde_json::json!({ "format_24h": true, "show_seconds": false })
    );
}

fn assert_bar_bounds(bar: &BarConfig) {
    assert_eq!(bar.bar_height_scale, MAX_BAR_HEIGHT_SCALE);
    assert_eq!(bar.floating_margin_x, MAX_FLOATING_MARGIN);
    assert_eq!(bar.floating_margin_y, 0.0);
}

fn assert_notification_size_limits(notifications: &NotificationsConfig) {
    assert_eq!(notifications.width, MAX_NOTIFICATION_WIDTH);
    assert_eq!(notifications.max_visible, MAX_NOTIFICATION_MAX_VISIBLE);
}

fn assert_notification_retention_limits(notifications: &NotificationsConfig) {
    assert_eq!(
        notifications.default_timeout_ms,
        MAX_NOTIFICATION_TIMEOUT_MS
    );
    assert_eq!(notifications.history_limit, MAX_NOTIFICATION_HISTORY_LIMIT);
}

fn configure_widgets_for_round_trip(full: &mut ShellConfig) {
    full.bar.layout = Some(BarLayoutConfig {
        left: vec!["kylver.workspaces".to_owned()],
        center_begin: Vec::new(),
        center: vec!["kylver.clock".to_owned()],
        center_end: Vec::new(),
        right: vec!["kylver.audio".to_owned(), "kylver.power".to_owned()],
    });
    full.extensions.set_disabled("kylver.tray", true);
    assert!(full.extensions.set_extension_setting(
        "kylver.clock",
        "format",
        serde_json::json!("%H:%M"),
    ));
    // Null strips the key instead of failing TOML serialization.
    assert!(full.extensions.set_extension_setting(
        "kylver.clock",
        "nested",
        serde_json::json!({ "keep": 1, "drop": null }),
    ));
    assert!(!full.extensions.set_extension_setting(
        "kylver.clock",
        "missing",
        serde_json::Value::Null,
    ));
}

fn set_audio_step(ext: &mut ExtensionsConfig) {
    assert!(ext.set_extension_setting("kylver.audio", "step", serde_json::json!(5),));
    assert_eq!(
        ext.extension_settings("kylver.audio")
            .and_then(|t| t.get("step"))
            .and_then(toml::Value::as_integer),
        Some(5)
    );
}

fn assert_finite_bar_fallbacks(bar: &BarConfig) {
    assert_eq!(bar.bar_height_scale, 1.0);
    assert_eq!(bar.floating_margin_x, DEFAULT_FLOATING_MARGIN_X);
    assert_eq!(bar.floating_margin_y, DEFAULT_FLOATING_MARGIN_Y);
}

#[test]
fn parses_and_normalizes_capture_annotate_command() {
    let defaults = ShellConfig::from_toml_str("").expect("default config");
    assert_eq!(defaults.capture.annotate_command, DEFAULT_ANNOTATE_COMMAND);

    let custom = ShellConfig::from_toml_str(
        r#"
[capture]
annotate_command = "  swappy -f {input} -o {output}  "
"#,
    )
    .expect("custom capture config");
    assert_eq!(
        custom.capture.annotate_command,
        "swappy -f {input} -o {output}"
    );

    let blank = ShellConfig::from_toml_str(
        r#"
[capture]
annotate_command = "   "
"#,
    )
    .expect("blank capture config");
    assert_eq!(blank.capture.annotate_command, DEFAULT_ANNOTATE_COMMAND);
}

#[test]
fn launcher_transparency_defaults_true_and_round_trips_false() {
    assert!(LauncherConfig::default().transparency);

    let omitted: LauncherConfig = toml::from_str("max_recent = 4\n").expect("omitted launcher");
    assert!(omitted.transparency);

    let shell_omitted = ShellConfig::from_toml_str("[launcher]\nbackdrop_dim = 20\n")
        .expect("shell with omitted transparency");
    assert!(shell_omitted.launcher.transparency);

    let mut cfg = ShellConfig::default();
    cfg.launcher.transparency = false;
    let serialized = cfg.to_toml_string_pretty().expect("serialize shell config");
    assert!(serialized.contains("transparency = false"));

    let round_tripped = ShellConfig::from_toml_str(&serialized).expect("re-parse shell config");
    assert!(!round_tripped.launcher.transparency);
}
