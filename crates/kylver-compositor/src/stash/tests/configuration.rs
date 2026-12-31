// SPDX-License-Identifier: MIT

use std::fs;

use kylver_core::{
    DEFAULT_OVERVIEW_CELL_SIZE, MAX_GHOST_CARDS_HARD_CAP, MAX_OVERVIEW_CELL_SIZE,
    MIN_OVERVIEW_CELL_SIZE,
};

use kylver_tokens::SystemBellMode;

use crate::stash::{
    OverviewConfig, StashConfig, SystemBellConfig, TerminalConfig, WorkspaceConfig,
};

#[test]
fn overview_config_toml_loads_layered_and_clamps_bounds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_shell = dir.path().join("sys-shell.toml");
    let user_shell = dir.path().join("user-shell.toml");
    fs::write(
        &sys_shell,
        r#"
            [overview]
            cell_size = 310.0
            max_ghost_cards = 6
            "#,
    )
    .expect("write sys shell.toml");
    fs::write(
        &user_shell,
        r#"
            [overview]
            max_ghost_cards = 2
            "#,
    )
    .expect("write user shell.toml");

    let layered = OverviewConfig::load_layered(&[sys_shell, user_shell]);
    assert!((layered.cell_size - 310.0).abs() < 1e-4);
    assert_eq!(layered.max_ghost_cards, 2);

    // Out-of-range values clamp strictly to 160..=400 and 0..=8.
    let low = OverviewConfig::from_toml_str("[overview]\ncell_size = 20.0\nmax_ghost_cards = 0\n")
        .expect("parse low");
    assert!((low.cell_size - MIN_OVERVIEW_CELL_SIZE).abs() < 1e-4);
    assert_eq!(low.max_ghost_cards, 0);

    let high =
        OverviewConfig::from_toml_str("[overview]\ncell_size = 999.0\nmax_ghost_cards = 99\n")
            .expect("parse high");
    assert!((high.cell_size - MAX_OVERVIEW_CELL_SIZE).abs() < 1e-4);
    assert_eq!(high.max_ghost_cards, MAX_GHOST_CARDS_HARD_CAP);

    let nan_sanitized = OverviewConfig {
        cell_size: f32::NAN,
        max_ghost_cards: 12,
        show_top_chrome: true,
    }
    .sanitized();
    assert!((nan_sanitized.cell_size - DEFAULT_OVERVIEW_CELL_SIZE).abs() < 1e-4);
    assert_eq!(nan_sanitized.max_ghost_cards, MAX_GHOST_CARDS_HARD_CAP);
}

#[test]
fn config_toml_parses_defaults_layered_shell_toml_and_glob_patterns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sys_shell = dir.path().join("sys-shell.toml");
    let user_shell = dir.path().join("user-shell.toml");
    fs::write(
        &sys_shell,
        r#"
            [stash]
            enable_freeze = true
            freeze_grace_ms = 350
            never_suspend = ["obs"]
            "#,
    )
    .expect("write sys shell.toml");
    fs::write(
        &user_shell,
        r#"
            [stash]
            enable_freeze = false
            never_suspend = ["obs", "*.zoom.*"]
            never_freeze = ["foot", "custom-*"]
            "#,
    )
    .expect("write user shell.toml");

    let cfg = StashConfig::load_layered(&[sys_shell, user_shell]);
    assert!(!cfg.enable_freeze);
    assert_eq!(cfg.freeze_grace_ms, 350);
    assert_suspend_patterns(&cfg);
    assert_freeze_patterns(&cfg);

    let default_cfg = StashConfig::default();
    assert!(default_cfg.enable_freeze);
    assert_eq!(default_cfg.freeze_grace_ms, 250);
    assert_default_terminals(&default_cfg);
}

fn assert_suspend_patterns(cfg: &StashConfig) {
    assert!(cfg.is_never_suspend("OBS"));
    assert!(cfg.is_never_suspend("us.zoom.Zoom"));
    assert!(!cfg.is_never_suspend("firefox"));
}

fn assert_freeze_patterns(cfg: &StashConfig) {
    assert!(cfg.is_never_freeze("foot"));
    assert!(cfg.is_never_freeze("custom-terminal"));
    assert!(!cfg.is_never_freeze("firefox"));
}

fn assert_default_terminals(default_cfg: &StashConfig) {
    assert!(default_cfg.is_never_freeze("foot"));
    assert!(default_cfg.is_never_freeze("com.mitchellh.ghostty"));
    assert!(default_cfg.is_never_freeze("alacritty"));
    assert!(default_cfg.is_never_freeze("st"));
}

#[test]
fn workspace_config_toml_defaults_clamping_and_layered_merge() {
    assert_eq!(WorkspaceConfig::default().workspace_count, 5);
    assert_eq!(
        WorkspaceConfig::from_toml_str("")
            .expect("empty toml")
            .workspace_count,
        5
    );
    assert_workspace_clamps();
    assert_eq!(
        WorkspaceConfig::from_toml_str("workspace_count = 8\n[bar]\nfloating = true\n")
            .expect("full shell.toml")
            .workspace_count,
        8
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let sys = dir.path().join("sys-shell.toml");
    let user = dir.path().join("user-shell.toml");
    fs::write(&sys, "workspace_count = 4\n").expect("write sys");
    fs::write(&user, "workspace_count = 9\n").expect("write user");
    assert_eq!(
        WorkspaceConfig::load_layered(&[sys.clone(), user.clone()]).workspace_count,
        9
    );

    fs::write(&user, "workspace_count = \"bad\"\n").expect("write invalid user");
    assert_eq!(
        WorkspaceConfig::load_layered(&[sys, user]).workspace_count,
        4,
        "malformed user layer must preserve valid earlier layer"
    );
}

fn assert_workspace_clamps() {
    assert_eq!(
        WorkspaceConfig::from_toml_str("workspace_count = 0\n")
            .expect("low clamp")
            .workspace_count,
        1
    );
    assert_eq!(
        WorkspaceConfig::from_toml_str("workspace_count = 42\n")
            .expect("high clamp")
            .workspace_count,
        10
    );
}

#[test]
fn system_bell_config_loads_layered_and_skips_invalid_values() {
    assert_eq!(
        SystemBellConfig::default().system_bell_mode,
        SystemBellMode::Sound
    );
    assert_eq!(
        SystemBellConfig::from_toml_str("")
            .expect("empty")
            .system_bell_mode,
        SystemBellMode::Sound
    );

    for (raw, expected) in [
        ("sound", SystemBellMode::Sound),
        ("visual", SystemBellMode::Visual),
        ("both", SystemBellMode::Both),
        ("off", SystemBellMode::Off),
    ] {
        let toml = format!("[audio]\nsystem_bell_mode = \"{raw}\"\n");
        assert_eq!(
            SystemBellConfig::from_toml_str(&toml)
                .expect(raw)
                .system_bell_mode,
            expected
        );
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let sys = dir.path().join("sys.toml");
    let user = dir.path().join("user.toml");
    fs::write(&sys, "[audio]\nsystem_bell_mode = \"visual\"\n").expect("write sys");
    fs::write(&user, "[audio]\nsystem_bell_mode = \"off\"\n").expect("write user");
    assert_eq!(
        SystemBellConfig::load_layered(&[sys.clone(), user.clone()]).system_bell_mode,
        SystemBellMode::Off
    );

    fs::write(&user, "[audio]\nsystem_bell_mode = \"invalid\"\n").expect("write invalid user");
    assert_eq!(
        SystemBellConfig::load_layered(&[sys, user]).system_bell_mode,
        SystemBellMode::Visual
    );
}

#[test]
fn terminal_config_loads_layered_and_normalizes() {
    assert_eq!(TerminalConfig::default().terminal, None);
    assert_eq!(
        TerminalConfig::from_toml_str("").expect("empty").terminal,
        None
    );
    assert_eq!(
        TerminalConfig::from_toml_str("[general]\nterminal = \"  ghostty -e  \"\n")
            .expect("trimmed")
            .terminal
            .as_deref(),
        Some("ghostty -e")
    );
    assert_eq!(
        TerminalConfig::from_toml_str("[general]\nterminal = \"   \"\n")
            .expect("blank")
            .terminal,
        None
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let sys = dir.path().join("sys.toml");
    let user = dir.path().join("user.toml");
    fs::write(&sys, "[general]\nterminal = \"foot\"\n").expect("write sys");
    fs::write(&user, "[general]\nterminal = \"ghostty\"\n").expect("write user");
    assert_eq!(
        TerminalConfig::load_layered(&[sys.clone(), user.clone()])
            .terminal
            .as_deref(),
        Some("ghostty")
    );

    // Blank user override clears system default back to auto-detection.
    fs::write(&user, "[general]\nterminal = \"\"\n").expect("write blank user");
    assert_eq!(TerminalConfig::load_layered(&[sys, user]).terminal, None);
}
