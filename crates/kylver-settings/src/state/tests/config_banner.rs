// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::Arc;

use crate::host::{ConfigFileKind, ConfigFileStatus, InMemorySettingsHost, KylverSettingsHost};
use crate::state::{SettingsPage, SettingsState};

fn make_page_runtime(
    host: Arc<InMemorySettingsHost>,
    page: SettingsPage,
) -> kylver_shell_core::CpuPanelRuntime<SettingsState> {
    let state = SettingsState::new(host as Arc<dyn KylverSettingsHost>, page);
    kylver_shell_core::CpuPanelRuntime::new(
        crate::APP_ID,
        state,
        crate::view::view,
        (crate::SETTINGS_WIDTH, crate::SETTINGS_HEIGHT),
        1.0,
    )
    .expect("settings page runtime")
}

fn step_and_count(rt: &mut kylver_shell_core::CpuPanelRuntime<SettingsState>) -> u32 {
    let commit = rt
        .step_frame(0.0, kylver_protocol::shm_ring::PanelGlassSpec::default())
        .expect("step frame")
        .expect("frame commit");
    let count = commit.instance_count;
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    count
}

fn assert_banner_changes_frame(page: SettingsPage, kind: ConfigFileKind, file_name: &str) {
    let mut healthy_rt = make_page_runtime(Arc::new(InMemorySettingsHost::new()), page);
    let healthy_count = step_and_count(&mut healthy_rt);

    let host = Arc::new(InMemorySettingsHost::new());
    host.set_config_file_status(
        kind,
        ConfigFileStatus::ParseError {
            path: PathBuf::from(format!("/virtual/config/kylver/{file_name}")),
            message: "unclosed table header".to_owned(),
        },
    );
    let mut error_rt = make_page_runtime(host, page);
    let error_count = step_and_count(&mut error_rt);
    assert_ne!(
        error_count, healthy_count,
        "expected {file_name} recovery banner on {page:?}"
    );
}

#[test]
fn audio_power_lock_and_system_pages_surface_config_recovery_banners() {
    assert_eq!(SettingsPage::Audio.config_files(), &[ConfigFileKind::Shell]);
    assert_eq!(
        SettingsPage::PowerLock.config_files(),
        &[ConfigFileKind::Shell, ConfigFileKind::Keybinds]
    );
    assert_eq!(
        SettingsPage::System.config_files(),
        &[ConfigFileKind::Shell, ConfigFileKind::Keybinds]
    );
    assert_banner_changes_frame(SettingsPage::Audio, ConfigFileKind::Shell, "shell.toml");
    assert_banner_changes_frame(
        SettingsPage::PowerLock,
        ConfigFileKind::Keybinds,
        "keybinds.toml",
    );
    assert_banner_changes_frame(SettingsPage::System, ConfigFileKind::Shell, "shell.toml");
    assert_banner_changes_frame(
        SettingsPage::System,
        ConfigFileKind::Keybinds,
        "keybinds.toml",
    );
}
