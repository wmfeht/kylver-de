// SPDX-License-Identifier: MIT

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::version::Channel;

pub const INSTALL_SOURCE_MARKER_REL_PATH: &str = "share/kylver/install-source.toml";
pub const INSTALLER_STATE_PATH: &str = "/var/lib/kylver-installer/install-source.toml";
pub const SOURCE_COMMIT_REL_PATH: &str = "share/kylver/SOURCE_COMMIT";

const DELETED_SUFFIX: &[u8] = b" (deleted)";
const UNNAMED_MANAGER: &str = "your package manager";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallProvider {
    GithubRelease,
    Omarchy,
    Pacman,
    Copr,
    Rpm,
    Dpkg,
    Nix,
    LocalSource,
    #[default]
    Other,
}

impl InstallProvider {
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "github-release" => Self::GithubRelease,
            "omarchy" => Self::Omarchy,
            "pacman" => Self::Pacman,
            "copr" => Self::Copr,
            "rpm" => Self::Rpm,
            "dpkg" => Self::Dpkg,
            "nix" => Self::Nix,
            "local-source" => Self::LocalSource,
            _ => Self::Other,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GithubRelease => "github-release",
            Self::Omarchy => "omarchy",
            Self::Pacman => "pacman",
            Self::Copr => "copr",
            Self::Rpm => "rpm",
            Self::Dpkg => "dpkg",
            Self::Nix => "nix",
            Self::LocalSource => "local-source",
            Self::Other => "other",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ManagedInstall {
    pub schema: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternate_package: Option<String>,
}

impl ManagedInstall {
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            schema: if self.schema == 0 { 1 } else { self.schema },
            provider: non_empty(self.provider),
            manager: non_empty(self.manager),
            package: non_empty(self.package),
            channel: non_empty(self.channel),
            update_command: non_empty(self.update_command),
            alternate_package: non_empty(self.alternate_package),
        }
    }

    #[must_use]
    pub fn provider_kind(&self) -> InstallProvider {
        self.provider
            .as_deref()
            .map(InstallProvider::parse)
            .unwrap_or(InstallProvider::Other)
    }

    #[must_use]
    pub fn manager_name(&self) -> &str {
        self.manager.as_deref().unwrap_or(UNNAMED_MANAGER)
    }

    #[must_use]
    pub fn tracked_channel(&self) -> Option<Channel> {
        self.channel.as_deref().and_then(Channel::parse)
    }

    #[must_use]
    pub fn ownership_summary(&self) -> String {
        match self.package.as_deref() {
            Some(pkg) => format!("Installed by {} as {pkg}.", self.manager_name()),
            None => format!("Installed by {}.", self.manager_name()),
        }
    }

    #[must_use]
    pub fn update_instruction(&self) -> String {
        if let Some(cmd) = self.update_command.as_deref() {
            return format!("Update Kylver with: {cmd}");
        }
        match self.provider_kind() {
            InstallProvider::GithubRelease => {
                "Update Kylver with: kylverctl update apply".to_owned()
            }
            InstallProvider::Omarchy => "Update Kylver with: omarchy-update".to_owned(),
            InstallProvider::Pacman => "Update Kylver with: sudo pacman -Syu".to_owned(),
            InstallProvider::Copr | InstallProvider::Rpm => {
                let pkg = self.package.as_deref().unwrap_or("kylver-de");
                format!("Update Kylver with: sudo dnf upgrade {pkg}")
            }
            InstallProvider::Dpkg => {
                let pkg = self.package.as_deref().unwrap_or("kylver-de");
                format!("Update Kylver with: sudo apt update && sudo apt upgrade {pkg}")
            }
            InstallProvider::Nix => {
                "Update the kylver-de flake input and rebuild (nix flake update kylver-de)."
                    .to_owned()
            }
            InstallProvider::LocalSource => {
                "Update Kylver from your checkout with: git pull && mise run install-local"
                    .to_owned()
            }
            InstallProvider::Other => format!("Update Kylver through {}.", self.manager_name()),
        }
    }

    #[must_use]
    pub fn alternate_instruction(&self) -> Option<String> {
        let alt = self.alternate_package.as_deref()?;
        Some(format!("Other release channels are published as {alt}."))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallerState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_pkg: Option<String>,
}

impl InstallerState {
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            origin: non_empty(self.origin),
            target: non_empty(self.target),
            channel: non_empty(self.channel),
            installed_tag: non_empty(self.installed_tag),
            installed_pkg: non_empty(self.installed_pkg),
        }
    }

    #[must_use]
    pub fn is_release_pkg(&self) -> bool {
        self.origin.as_deref().unwrap_or("release-pkg") == "release-pkg"
    }

    #[must_use]
    pub fn tracked_channel(&self) -> Option<Channel> {
        self.channel.as_deref().and_then(Channel::parse)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum InstallSource {
    DevCheckout,
    InstallScript {
        #[serde(default)]
        state: InstallerState,
    },
    Managed {
        marker: ManagedInstall,
    },
    Omarchy {
        package: String,
    },
    PacmanRepo {
        package: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
    },
    LocalPacman {
        package: String,
    },
    Rpm {
        package: String,
    },
    Dpkg {
        package: String,
    },
    Nix,
    LocalSource,
    #[default]
    Unmanaged,
}

impl InstallSource {
    #[must_use]
    pub fn display_name(&self) -> String {
        match self {
            Self::DevCheckout => "Development checkout".to_owned(),
            Self::InstallScript { state } => match state.origin.as_deref() {
                Some("from-source") => "install.sh (from source)".to_owned(),
                Some("local-pkg") => "install.sh (local package)".to_owned(),
                _ => "install.sh (GitHub Release)".to_owned(),
            },
            Self::Managed { marker } => match marker.package.as_deref() {
                Some(pkg) => format!("{} ({pkg})", marker.manager_name()),
                None => marker.manager_name().to_owned(),
            },
            Self::Omarchy { package } => format!("Omarchy ({package})"),
            Self::PacmanRepo { package, repo } => match repo.as_deref() {
                Some(name) => format!("pacman [{name}] ({package})"),
                None => format!("pacman ({package})"),
            },
            Self::LocalPacman { package } => format!("pacman local package ({package})"),
            Self::Rpm { package } => format!("dnf / rpm ({package})"),
            Self::Dpkg { package } => format!("apt / dpkg ({package})"),
            Self::Nix => "Nix flake".to_owned(),
            Self::LocalSource => "Local user install (xtask)".to_owned(),
            Self::Unmanaged => "Unmanaged installation".to_owned(),
        }
    }

    #[must_use]
    pub fn ownership_summary(&self) -> String {
        match self {
            Self::DevCheckout => "Running from a Cargo development build directory.".to_owned(),
            Self::InstallScript { state } => match state.origin.as_deref() {
                Some("from-source") => {
                    "Installed via install.sh from a local source build.".to_owned()
                }
                Some("local-pkg") => "Installed via install.sh from a local package.".to_owned(),
                _ => "Installed via install.sh from signed GitHub Releases.".to_owned(),
            },
            Self::Managed { marker } => marker.ownership_summary(),
            Self::Omarchy { package } => format!("Installed by Omarchy as {package}."),
            Self::PacmanRepo { package, .. } => format!("Installed by pacman as {package}."),
            Self::LocalPacman { package } => {
                format!("Installed as local pacman package {package}.")
            }
            Self::Rpm { package } => format!("Installed by RPM as {package}."),
            Self::Dpkg { package } => format!("Installed by dpkg as {package}."),
            Self::Nix => "Installed from the Nix store.".to_owned(),
            Self::LocalSource => "Installed into ~/.local via xtask.".to_owned(),
            Self::Unmanaged => "Installed outside a recognized package manager.".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateProbeKind {
    GithubReleases,
    NixStable,
    PacmanSync { package: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpgradeCommandSpec {
    Argv(Vec<String>),
    TwoStep {
        first: Vec<String>,
        second: Vec<String>,
    },
}

#[must_use]
pub fn is_valid_package_name(raw: &str) -> bool {
    let mut bytes = raw.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && raw.len() <= 128
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'_' | b'-'))
}

fn parse_safe_custom_argv(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    if trimmed.bytes().any(|b| {
        b < 0x20
            || b == 0x7f
            || matches!(
                b,
                b';' | b'&'
                    | b'|'
                    | b'$'
                    | b'`'
                    | b'<'
                    | b'>'
                    | b'('
                    | b')'
                    | b'{'
                    | b'}'
                    | b'\\'
                    | b'\''
                    | b'"'
                    | b'*'
                    | b'?'
                    | b'['
                    | b']'
                    | b'!'
                    | b'#'
                    | b'~'
            )
    }) {
        return None;
    }
    let parts: Vec<String> = trimmed.split_whitespace().map(str::to_owned).collect();
    (!parts.is_empty()).then_some(parts)
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_owned()).collect()
}

impl InstallSource {
    #[must_use]
    pub fn upgrade_command_spec(&self) -> Option<UpgradeCommandSpec> {
        match self {
            Self::DevCheckout | Self::LocalSource => Some(UpgradeCommandSpec::TwoStep {
                first: s(&["git", "pull"]),
                second: s(&["mise", "run", "install-local"]),
            }),
            Self::InstallScript { state } if state.is_release_pkg() => {
                Some(UpgradeCommandSpec::Argv(s(&[
                    "kylverctl",
                    "update",
                    "apply",
                ])))
            }
            Self::InstallScript { state } if state.origin.as_deref() == Some("from-source") => {
                Some(UpgradeCommandSpec::Argv(s(&[
                    "install.sh",
                    "--from-source",
                ])))
            }
            Self::InstallScript { .. } => None,
            Self::Managed { marker } => {
                if let Some(cmd) = marker.update_command.as_deref() {
                    return parse_safe_custom_argv(cmd).map(UpgradeCommandSpec::Argv);
                }
                match marker.provider_kind() {
                    InstallProvider::GithubRelease => Some(UpgradeCommandSpec::Argv(s(&[
                        "kylverctl",
                        "update",
                        "apply",
                    ]))),
                    InstallProvider::Omarchy => {
                        Some(UpgradeCommandSpec::Argv(s(&["omarchy-update"])))
                    }
                    InstallProvider::Pacman => {
                        Some(UpgradeCommandSpec::Argv(s(&["sudo", "pacman", "-Syu"])))
                    }
                    InstallProvider::Copr | InstallProvider::Rpm => {
                        let pkg = marker.package.as_deref().unwrap_or("kylver-de");
                        is_valid_package_name(pkg)
                            .then(|| UpgradeCommandSpec::Argv(s(&["sudo", "dnf", "upgrade", pkg])))
                    }
                    InstallProvider::Dpkg => {
                        let pkg = marker.package.as_deref().unwrap_or("kylver-de");
                        is_valid_package_name(pkg).then(|| UpgradeCommandSpec::TwoStep {
                            first: s(&["sudo", "apt", "update"]),
                            second: s(&["sudo", "apt", "upgrade", pkg]),
                        })
                    }
                    InstallProvider::Nix => Some(UpgradeCommandSpec::Argv(s(&[
                        "nix",
                        "flake",
                        "update",
                        "kylver-de",
                    ]))),
                    InstallProvider::LocalSource => Some(UpgradeCommandSpec::TwoStep {
                        first: s(&["git", "pull"]),
                        second: s(&["mise", "run", "install-local"]),
                    }),
                    InstallProvider::Other => None,
                }
            }
            Self::Omarchy { .. } => Some(UpgradeCommandSpec::Argv(s(&["omarchy-update"]))),
            Self::PacmanRepo { .. } => {
                Some(UpgradeCommandSpec::Argv(s(&["sudo", "pacman", "-Syu"])))
            }
            Self::LocalPacman { .. } | Self::Unmanaged => None,
            Self::Rpm { package } => is_valid_package_name(package)
                .then(|| UpgradeCommandSpec::Argv(s(&["sudo", "dnf", "upgrade", package]))),
            Self::Dpkg { package } => {
                is_valid_package_name(package).then(|| UpgradeCommandSpec::TwoStep {
                    first: s(&["sudo", "apt", "update"]),
                    second: s(&["sudo", "apt", "upgrade", package]),
                })
            }
            Self::Nix => Some(UpgradeCommandSpec::Argv(s(&[
                "nix",
                "flake",
                "update",
                "kylver-de",
            ]))),
        }
    }

    #[must_use]
    pub fn update_command(&self) -> Option<String> {
        match self {
            Self::DevCheckout | Self::LocalSource => {
                Some("git pull && mise run install-local".to_owned())
            }
            Self::InstallScript { state } if state.is_release_pkg() => {
                Some("kylverctl update apply".to_owned())
            }
            Self::InstallScript { state } if state.origin.as_deref() == Some("from-source") => {
                Some("install.sh --from-source".to_owned())
            }
            Self::InstallScript { .. } => None,
            Self::Managed { marker } => {
                if let Some(cmd) = marker.update_command.as_deref() {
                    return Some(cmd.to_owned());
                }
                match marker.provider_kind() {
                    InstallProvider::GithubRelease => Some("kylverctl update apply".to_owned()),
                    InstallProvider::Omarchy => Some("omarchy-update".to_owned()),
                    InstallProvider::Pacman => Some("sudo pacman -Syu".to_owned()),
                    InstallProvider::Copr | InstallProvider::Rpm => {
                        let pkg = marker.package.as_deref().unwrap_or("kylver-de");
                        is_valid_package_name(pkg).then(|| format!("sudo dnf upgrade {pkg}"))
                    }
                    InstallProvider::Dpkg => {
                        let pkg = marker.package.as_deref().unwrap_or("kylver-de");
                        is_valid_package_name(pkg)
                            .then(|| format!("sudo apt update && sudo apt upgrade {pkg}"))
                    }
                    InstallProvider::Nix => Some("nix flake update kylver-de".to_owned()),
                    InstallProvider::LocalSource => {
                        Some("git pull && mise run install-local".to_owned())
                    }
                    InstallProvider::Other => None,
                }
            }
            Self::Omarchy { .. } => Some("omarchy-update".to_owned()),
            Self::PacmanRepo { .. } => Some("sudo pacman -Syu".to_owned()),
            Self::LocalPacman { .. } => None,
            Self::Rpm { package } => {
                is_valid_package_name(package).then(|| format!("sudo dnf upgrade {package}"))
            }
            Self::Dpkg { package } => is_valid_package_name(package)
                .then(|| format!("sudo apt update && sudo apt upgrade {package}")),
            Self::Nix => Some("nix flake update kylver-de".to_owned()),
            Self::Unmanaged => None,
        }
    }

    #[must_use]
    pub fn update_instruction(&self) -> String {
        match self {
            Self::Managed { marker } => marker.update_instruction(),
            Self::Nix => {
                "Update the kylver-de flake input and rebuild (nix flake update kylver-de)."
                    .to_owned()
            }
            Self::InstallScript { state } if state.origin.as_deref() == Some("local-pkg") => {
                "Install a newer local package archive with `install.sh --pkg <path>`.".to_owned()
            }
            Self::LocalPacman { .. } | Self::Unmanaged => {
                "Download the latest release from GitHub Releases or update via your package manager."
                    .to_owned()
            }
            other => match other.update_command() {
                Some(cmd) => format!("Update Kylver with: {cmd}"),
                None => "Update Kylver through your package manager.".to_owned(),
            },
        }
    }

    #[must_use]
    pub fn pinned_channel(&self) -> Option<Channel> {
        match self {
            Self::Managed { marker } => marker.tracked_channel(),
            Self::Nix => Some(Channel::Stable),
            _ => None,
        }
    }

    #[must_use]
    pub fn allows_channel_selection(&self) -> bool {
        self.pinned_channel().is_none()
            && matches!(
                self,
                Self::InstallScript { .. }
                    | Self::LocalSource
                    | Self::DevCheckout
                    | Self::LocalPacman { .. }
                    | Self::Unmanaged
            )
    }

    #[must_use]
    pub const fn suppresses_auto_checks(&self) -> bool {
        matches!(self, Self::DevCheckout)
    }

    #[must_use]
    pub fn supports_script_upgrade(&self) -> bool {
        match self {
            Self::InstallScript { state } => state.is_release_pkg(),
            Self::Managed { marker } => marker.provider_kind() == InstallProvider::GithubRelease,
            _ => false,
        }
    }

    #[must_use]
    pub fn probe_kind(&self) -> UpdateProbeKind {
        match self {
            Self::Nix => UpdateProbeKind::NixStable,
            Self::PacmanRepo { package, .. } | Self::Omarchy { package } => {
                let pkg = if is_valid_package_name(package) {
                    package.as_str()
                } else {
                    "kylver-de"
                };
                UpdateProbeKind::PacmanSync {
                    package: pkg.to_owned(),
                }
            }
            Self::Managed { marker } => match marker.provider_kind() {
                InstallProvider::Nix => UpdateProbeKind::NixStable,
                InstallProvider::Pacman | InstallProvider::Omarchy => {
                    let pkg = marker
                        .package
                        .as_deref()
                        .filter(|p| is_valid_package_name(p))
                        .unwrap_or("kylver-de");
                    UpdateProbeKind::PacmanSync {
                        package: pkg.to_owned(),
                    }
                }
                _ => UpdateProbeKind::GithubReleases,
            },
            _ => UpdateProbeKind::GithubReleases,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutableInfo {
    pub path: PathBuf,
    pub replaced_on_disk: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectionReport {
    pub executable: Option<ExecutableInfo>,
    pub source: InstallSource,
}

pub fn installed_executable() -> io::Result<ExecutableInfo> {
    std::env::current_exe().map(|path| resolve_replaced_executable(&path))
}

#[must_use]
pub fn resolve_replaced_executable(executable: &Path) -> ExecutableInfo {
    if !executable.exists()
        && let Some(stripped) = executable
            .as_os_str()
            .as_bytes()
            .strip_suffix(DELETED_SUFFIX)
    {
        let original = Path::new(OsStr::from_bytes(stripped));
        if original.is_file() {
            return ExecutableInfo {
                path: original.to_path_buf(),
                replaced_on_disk: true,
            };
        }
    }
    ExecutableInfo {
        path: executable.to_path_buf(),
        replaced_on_disk: false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PacmanOwnership {
    pub package: String,
    pub is_foreign: bool,
    pub repo: Option<String>,
}

pub trait PackageDbProbe {
    fn pacman_owner(&self, executable: &Path) -> Option<PacmanOwnership>;
    fn rpm_owner(&self, executable: &Path) -> Option<String>;
    fn dpkg_owner(&self, executable: &Path) -> Option<String>;
    fn os_release(&self) -> Option<String>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StdPackageDbProbe;

impl PackageDbProbe for StdPackageDbProbe {
    fn pacman_owner(&self, executable: &Path) -> Option<PacmanOwnership> {
        let output = Command::new("/usr/bin/pacman")
            .args(["--query", "--owns", "--quiet", "--"])
            .arg(executable)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let package = first_non_empty_line(&output.stdout)?;
        let is_foreign = Command::new("/usr/bin/pacman")
            .args(["--query", "--foreign", "--quiet", "--", &package])
            .output()
            .is_ok_and(|out| out.status.success());
        let repo = if is_foreign {
            None
        } else {
            query_pacman_sync_repo(&package)
        };
        Some(PacmanOwnership {
            package,
            is_foreign,
            repo,
        })
    }

    fn rpm_owner(&self, executable: &Path) -> Option<String> {
        let output = Command::new("/usr/bin/rpm")
            .args(["-qf", "--queryformat", "%{NAME}\n", "--"])
            .arg(executable)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        first_non_empty_line(&output.stdout)
    }

    fn dpkg_owner(&self, executable: &Path) -> Option<String> {
        let output = Command::new("/usr/bin/dpkg-query")
            .args(["-S", "--"])
            .arg(executable)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let line = first_non_empty_line(&output.stdout)?;
        let (pkg, _) = line.split_once(':')?;
        let trimmed = pkg.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    fn os_release(&self) -> Option<String> {
        fs::read_to_string("/etc/os-release")
            .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
            .ok()
    }
}

#[must_use]
pub fn detect_install_source() -> DetectionReport {
    let executable = installed_executable().ok();
    let home_dir = std::env::var_os("HOME").map(PathBuf::from);
    let source = match executable.as_ref() {
        Some(info) => detect_install_source_with(
            &info.path,
            Path::new(INSTALLER_STATE_PATH),
            home_dir.as_deref(),
            &StdPackageDbProbe,
        ),
        None => InstallSource::Unmanaged,
    };
    DetectionReport { executable, source }
}

#[must_use]
pub fn detect_install_source_with(
    executable: &Path,
    installer_state_path: &Path,
    home_dir: Option<&Path>,
    probe: &dyn PackageDbProbe,
) -> InstallSource {
    if is_cargo_dev_checkout(executable) {
        return InstallSource::DevCheckout;
    }

    if let Some(marker_path) = marker_path_for_executable(executable)
        && marker_path.is_file()
    {
        return load_marker(&marker_path, executable, installer_state_path, probe);
    }

    let installer_state = read_installer_state(installer_state_path);
    if let Some(pacman) = probe.pacman_owner(executable) {
        return classify_pacman_owner(pacman, installer_state, probe.os_release().as_deref());
    }

    if let Some(package) = probe.rpm_owner(executable) {
        return InstallSource::Rpm { package };
    }

    if let Some(package) = probe.dpkg_owner(executable) {
        return InstallSource::Dpkg { package };
    }

    if executable.starts_with("/nix/store") {
        return InstallSource::Nix;
    }

    if is_user_local_install(executable, home_dir) {
        return InstallSource::LocalSource;
    }

    InstallSource::Unmanaged
}

#[must_use]
pub fn marker_path_for_executable(executable: &Path) -> Option<PathBuf> {
    Some(
        executable
            .parent()?
            .parent()?
            .join(INSTALL_SOURCE_MARKER_REL_PATH),
    )
}

#[must_use]
pub fn source_commit_path_for_executable(executable: &Path) -> Option<PathBuf> {
    Some(executable.parent()?.parent()?.join(SOURCE_COMMIT_REL_PATH))
}

#[must_use]
pub fn os_release_has_id(contents: &str, expected: &str) -> bool {
    contents.lines().any(|line| {
        line.trim()
            .strip_prefix("ID=")
            .map(|val| val.trim().trim_matches(['"', '\'']))
            == Some(expected)
    })
}

fn load_marker(
    marker_path: &Path,
    executable: &Path,
    installer_state_path: &Path,
    probe: &dyn PackageDbProbe,
) -> InstallSource {
    let Ok(contents) = fs::read_to_string(marker_path) else {
        return InstallSource::Managed {
            marker: ManagedInstall::default(),
        };
    };
    let Ok(parsed) = toml::from_str::<ManagedInstall>(&contents) else {
        return InstallSource::Managed {
            marker: ManagedInstall::default(),
        };
    };
    let marker = parsed.normalized();
    let has_overrides = marker.update_command.is_some()
        || marker.channel.is_some()
        || marker.alternate_package.is_some();
    match marker.provider_kind() {
        InstallProvider::GithubRelease => {
            let installer_state = read_installer_state(installer_state_path);
            if installer_state.is_none()
                && let Some(pacman) = probe.pacman_owner(executable)
                && !pacman.is_foreign
            {
                return classify_pacman_owner(pacman, None, probe.os_release().as_deref());
            }
            let state = installer_state.unwrap_or_else(|| InstallerState {
                origin: Some("release-pkg".to_owned()),
                channel: marker.channel.clone(),
                ..InstallerState::default()
            });
            InstallSource::InstallScript { state }
        }
        InstallProvider::Nix if !has_overrides => InstallSource::Nix,
        InstallProvider::LocalSource if !has_overrides => InstallSource::LocalSource,
        InstallProvider::Omarchy if !has_overrides => InstallSource::Omarchy {
            package: marker.package.unwrap_or_else(|| "kylver-de".to_owned()),
        },
        _ => InstallSource::Managed { marker },
    }
}

fn read_installer_state(path: &Path) -> Option<InstallerState> {
    let contents = fs::read_to_string(path).ok()?;
    let parsed = toml::from_str::<InstallerState>(&contents).ok()?;
    Some(parsed.normalized())
}

fn classify_pacman_owner(
    pacman: PacmanOwnership,
    installer_state: Option<InstallerState>,
    os_release: Option<&str>,
) -> InstallSource {
    if pacman.is_foreign {
        if let Some(state) = installer_state {
            return InstallSource::InstallScript { state };
        }
        return InstallSource::LocalPacman {
            package: pacman.package,
        };
    }

    if pacman.repo.as_deref() == Some("omarchy")
        || os_release.is_some_and(|text| os_release_has_id(text, "omarchy"))
    {
        return InstallSource::Omarchy {
            package: pacman.package,
        };
    }

    InstallSource::PacmanRepo {
        package: pacman.package,
        repo: pacman.repo,
    }
}

fn is_cargo_dev_checkout(executable: &Path) -> bool {
    let Some(profile_dir) = executable.parent() else {
        return false;
    };
    let profile_name = profile_dir.file_name().and_then(OsStr::to_str);
    if !matches!(profile_name, Some("debug" | "release" | "release-fast")) {
        return false;
    }
    let Some(target_dir) = profile_dir.parent() else {
        return false;
    };
    if target_dir.file_name().and_then(OsStr::to_str) != Some("target") {
        return false;
    }
    target_dir
        .parent()
        .is_some_and(|repo| repo.join("Cargo.toml").is_file())
}

fn is_user_local_install(executable: &Path, home_dir: Option<&Path>) -> bool {
    let Some(home) = home_dir else {
        return false;
    };
    let local_bin = home.join(".local/bin");
    executable.starts_with(&local_bin)
}

fn query_pacman_sync_repo(package: &str) -> Option<String> {
    let output = Command::new("/usr/bin/pacman")
        .env("LC_ALL", "C")
        .args(["--sync", "--info", "--", package])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    for line in stdout.lines() {
        if let Some((key, value)) = line.split_once(':')
            && key.trim() == "Repository"
        {
            let repo = value.trim();
            if !repo.is_empty() {
                return Some(repo.to_owned());
            }
        }
    }
    None
}

fn first_non_empty_line(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|raw| raw.trim().to_owned())
        .filter(|trimmed| !trimmed.is_empty())
}
