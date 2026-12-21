// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_services::{BarBackgroundMode, BarDisplayMode, BarLayoutConfig, BarPosition};

use crate::host::{InMemorySettingsHost, KylverSettingsHost, LiveSettingsHost};
use crate::state::{SettingsPage, SettingsState};

#[test]
fn reset_widget_layout_preserves_floating_position_margins_and_appearance_on_reload() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = kylver_services::ServicePaths::in_dir(tmp.path());
    let user_shell_toml = paths.shell_config.clone().expect("shell_config path");
    let host = Arc::new(LiveSettingsHost::with_service_paths(
        paths,
        Some(tmp.path().join("config/keybinds.toml")),
        tmp.path().join("missing.sock"),
        None,
    ));
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let mut state = SettingsState::new(trait_host, SettingsPage::Bar);

    state.update_shell_config(|cfg| {
        cfg.bar.floating = true;
        cfg.bar.position = BarPosition::Bottom;
        cfg.bar.background = BarBackgroundMode::Glassy;
        cfg.bar.bar_height_scale = 1.25;
        cfg.bar.floating_margin_x = 18.0;
        cfg.bar.floating_margin_y = 14.0;
        cfg.bar.show_clock = false;
        cfg.bar.show_window_title = false;
        cfg.bar.fullscreen_passthrough = false;
        cfg.bar.display_cutouts_enabled = false;
        cfg.bar.display_mode = BarDisplayMode::Primary;
        cfg.bar.display_output = Some("HDMI-A-1".to_owned());
        cfg.bar.layout = Some(BarLayoutConfig {
            left: vec!["kylver.clock".to_owned()],
            center_begin: vec!["kylver.workspaces".to_owned()],
            center: Vec::new(),
            center_end: Vec::new(),
            right: vec!["custom.user-widget".to_owned()],
        });
    });

    state.reset_defaults(Some("bar_layout"));

    let reloaded = kylver_services::ShellConfig::load_from_path(&user_shell_toml)
        .expect("reload shell.toml from disk");
    assert_eq!(reloaded.bar.layout, None);
    assert_eq!(
        state.effective_bar_layout(),
        BarLayoutConfig::default_bundled()
    );
    assert!(reloaded.bar.floating);
    assert_eq!(reloaded.bar.position, BarPosition::Bottom);
    assert_eq!(reloaded.bar.background, BarBackgroundMode::Glassy);
    assert!((reloaded.bar.bar_height_scale - 1.25).abs() < 1e-4);
    assert!((reloaded.bar.floating_margin_x - 18.0).abs() < 1e-4);
    assert!((reloaded.bar.floating_margin_y - 14.0).abs() < 1e-4);
    assert!(!reloaded.bar.show_clock);
    assert!(!reloaded.bar.show_window_title);
    assert!(!reloaded.bar.fullscreen_passthrough);
    assert!(!reloaded.bar.display_cutouts_enabled);
    assert_eq!(reloaded.bar.display_mode, BarDisplayMode::Primary);
    assert_eq!(reloaded.bar.display_output.as_deref(), Some("HDMI-A-1"));
    assert_eq!(
        state.status_banner.as_deref(),
        Some("Reset bar widget layout to defaults")
    );
}

#[test]
fn confirm_reset_bar_defaults_respects_arm_cancel_escape_and_navigation() {
    let host = Arc::new(InMemorySettingsHost::new());
    let trait_host: Arc<dyn KylverSettingsHost> = Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
    let mut state = SettingsState::new(trait_host, SettingsPage::Bar);

    state.update_shell_config(|cfg| {
        cfg.bar.floating = true;
        cfg.bar.position = BarPosition::Left;
        cfg.bar.background = BarBackgroundMode::Transparent;
        cfg.bar.floating_margin_x = 22.0;
    });

    state.confirm_reset_bar_defaults();
    assert!(host.reset_defaults_calls().is_empty());
    assert!(state.shell_config.bar.floating);

    state.arm_reset_bar();
    assert!(state.confirm_reset_bar);
    let mut tx = rune::Tx::default();
    let esc = rune::KeyEvent {
        key: rune::Key::Escape,
        mods: rune::Mods::default(),
    };
    assert!(state.handle_key(&esc, &mut tx));
    assert!(!state.confirm_reset_bar);
    assert!(!state.should_close);
    assert!(host.reset_defaults_calls().is_empty());

    state.arm_reset_bar();
    state.navigate_to(SettingsPage::Appearance);
    assert!(!state.confirm_reset_bar);
    state.navigate_to(SettingsPage::Bar);

    state.arm_reset_bar();
    state.cancel_reset_bar();
    assert!(!state.confirm_reset_bar);
    assert!(host.reset_defaults_calls().is_empty());

    state.arm_reset_bar();
    state.confirm_reset_bar_defaults();
    assert!(!state.confirm_reset_bar);
    assert_eq!(host.reset_defaults_calls(), vec![Some("bar".to_owned())]);
    assert!(!state.shell_config.bar.floating);
    assert_eq!(state.shell_config.bar.position, BarPosition::Top);
    assert_eq!(state.shell_config.bar.background, BarBackgroundMode::Opaque);
}
