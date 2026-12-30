// SPDX-License-Identifier: MIT

pub mod build_info;
pub mod install_source;
pub mod state;
pub mod version;

#[cfg(test)]
mod tests;

pub use build_info::{
    BuildInfo, build_commit, build_kind, installed_version, release_tag, updater_enabled,
};
pub use install_source::{
    DetectionReport, ExecutableInfo, INSTALL_SOURCE_MARKER_REL_PATH, INSTALLER_STATE_PATH,
    InstallProvider, InstallSource, InstallerState, ManagedInstall, PackageDbProbe,
    PacmanOwnership, SOURCE_COMMIT_REL_PATH, StdPackageDbProbe, UpdateProbeKind,
    UpgradeCommandSpec, detect_install_source, detect_install_source_with, installed_executable,
    is_valid_package_name, marker_path_for_executable, os_release_has_id,
    resolve_replaced_executable, source_commit_path_for_executable,
};
pub use state::{
    AvailableReleaseInfo, CachedRelease, CachedReleaseNotes, RELEASE_NOTES_CACHE_FILENAME,
    UPDATE_CHECK_CACHE_FILENAME, UPDATE_STATE_FILENAME, UpdateCheckCache, UpdateCheckStatus,
    UpdateNetworkError, UpdateSnapshot, UpdateState, UpdatesConfig,
    parse_shell_updates_config_toml, parse_update_check_cache_toml, parse_update_state_toml,
    render_update_state_toml,
};
pub use version::{
    BuildKind, Channel, ReleaseSummary, Version, best_update, installable_releases, is_eligible,
    rollback_target, select_candidate,
};
