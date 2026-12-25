// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn idle_and_lock_config_toml_round_trip_aliases_and_clamping() {
    let defaults = ShellConfig::from_toml_str("").expect("empty toml parses");
    assert_default_display_timeouts(&defaults.idle);
    assert_default_lock_and_suspend(&defaults.idle);

    assert_default_lock_triggers(&defaults.lock);
    assert_default_lock_controls(&defaults.lock);
    assert_default_power_controls(&defaults.lock);
}

#[test]
fn parses_aliased_idle_and_lock_overrides() {
    // Verify `dim_secs` alias, kebab-case & snake_case enum parsing, and value clamping.
    let aliased = ShellConfig::from_toml_str(
        r#"
[idle]
dim_secs = 90
dim_percent = 0
dpms_secs = 999999
lock_secs = 420
suspend_secs = 999999
suspend_on_battery_only = false

[lock]
pam_service = "   "
lock_on_sleep = false
lock_on_vt_return = true
allow_media_keys = false
allow_vt_switch_while_locked = false
show_media_widget = false
show_power_pills = false
lid_close_action = "disable_internal_panel"
power_button_action = "lock"
"#,
    )
    .expect("aliased idle & lock toml parses");

    assert_clamped_display_timeouts(&aliased.idle);
    assert_custom_lock_and_suspend(&aliased.idle);

    assert_custom_lock_triggers(&aliased.lock);
    assert_restricted_lock_controls(&aliased.lock);
    assert_custom_power_controls(&aliased.lock);
}

#[test]
fn round_trips_clamped_dim_and_trimmed_pam_service() {
    // High dim_percent clamps to 100 and explicit pam_service trims whitespace & round-trips.
    let custom = ShellConfig::from_toml_str(
        r#"
[idle]
screensaver_secs = 120
dim_percent = 250
dpms_secs = 240
lock_secs = 300
suspend_secs = 1800
suspend_on_battery_only = true

[lock]
pam_service = "  kylver-lock  "
lid_close_action = "lock-only"
power_button_action = "suspend"
"#,
    )
    .expect("custom idle & lock toml parses");
    assert_eq!(custom.idle.dim_percent, MAX_IDLE_DIM_PERCENT);
    assert_eq!(custom.lock.pam_service.as_deref(), Some("kylver-lock"));
    assert_lock_only_and_suspend(&custom.lock);

    let serialized = custom
        .to_toml_string_pretty()
        .expect("serialize shell.toml");
    let reparsed = ShellConfig::from_toml_str(&serialized).expect("reparse shell.toml");
    assert_eq!(reparsed, custom);
}

#[test]
fn component_09_config_defaults_aliases_clamping_and_legacy_backwards_compat() {
    let defaults = ShellConfig::from_toml_str("").expect("empty toml parses");
    assert_default_launcher_actions(&defaults.launcher);

    assert_default_timeout_accessors(&defaults.idle);
    assert_eq!(defaults.idle.lock_secs, DEFAULT_LOCK_SECS);
    assert_eq!(defaults.idle.suspend_secs, DEFAULT_SUSPEND_SECS);

    assert_default_power_actions(&defaults.power);
    assert!(!defaults.power.charge_limit_enabled);
    assert_eq!(
        defaults.power.charge_limit_pct,
        DEFAULT_POWER_CHARGE_LIMIT_PCT
    );

    let lock_screen: &LockScreenConfig = &defaults.lock;
    assert_lock_screen_widgets(lock_screen);
    assert_lock_screen_effects(lock_screen);

    assert_eq!(defaults.audio.system_bell_mode, SystemBellMode::Sound);
}

#[test]
fn system_bell_mode_names() {
    for (mode, name) in [
        (SystemBellMode::Sound, "sound"),
        (SystemBellMode::Visual, "visual"),
        (SystemBellMode::Both, "both"),
        (SystemBellMode::Off, "off"),
    ] {
        assert_eq!(mode.as_str(), name);
    }
}

#[test]
fn power_trigger_action_names() {
    for (mode, name) in [
        (PowerTriggerAction::Nothing, "nothing"),
        (PowerTriggerAction::Lock, "lock"),
        (PowerTriggerAction::Suspend, "suspend"),
        (PowerTriggerAction::Hibernate, "hibernate"),
        (PowerTriggerAction::Shutdown, "shutdown"),
        (PowerTriggerAction::Ask, "ask"),
    ] {
        assert_eq!(mode.as_str(), name);
    }
}

#[test]
fn legacy_idle_settings_keep_new_section_defaults() {
    // Legacy `screensaver_secs`-only shell.toml migrates losslessly with safe defaults for
    //    all new sections.
    let legacy = ShellConfig::from_toml_str(
        r#"
[idle]
screensaver_secs = 180
lock_secs = 420
"#,
    )
    .expect("legacy screensaver_secs-only toml parses");
    assert_legacy_dim_alias(&legacy.idle);
    assert_legacy_dpms_defaults(&legacy.idle);
    assert_eq!(legacy.idle.lock_secs, 420);
    assert_eq!(legacy.idle.suspend_secs, DEFAULT_SUSPEND_SECS);
    assert_default_launcher_actions(&legacy.launcher);
    assert_eq!(legacy.power, PowerPolicyConfig::default());
    assert_eq!(legacy.audio, AudioPreferencesConfig::default());
}

#[test]
fn round_trips_aliases_and_clamps_charging_limits() {
    // Component 09 aliases (`dim_secs`, `dpms_off_secs`, `show_media`,
    //    `lock_before_suspend`) and charge_limit_pct clamping (`50..=100`).
    let low_clamped = ShellConfig::from_toml_str(
        r#"
[launcher]
enable_calculator = false
enable_command_runner = false
confirm_power_actions = false

[idle]
dim_secs = 95
dpms_off_secs = 210
lock_secs = 330
suspend_secs = 900

[power]
lid_close_battery = "hibernate"
lid_close_ac = "nothing"
power_button = "shutdown"
charge_limit_enabled = true
charge_limit_pct = 10

[lock]
show_clock = false
show_media = false
blur_wallpaper = false
lock_before_suspend = false

[audio]
system_bell_mode = "visual"
"#,
    )
    .expect("aliased component 09 toml parses");

    assert_disabled_launcher_actions(&low_clamped.launcher);

    assert_custom_timeout_accessors(&low_clamped.idle);
    assert_custom_timeouts(&low_clamped.idle);

    assert_custom_power_actions(&low_clamped.power);
    assert!(low_clamped.power.charge_limit_enabled);
    assert_eq!(
        low_clamped.power.charge_limit_pct,
        MIN_POWER_CHARGE_LIMIT_PCT
    );

    assert_hidden_lock_widgets(&low_clamped.lock);
    assert_disabled_lock_effects(&low_clamped.lock);

    assert_eq!(low_clamped.audio.system_bell_mode, SystemBellMode::Visual);

    assert_upper_charge_limit();

    // Full TOML round-trip preserves every new section identically.
    let serialized = low_clamped
        .to_toml_string_pretty()
        .expect("serialize component 09 shell.toml");
    let reparsed =
        ShellConfig::from_toml_str(&serialized).expect("reparse component 09 shell.toml");
    assert_eq!(reparsed, low_clamped);
}

fn assert_default_display_timeouts(idle: &IdleConfig) {
    assert_eq!(idle.screensaver_secs, DEFAULT_SCREENSAVER_SECS);
    assert_eq!(idle.dim_percent, DEFAULT_IDLE_DIM_PERCENT);
    assert_eq!(idle.dpms_secs, DEFAULT_DPMS_SECS);
}

fn assert_default_lock_and_suspend(idle: &IdleConfig) {
    assert_eq!(idle.lock_secs, DEFAULT_LOCK_SECS);
    assert_eq!(idle.suspend_secs, DEFAULT_SUSPEND_SECS);
    assert!(idle.suspend_on_battery_only);
}

fn assert_clamped_display_timeouts(idle: &IdleConfig) {
    assert_eq!(idle.screensaver_secs, 90);
    assert_eq!(idle.dim_percent, MIN_IDLE_DIM_PERCENT);
    assert_eq!(idle.dpms_secs, MAX_IDLE_TIMEOUT_SECS);
}

fn assert_custom_lock_and_suspend(idle: &IdleConfig) {
    assert_eq!(idle.lock_secs, 420);
    assert_eq!(idle.suspend_secs, MAX_IDLE_TIMEOUT_SECS);
    assert!(!idle.suspend_on_battery_only);
}

fn assert_default_timeout_accessors(idle: &IdleConfig) {
    assert_eq!(idle.dim_secs(), DEFAULT_SCREENSAVER_SECS);
    assert_eq!(idle.screensaver_secs(), DEFAULT_SCREENSAVER_SECS);
    assert_eq!(idle.dpms_off_secs(), DEFAULT_DPMS_SECS);
}

fn assert_legacy_dim_alias(idle: &IdleConfig) {
    assert_eq!(idle.screensaver_secs, 180);
    assert_eq!(idle.dim_secs(), 180);
}

fn assert_legacy_dpms_defaults(idle: &IdleConfig) {
    assert_eq!(idle.dpms_secs, DEFAULT_DPMS_SECS);
    assert_eq!(idle.dpms_off_secs(), DEFAULT_DPMS_SECS);
}

fn assert_custom_timeout_accessors(idle: &IdleConfig) {
    assert_eq!(idle.dim_secs(), 95);
    assert_eq!(idle.screensaver_secs, 95);
    assert_eq!(idle.dpms_off_secs(), 210);
}

fn assert_custom_timeouts(idle: &IdleConfig) {
    assert_eq!(idle.dpms_secs, 210);
    assert_eq!(idle.lock_secs, 330);
    assert_eq!(idle.suspend_secs, 900);
}

fn assert_default_lock_triggers(lock: &LockConfig) {
    assert_eq!(lock.pam_service, None);
    assert!(lock.lock_on_sleep);
    assert!(!lock.lock_on_vt_return);
}

fn assert_default_lock_controls(lock: &LockConfig) {
    assert!(lock.allow_media_keys);
    assert!(lock.allow_vt_switch_while_locked);
    assert!(lock.show_media_widget);
}

fn assert_default_power_controls(lock: &LockConfig) {
    assert!(lock.show_power_pills);
    assert_eq!(lock.lid_close_action, LidCloseAction::LockAndSuspend);
    assert_eq!(lock.power_button_action, PowerButtonAction::ShowPowerMenu);
}

fn assert_custom_lock_triggers(lock: &LockConfig) {
    assert_eq!(lock.pam_service, None);
    assert!(!lock.lock_on_sleep);
    assert!(lock.lock_on_vt_return);
}

fn assert_restricted_lock_controls(lock: &LockConfig) {
    assert!(!lock.allow_media_keys);
    assert!(!lock.allow_vt_switch_while_locked);
    assert!(!lock.show_media_widget);
}

fn assert_custom_power_controls(lock: &LockConfig) {
    assert!(!lock.show_power_pills);
    assert_eq!(lock.lid_close_action, LidCloseAction::DisableInternalPanel);
    assert_eq!(lock.power_button_action, PowerButtonAction::Lock);
}

fn assert_lock_only_and_suspend(lock: &LockConfig) {
    assert_eq!(lock.lid_close_action, LidCloseAction::LockOnly);
    assert_eq!(lock.power_button_action, PowerButtonAction::Suspend);
}

fn assert_hidden_lock_widgets(lock: &LockConfig) {
    assert!(!lock.show_clock);
    assert!(!lock.show_media_widget);
    assert!(!lock.show_media());
}

fn assert_disabled_lock_effects(lock: &LockConfig) {
    assert!(!lock.blur_wallpaper);
    assert!(!lock.lock_on_sleep);
    assert!(!lock.lock_before_suspend());
}

fn assert_default_launcher_actions(launcher: &LauncherConfig) {
    assert!(launcher.enable_calculator);
    assert!(launcher.enable_command_runner);
    assert!(launcher.confirm_power_actions);
}

fn assert_default_power_actions(power: &PowerPolicyConfig) {
    assert_eq!(power.lid_close_battery, PowerTriggerAction::Suspend);
    assert_eq!(power.lid_close_ac, PowerTriggerAction::Lock);
    assert_eq!(power.power_button, PowerTriggerAction::Ask);
}

fn assert_custom_power_actions(power: &PowerPolicyConfig) {
    assert_eq!(power.lid_close_battery, PowerTriggerAction::Hibernate);
    assert_eq!(power.lid_close_ac, PowerTriggerAction::Nothing);
    assert_eq!(power.power_button, PowerTriggerAction::Shutdown);
}

fn assert_lock_screen_widgets(lock_screen: &LockScreenConfig) {
    assert!(lock_screen.show_clock);
    assert!(lock_screen.show_media());
    assert!(lock_screen.show_media_widget);
}

fn assert_lock_screen_effects(lock_screen: &LockScreenConfig) {
    assert!(lock_screen.blur_wallpaper);
    assert!(lock_screen.lock_before_suspend());
    assert!(lock_screen.lock_on_sleep);
}

fn assert_disabled_launcher_actions(launcher: &LauncherConfig) {
    assert!(!launcher.enable_calculator);
    assert!(!launcher.enable_command_runner);
    assert!(!launcher.confirm_power_actions);
}

fn assert_upper_charge_limit() {
    // Upper clamp check (`charge_limit_pct > 100` -> `100`).
    let high_clamped = ShellConfig::from_toml_str(
        r#"
[power]
charge_limit_pct = 250

[audio]
system_bell_mode = "both"
"#,
    )
    .expect("high charge limit clamps");
    assert_eq!(
        high_clamped.power.charge_limit_pct,
        MAX_POWER_CHARGE_LIMIT_PCT
    );
    assert_eq!(high_clamped.audio.system_bell_mode, SystemBellMode::Both);
}

#[test]
fn power_confirm_policy_resolves_conflicts_and_set_clears_extension_overrides() {
    let mut cfg = ShellConfig::default();
    let default_policy = cfg.power_confirm_policy();
    assert!(default_policy.enabled);
    assert!(default_policy.launcher_enabled);
    assert!(!default_policy.has_conflict);
    assert!(default_policy.conflicting_extensions().is_empty());

    assert!(cfg.extensions.set_extension_setting(
        "kylver.menu-dialog",
        POWER_CONFIRM_SETTING_KEY,
        serde_json::json!(false),
    ));
    let conflict_ext_off = cfg.power_confirm_policy();
    assert!(conflict_ext_off.enabled);
    assert!(conflict_ext_off.has_conflict);
    assert_eq!(
        conflict_ext_off.conflicting_extensions(),
        vec![("kylver.menu-dialog", false)]
    );

    cfg.launcher.confirm_power_actions = false;
    assert!(cfg.extensions.set_extension_setting(
        "kylver.menu-dialog",
        POWER_CONFIRM_SETTING_KEY,
        serde_json::json!(false),
    ));
    let agreed_off = cfg.power_confirm_policy();
    assert!(!agreed_off.enabled);
    assert!(!agreed_off.has_conflict);

    assert!(cfg.extensions.set_extension_setting(
        "kylver.power",
        POWER_CONFIRM_SETTING_KEY,
        serde_json::json!(true),
    ));
    let conflict_ext_on = cfg.power_confirm_policy();
    assert!(conflict_ext_on.enabled);
    assert!(conflict_ext_on.has_conflict);
    assert_eq!(
        conflict_ext_on.conflicting_extensions(),
        vec![("kylver.power", true)]
    );

    cfg.set_confirm_power_actions(false);
    let resolved_off = cfg.power_confirm_policy();
    assert!(!resolved_off.enabled);
    assert!(!resolved_off.launcher_enabled);
    assert!(!resolved_off.has_conflict);
    assert!(resolved_off.extension_overrides.is_empty());

    cfg.set_confirm_power_actions(true);
    let resolved_on = cfg.power_confirm_policy();
    assert!(resolved_on.enabled);
    assert!(resolved_on.launcher_enabled);
    assert!(!resolved_on.has_conflict);
}
