// SPDX-License-Identifier: MIT

pub mod arch;
pub mod components;
mod dry_run;
pub mod fs_ops;
pub mod render;
pub mod runner;
pub mod verify;

pub use crate::arch::{
    ARCH_DEPENDS, ARCH_INSTALL_SCRIPTLET, ARCH_MAKEDEPENDS, ARCH_OPTDEPENDS, ARCH_PROVIDES,
    ArchPackageSpec, ArchSourceMode, ArchToolRunner, PkgArchArgs, ProcessArchToolRunner, Sha256,
    derive_arch_pkgver, read_workspace_version, run_pkg_arch, run_pkg_arch_with_runner,
    sha256_bytes, sha256_file, validate_arch_pkgver, validate_arch_repo_name,
};
pub use crate::components::{
    ASSET_RELOAD_COMMANDS, BuildProfile, Component, ComponentSpec, StatusPaths,
    normalize_components, packages_for_components, render_status,
};
pub use crate::verify::{
    ARCH_PAM_BACKUP_PATH, ARCH_PKGNAME, REQUIRED_ARCH_DEPENDS, VerifyArchPkgArgs,
    VerifyStagingArgs, run_verify_arch_pkg, run_verify_staging,
};

use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use kylver_tokens::{
    NO_SHELL_ENV_VAR, ShellDisableReason, resolve_shell_enabled, shell_process_config_paths_for,
};

use crate::fs_ops::{
    MANAGED_MARKER, MODE_DATA_FILE, ManagedRemoveOutcome, ManagedWriteOutcome,
    atomic_install_binary, atomic_sync_dir, atomic_write_file, install_managed_file, join_destdir,
    path_exists_or_symlink, remove_file_if_present, remove_managed_file,
};
use crate::render::{
    UnitRenderParams, render_dbus_service, render_managed_config_file, render_settings_desktop,
    render_systemd_unit, render_wayland_session_desktop,
};
use crate::runner::{
    BuildRunner, CargoBuildRunner, CommandOutcome, ControlRunner, ProcessControlRunner,
    ProcessSystemctlRunner, RECORDER_REQUIRE_LIBAV_ENV, SystemctlRunner,
    resolve_recorder_require_libav,
};

pub const BINARIES: &[&str] = &[
    "kylver",
    "kylver-broker",
    "kylver-plugin-preview",
    "kylver-portal",
    "kylver-recorder",
    "kylver-shell",
    "kylver-dock",
    "kylver-settings",
    "kylverctl",
];

pub const BUNDLED_ASSET_DIRS: &[(&str, &str)] = &[
    ("extensions", "extensions"),
    ("layouts", "layouts"),
    ("decorations", "decorations"),
    ("workflows", "workflows"),
    ("sync", "sync"),
    ("search_providers", "search_providers"),
    ("rules", "rules"),
    ("types", "types"),
    ("data/themes", "themes"),
    ("data/wallpapers", "wallpapers"),
    ("data/emojis", "emojis"),
];

const LICENSE_DOCS: [&str; 2] = ["LICENSE", "THIRD_PARTY_LICENSES.md"];
const LICENSE_TEXTS: &str = "data/licenses";
const PACKAGE_LICENSE_DIR: &str = "share/licenses/kylver-de";

pub const NVIDIA_PROFILE_SRC: &str = "data/nvidia/50-kylver.json";
pub const NVIDIA_PROFILE_DEST: &str =
    "share/nvidia/nvidia-application-profiles-rc.d/50-kylver.json";

pub const SYSTEMD_PRESET_SRC: &str = "systemd/90-kylver.preset";
pub const SYSTEMD_PRESET_DEST: &str = "lib/systemd/user-preset/90-kylver.preset";

pub const SYSTEMD_UNITS: &[(&str, &str, bool)] = &[
    (
        "systemd/kylver-session.target",
        "kylver-session.target",
        false,
    ),
    ("systemd/kylver.service", "kylver.service", true),
    ("systemd/kylver-shell.service", "kylver-shell.service", true),
    (
        "systemd/kylver-broker.service",
        "kylver-broker.service",
        false,
    ),
    (
        "systemd/xdg-desktop-portal-kylver.service",
        "xdg-desktop-portal-kylver.service",
        true,
    ),
];

pub const DBUS_TEMPLATES: &[(&str, &str)] = &[
    (
        "data/dbus/org.kylver.Notifications.service.in",
        "org.kylver.Notifications.service",
    ),
    (
        "data/dbus/org.kylver.Compositor.service.in",
        "org.kylver.Compositor.service",
    ),
    (
        "data/org.freedesktop.impl.portal.desktop.kylver.service",
        "org.freedesktop.impl.portal.desktop.kylver.service",
    ),
];

#[derive(Debug, Parser)]
#[command(
    name = "xtask",
    about = "Native Rust installer, uninstaller, and packaging tool for kylver-de"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    Install(InstallArgs),
    Uninstall(UninstallArgs),
    VerifyStaging(VerifyStagingArgs),
    VerifyArchPkg(VerifyArchPkgArgs),
    PkgArch(PkgArchArgs),
}

#[derive(Debug, Clone, Default, Args)]
pub struct InstallArgs {
    #[arg(long, conflicts_with_all = ["destdir", "prefix"])]
    pub local: bool,

    #[arg(long, value_name = "DIR", conflicts_with_all = ["local", "bin_dir", "enable_systemd"])]
    pub destdir: Option<PathBuf>,

    #[arg(long, value_name = "PATH", requires = "destdir")]
    pub prefix: Option<PathBuf>,

    #[arg(long)]
    pub dry_run: bool,

    #[arg(long)]
    pub skip_build: bool,

    #[arg(long, value_name = "DIR")]
    pub bin_dir: Option<PathBuf>,

    #[arg(long)]
    pub enable_systemd: bool,

    #[arg(long, value_name = "DIR")]
    pub source_bin_dir: Option<PathBuf>,

    #[arg(long, value_name = "DIR")]
    pub repo_root: Option<PathBuf>,

    #[arg(
        long,
        value_enum,
        value_delimiter = ',',
        requires = "local",
        conflicts_with = "status"
    )]
    pub only: Vec<Component>,

    #[arg(long, value_enum, conflicts_with_all = ["debug", "release"])]
    pub profile: Option<BuildProfile>,

    #[arg(long, conflicts_with_all = ["profile", "release"])]
    pub debug: bool,

    #[arg(long, conflicts_with_all = ["profile", "debug"])]
    pub release: bool,

    #[arg(long, requires = "local", conflicts_with_all = ["destdir", "prefix", "dry_run", "skip_build", "only", "enable_systemd"])]
    pub status: bool,
}

#[derive(Debug, Clone, Default, Args)]
pub struct UninstallArgs {
    #[arg(long)]
    pub local: bool,

    #[arg(long)]
    pub dry_run: bool,

    #[arg(long)]
    pub purge_config: bool,

    #[arg(long, value_name = "DIR")]
    pub bin_dir: Option<PathBuf>,

    #[arg(long)]
    pub stop_live_session: bool,

    #[arg(
        long,
        value_enum,
        value_delimiter = ',',
        requires = "local",
        conflicts_with = "purge_config"
    )]
    pub only: Vec<Component>,
}

#[derive(Debug, Clone, Default)]
pub struct EnvPaths {
    pub home: Option<PathBuf>,
    pub bin_dir: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
    pub cargo_target_dir: Option<PathBuf>,
    pub no_shell: Option<String>,
    pub xdg_current_desktop: Option<String>,
    pub xdg_session_desktop: Option<String>,
    pub kylver_socket: Option<PathBuf>,
    pub system_prefix: Option<PathBuf>,
}

impl EnvPaths {
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            home: read_non_empty_path("HOME"),
            bin_dir: read_non_empty_path("BIN_DIR"),
            xdg_config_home: read_non_empty_path("XDG_CONFIG_HOME"),
            xdg_data_home: read_non_empty_path("XDG_DATA_HOME"),
            cargo_target_dir: read_non_empty_path("CARGO_TARGET_DIR"),
            no_shell: env::var(NO_SHELL_ENV_VAR).ok(),
            xdg_current_desktop: env_non_empty("XDG_CURRENT_DESKTOP"),
            xdg_session_desktop: env_non_empty("XDG_SESSION_DESKTOP"),
            kylver_socket: read_non_empty_path("KYLVER_SOCKET"),
            system_prefix: None,
        }
    }

    #[must_use]
    pub fn system_prefix(&self) -> &Path {
        self.system_prefix
            .as_deref()
            .unwrap_or_else(|| Path::new("/usr"))
    }

    #[must_use]
    pub fn system_prefixes(&self) -> Vec<&Path> {
        if let Some(prefix) = self.system_prefix.as_deref() {
            return vec![prefix];
        }
        vec![Path::new("/usr"), Path::new("/usr/local")]
    }

    #[must_use]
    pub fn is_live_kylver_session(&self) -> bool {
        let is_kylver_desktop = |val: &str| {
            val.split(':')
                .any(|part| part.trim().eq_ignore_ascii_case("kylver"))
        };
        self.kylver_socket.is_some()
            || self
                .xdg_current_desktop
                .as_deref()
                .is_some_and(is_kylver_desktop)
            || self
                .xdg_session_desktop
                .as_deref()
                .is_some_and(is_kylver_desktop)
    }

    #[must_use]
    pub fn shell_enabled(&self) -> (bool, Option<ShellDisableReason>) {
        let paths =
            shell_process_config_paths_for(self.xdg_config_home.as_deref(), self.home.as_deref());
        resolve_shell_enabled(false, self.no_shell.as_deref(), &paths)
    }

    fn require_home(&self) -> Result<&Path> {
        self.home
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("`HOME` environment variable is not set or empty"))
    }

    pub fn config_home(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.xdg_config_home {
            return Ok(dir.clone());
        }
        Ok(self.require_home()?.join(".config"))
    }

    pub fn data_home(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.xdg_data_home {
            return Ok(dir.clone());
        }
        Ok(self.require_home()?.join(".local/share"))
    }

    pub fn default_bin_dir(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.bin_dir {
            return Ok(dir.clone());
        }
        Ok(self.require_home()?.join(".local/bin"))
    }
}

fn read_non_empty_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|val| !val.is_empty())
        .map(PathBuf::from)
}

pub fn resolve_repo_root(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(root) = explicit {
        return Ok(root.to_path_buf());
    }

    let manifest_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if manifest_root.join("systemd").is_dir() && manifest_root.join("data").is_dir() {
        return manifest_root.canonicalize().or_else(|_| Ok(manifest_root));
    }

    let cwd = env::current_dir().context("resolve current working directory")?;
    if cwd.join("systemd").is_dir() && cwd.join("data").is_dir() {
        return Ok(cwd);
    }

    bail!(
        "could not locate kylver-de repository root (checked {} and {}); pass --repo-root",
        manifest_root.display(),
        cwd.display()
    );
}

#[derive(Debug, Clone)]
struct InstallLayout {
    is_local: bool,
    install_bin_dir: PathBuf,
    runtime_bin_dir: PathBuf,
    install_kylver_data_dir: PathBuf,
    license_dir: PathBuf,
    runtime_kylver_data_dir: PathBuf,
    applications_dir: PathBuf,
    wayland_sessions_dir: Option<PathBuf>,
    systemd_user_dir: PathBuf,
    systemd_user_preset_path: Option<PathBuf>,
    dbus_services_dir: PathBuf,
    portal_backends_dir: PathBuf,
    portal_config_dir: PathBuf,
    nvidia_profile_path: Option<PathBuf>,
    pam_service_path: Option<PathBuf>,
    user_config_dir: Option<PathBuf>,
}

impl InstallLayout {
    fn resolve(args: &InstallArgs, env_paths: &EnvPaths) -> Result<Self> {
        if let Some(destdir) = &args.destdir {
            let raw_prefix = args.prefix.clone().unwrap_or_else(|| PathBuf::from("/usr"));
            let runtime_prefix = if raw_prefix.is_absolute() {
                raw_prefix.clone()
            } else {
                Path::new("/").join(&raw_prefix)
            };
            let staged_prefix = join_destdir(destdir, &raw_prefix);
            Ok(Self {
                is_local: false,
                install_bin_dir: staged_prefix.join("bin"),
                runtime_bin_dir: runtime_prefix.join("bin"),
                install_kylver_data_dir: staged_prefix.join("share/kylver"),
                license_dir: staged_prefix.join(PACKAGE_LICENSE_DIR),
                runtime_kylver_data_dir: runtime_prefix.join("share/kylver"),
                applications_dir: staged_prefix.join("share/applications"),
                wayland_sessions_dir: Some(staged_prefix.join("share/wayland-sessions")),
                systemd_user_dir: staged_prefix.join("lib/systemd/user"),
                systemd_user_preset_path: Some(staged_prefix.join(SYSTEMD_PRESET_DEST)),
                dbus_services_dir: staged_prefix.join("share/dbus-1/services"),
                portal_backends_dir: staged_prefix.join("share/xdg-desktop-portal/portals"),
                portal_config_dir: staged_prefix.join("share/xdg-desktop-portal"),
                nvidia_profile_path: Some(staged_prefix.join(NVIDIA_PROFILE_DEST)),
                pam_service_path: Some(join_destdir(destdir, Path::new("/etc/pam.d/kylver-lock"))),
                user_config_dir: None,
            })
        } else {
            let bin_dir = match &args.bin_dir {
                Some(dir) => dir.clone(),
                None => env_paths.default_bin_dir()?,
            };
            let data_home = env_paths.data_home()?;
            let config_home = env_paths.config_home()?;
            let kylver_data = data_home.join("kylver");
            let user_config_dir = config_home.join("kylver");
            Ok(Self {
                is_local: true,
                install_bin_dir: bin_dir.clone(),
                runtime_bin_dir: bin_dir,
                install_kylver_data_dir: kylver_data.clone(),
                license_dir: kylver_data.join("licenses"),
                runtime_kylver_data_dir: kylver_data,
                applications_dir: data_home.join("applications"),
                wayland_sessions_dir: None,
                systemd_user_dir: config_home.join("systemd/user"),
                systemd_user_preset_path: None,
                dbus_services_dir: data_home.join("dbus-1/services"),
                portal_backends_dir: data_home.join("xdg-desktop-portal/portals"),
                portal_config_dir: config_home.join("xdg-desktop-portal"),
                nvidia_profile_path: None,
                pam_service_path: None,
                user_config_dir: Some(user_config_dir),
            })
        }
    }
}

pub struct TaskContext<'a> {
    pub env_paths: &'a EnvPaths,
    pub systemctl: &'a mut dyn SystemctlRunner,
    pub builder: &'a mut dyn BuildRunner,
    pub control: &'a mut dyn ControlRunner,
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
}

pub fn run_cli() -> Result<()> {
    let cli = Cli::parse();
    let env_paths = EnvPaths::from_env();
    let mut systemctl = ProcessSystemctlRunner;
    let mut builder = CargoBuildRunner;
    let mut control = ProcessControlRunner;
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    let mut ctx = TaskContext {
        env_paths: &env_paths,
        systemctl: &mut systemctl,
        builder: &mut builder,
        control: &mut control,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };

    match cli.command {
        Command::Install(args) => run_install(&args, &mut ctx),
        Command::Uninstall(args) => run_uninstall(&args, &mut ctx),
        Command::VerifyStaging(args) => run_verify_staging(&args, ctx.stdout),
        Command::VerifyArchPkg(args) => run_verify_arch_pkg(&args, ctx.stdout),
        Command::PkgArch(args) => run_pkg_arch(&args, ctx.env_paths, ctx.stdout),
    }
}

fn resolve_build_profile(args: &InstallArgs) -> BuildProfile {
    if args.debug {
        return BuildProfile::Debug;
    }
    if args.release {
        return BuildProfile::Release;
    }
    if let Some(profile) = args.profile {
        return profile;
    }
    if args.local {
        BuildProfile::ReleaseFast
    } else {
        BuildProfile::Release
    }
}

fn resolve_source_bin_dir(
    args: &InstallArgs,
    profile: BuildProfile,
    repo_root: &Path,
    env_paths: &EnvPaths,
) -> PathBuf {
    if let Some(dir) = &args.source_bin_dir {
        return dir.clone();
    }
    let target_root = env_paths
        .cargo_target_dir
        .clone()
        .unwrap_or_else(|| repo_root.join("target"));
    target_root.join(profile.bin_subdir())
}

fn validate_install_sources(
    repo_root: &Path,
    source_bin_dir: &Path,
    profile: BuildProfile,
) -> Result<()> {
    validate_binaries(source_bin_dir, profile)?;
    validate_asset_dirs(repo_root)?;
    validate_templates(repo_root)
}

fn validate_binaries(source_bin_dir: &Path, profile: BuildProfile) -> Result<()> {
    for bin in BINARIES {
        let bin_path = source_bin_dir.join(bin);
        if !bin_path.is_file() {
            bail!(
                "built binary `{bin}` not found at {} (run `{}` or pass --source-bin-dir)",
                bin_path.display(),
                profile.cargo_command_label(),
            );
        }
    }
    Ok(())
}

fn validate_asset_dirs(repo_root: &Path) -> Result<()> {
    validate_bundled_assets(repo_root)
}

pub(crate) fn validate_bundled_assets(repo_root: &Path) -> Result<()> {
    for rel_src in BUNDLED_ASSET_DIRS
        .iter()
        .map(|(src, _)| *src)
        .chain([LICENSE_TEXTS])
    {
        let src_dir = repo_root.join(rel_src);
        if !src_dir.is_dir() {
            bail!("bundled asset directory not found at {}", src_dir.display());
        }
    }
    for rel_file in ["data/input.toml"].into_iter().chain(LICENSE_DOCS) {
        let path = repo_root.join(rel_file);
        if !path.is_file() {
            bail!("required source asset not found at {}", path.display());
        }
    }
    Ok(())
}

fn validate_templates(repo_root: &Path) -> Result<()> {
    for rel_file in [
        "data/kylver.desktop",
        "data/kylver-settings.desktop",
        "data/input.toml",
        "data/kylver.portal",
        "data/kylver-portals.conf",
        "data/pam/kylver-lock",
        NVIDIA_PROFILE_SRC,
        SYSTEMD_PRESET_SRC,
    ]
    .into_iter()
    .chain(LICENSE_DOCS)
    .chain(SYSTEMD_UNITS.iter().map(|(src, _, _)| *src))
    .chain(DBUS_TEMPLATES.iter().map(|(src, _)| *src))
    {
        let path = repo_root.join(rel_file);
        if !path.is_file() {
            bail!("required source asset not found at {}", path.display());
        }
    }

    Ok(())
}

struct ResolvedInstall<'a> {
    args: &'a InstallArgs,
    profile: BuildProfile,
    repo_root: PathBuf,
    source_bin_dir: PathBuf,
    layout: InstallLayout,
}

pub fn run_install(args: &InstallArgs, ctx: &mut TaskContext<'_>) -> Result<()> {
    let layout = InstallLayout::resolve(args, ctx.env_paths)?;
    if args.status {
        let paths = StatusPaths {
            bin_dir: &layout.install_bin_dir,
            kylver_data_dir: &layout.install_kylver_data_dir,
            systemd_user_dir: &layout.systemd_user_dir,
            system_prefix: ctx.env_paths.system_prefix(),
        };
        return render_status(&paths, ctx.stdout);
    }

    let repo_root = resolve_repo_root(args.repo_root.as_deref())?;
    let profile = resolve_build_profile(args);
    let source_bin_dir = resolve_source_bin_dir(args, profile, &repo_root, ctx.env_paths);
    let resolved = ResolvedInstall {
        args,
        profile,
        repo_root,
        source_bin_dir,
        layout,
    };

    if !args.only.is_empty() {
        return run_component_install(&resolved, ctx);
    }

    if args.dry_run {
        return install_full_dry_run(&resolved, ctx);
    }

    install_full(&resolved, ctx)
}

fn run_component_install(resolved: &ResolvedInstall<'_>, ctx: &mut TaskContext<'_>) -> Result<()> {
    let selected = normalize_components(&resolved.args.only);
    let plan = components::ComponentInstallPlan {
        components: &selected,
        profile: resolved.profile,
        skip_build: resolved.args.skip_build,
        repo_root: &resolved.repo_root,
        source_bin_dir: &resolved.source_bin_dir,
        layout: &resolved.layout,
        env_paths: ctx.env_paths,
    };
    if resolved.args.dry_run {
        return components::install_selected_dry_run(&plan, ctx.stdout, ctx.stderr);
    }
    components::install_selected(&plan, ctx)
}

fn install_full_dry_run(resolved: &ResolvedInstall<'_>, ctx: &mut TaskContext<'_>) -> Result<()> {
    if !resolved.args.skip_build {
        let explicit_libav = env::var(RECORDER_REQUIRE_LIBAV_ENV).ok();
        let packages = packages_for_components(Component::ALL);
        let env_prefix = match resolve_recorder_require_libav(&packages, explicit_libav.as_deref())?
        {
            Some(val) => format!("{RECORDER_REQUIRE_LIBAV_ENV}={val} "),
            None => String::new(),
        };
        writeln!(
            ctx.stdout,
            "[dry-run] Would run: {env_prefix}{} -p {} (in {})",
            resolved.profile.cargo_command_label(),
            packages.join(" -p "),
            resolved.repo_root.display()
        )?;
    }
    dry_run::binaries(&resolved.source_bin_dir, &resolved.layout, ctx.stdout)?;
    dry_run::assets(&resolved.repo_root, &resolved.layout, ctx.stdout)?;
    dry_run::services(&resolved.repo_root, &resolved.layout, ctx.stdout)?;
    if resolved.layout.is_local {
        dry_run::local_services(resolved.args.enable_systemd, ctx.env_paths, ctx.stdout)?;
        warn_if_shadowing_system_install(&resolved.layout, ctx.env_paths, ctx.stderr)?;
    }
    dry_run::complete(ctx.stdout)
}

fn install_full(resolved: &ResolvedInstall<'_>, ctx: &mut TaskContext<'_>) -> Result<()> {
    if !resolved.args.skip_build {
        writeln!(
            ctx.stdout,
            "Building {} binaries...",
            resolved.profile.as_str()
        )?;
        ctx.builder.build(
            &resolved.repo_root,
            resolved.profile,
            &packages_for_components(Component::ALL),
        )?;
    }

    // Validate all required sources before mutating any destination paths on disk.
    validate_install_sources(
        &resolved.repo_root,
        &resolved.source_bin_dir,
        resolved.profile,
    )?;

    install_binaries(&resolved.source_bin_dir, &resolved.layout, ctx)?;
    install_bundled_assets(&resolved.repo_root, &resolved.layout, ctx)?;
    install_source_metadata(&resolved.repo_root, &resolved.layout, ctx)?;
    install_desktop_entries(&resolved.repo_root, &resolved.layout, ctx)?;
    install_services(&resolved.repo_root, &resolved.layout, ctx)?;
    install_systemd_preset(&resolved.repo_root, &resolved.layout, ctx)?;
    install_portal_config(&resolved.repo_root, &resolved.layout, ctx)?;
    install_nvidia_profile(&resolved.repo_root, &resolved.layout, ctx)?;
    install_pam_policy(&resolved.repo_root, &resolved.layout, ctx)?;
    if resolved.layout.is_local {
        configure_local_services(resolved.args.enable_systemd, ctx)?;
        warn_if_shadowing_system_install(&resolved.layout, ctx.env_paths, ctx.stderr)?;
    }

    writeln!(ctx.stdout, "Kylver installation complete.")?;
    Ok(())
}

pub(crate) fn system_install_exists(system_prefix: &Path) -> bool {
    BINARIES
        .iter()
        .any(|bin| path_exists_or_symlink(&system_prefix.join("bin").join(bin)))
        || path_exists_or_symlink(&system_prefix.join("share/kylver"))
        || path_exists_or_symlink(&system_prefix.join("share/wayland-sessions/kylver.desktop"))
}

pub(crate) fn warn_if_shadowing_system_install(
    layout: &InstallLayout,
    env_paths: &EnvPaths,
    stderr: &mut dyn Write,
) -> Result<()> {
    if !layout.is_local {
        return Ok(());
    }
    let prefixes: Vec<&Path> = env_paths
        .system_prefixes()
        .into_iter()
        .filter(|prefix| system_install_exists(prefix))
        .collect();
    if prefixes.is_empty() {
        return Ok(());
    }
    for system_prefix in prefixes {
        writeln!(
            stderr,
            "warning: existing system installation detected under {}; local overrides in {}, {}, and {} will shadow future system package upgrades. Inspect with `mise run install-local -- --status` or remove them with `mise run uninstall-local`.",
            system_prefix.display(),
            layout.install_bin_dir.display(),
            layout.install_kylver_data_dir.display(),
            layout.systemd_user_dir.display(),
        )?;
        let wayland_session = system_prefix.join("share/wayland-sessions/kylver.desktop");
        if layout.wayland_sessions_dir.is_none() && path_exists_or_symlink(&wayland_session) {
            writeln!(
                stderr,
                "warning: {} exists and launches the system compositor on display-manager login; local overrides do not replace system wayland-sessions entries.",
                wayland_session.display(),
            )?;
        }
    }
    Ok(())
}

fn install_binaries(
    source_bin_dir: &Path,
    layout: &InstallLayout,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    for bin in BINARIES {
        let src = source_bin_dir.join(bin);
        let dst = layout.install_bin_dir.join(bin);
        writeln!(
            ctx.stdout,
            "Installing binary {} -> {}",
            src.display(),
            dst.display()
        )?;
        atomic_install_binary(&src, &dst)?;
    }
    Ok(())
}

pub(crate) fn install_bundled_assets(
    repo_root: &Path,
    layout: &InstallLayout,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    for (rel_src, dest_subdir) in BUNDLED_ASSET_DIRS {
        let src = repo_root.join(rel_src);
        let dst = layout.install_kylver_data_dir.join(dest_subdir);
        writeln!(
            ctx.stdout,
            "Syncing bundled {} -> {}",
            src.display(),
            dst.display()
        )?;
        atomic_sync_dir(&src, &dst)?;
    }

    let input_toml_src = repo_root.join("data/input.toml");
    let input_toml_bytes =
        fs::read(&input_toml_src).with_context(|| format!("read {}", input_toml_src.display()))?;
    let input_toml_dst = layout.install_kylver_data_dir.join("input.toml");
    writeln!(
        ctx.stdout,
        "Installing reference input config {} -> {}",
        input_toml_src.display(),
        input_toml_dst.display()
    )?;
    atomic_write_file(&input_toml_dst, &input_toml_bytes, MODE_DATA_FILE)?;
    install_licenses(repo_root, &layout.license_dir)?;
    Ok(())
}

pub(crate) fn describe_bundled_assets(
    repo_root: &Path,
    layout: &InstallLayout,
    out: &mut dyn Write,
) -> Result<()> {
    writeln!(
        out,
        "[dry-run] Would install license and third-party notices in {}",
        layout.license_dir.display()
    )?;
    for (rel_src, dest_subdir) in BUNDLED_ASSET_DIRS {
        if let Some(user_config_dir) = &layout.user_config_dir {
            writeln!(
                out,
                "[dry-run] Would atomically sync directory: {} -> {} (preserving {})",
                repo_root.join(rel_src).display(),
                layout.install_kylver_data_dir.join(dest_subdir).display(),
                user_config_dir.display()
            )?;
        } else {
            writeln!(
                out,
                "[dry-run] Would atomically sync directory: {} -> {}",
                repo_root.join(rel_src).display(),
                layout.install_kylver_data_dir.join(dest_subdir).display()
            )?;
        }
    }
    writeln!(
        out,
        "[dry-run] Would install reference input config: {} -> {} (0644)",
        repo_root.join("data/input.toml").display(),
        layout.install_kylver_data_dir.join("input.toml").display()
    )?;
    Ok(())
}

fn install_source_metadata(
    repo_root: &Path,
    layout: &InstallLayout,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    if let Some(marker_content) = render_install_source_marker(layout.is_local) {
        let marker_dst = layout.install_kylver_data_dir.join("install-source.toml");
        writeln!(
            ctx.stdout,
            "Installing install-source marker -> {}",
            marker_dst.display()
        )?;
        atomic_write_file(&marker_dst, marker_content.as_bytes(), MODE_DATA_FILE)?;
    }

    if let Some(commit) = resolve_source_commit(repo_root) {
        let commit_dst = layout.install_kylver_data_dir.join("SOURCE_COMMIT");
        writeln!(
            ctx.stdout,
            "Installing SOURCE_COMMIT -> {}",
            commit_dst.display()
        )?;
        atomic_write_file(
            &commit_dst,
            format!("{commit}\n").as_bytes(),
            MODE_DATA_FILE,
        )?;
    }
    Ok(())
}

fn render_install_source_marker(is_local: bool) -> Option<String> {
    if is_local {
        return Some("schema = 1\nprovider = \"local-source\"\nmanager = \"xtask\"\n".to_owned());
    }
    // Only embed a system install-source marker when the packager explicitly declares the provider;
    // otherwise let runtime package-DB detection classify local makepkg, pacman sync repos, Omarchy,
    // RPM, and dpkg installations accurately.
    let provider = env_non_empty("KYLVER_INSTALL_PROVIDER")?;
    let manager = env_non_empty("KYLVER_INSTALL_MANAGER").unwrap_or_else(|| {
        if provider.eq_ignore_ascii_case("github-release") {
            "install.sh".to_owned()
        } else {
            provider.clone()
        }
    });
    let package = env_non_empty("KYLVER_INSTALL_PACKAGE").unwrap_or_else(|| "kylver-de".to_owned());
    let channel = env_non_empty("KYLVER_INSTALL_CHANNEL").unwrap_or_else(default_install_channel);

    let mut out = format!(
        "schema = 1\nprovider = \"{}\"\nmanager = \"{}\"\npackage = \"{}\"\nchannel = \"{}\"\n",
        escape_toml_str(&provider),
        escape_toml_str(&manager),
        escape_toml_str(&package),
        escape_toml_str(&channel),
    );
    if let Some(cmd) = env_non_empty("KYLVER_INSTALL_UPDATE_COMMAND") {
        out.push_str(&format!("update_command = \"{}\"\n", escape_toml_str(&cmd)));
    }
    if let Some(alt) = env_non_empty("KYLVER_INSTALL_ALTERNATE_PACKAGE") {
        out.push_str(&format!(
            "alternate_package = \"{}\"\n",
            escape_toml_str(&alt)
        ));
    }
    Some(out)
}

fn default_install_channel() -> String {
    match env_non_empty("KYLVER_RELEASE_TAG").as_deref() {
        Some(tag) if tag.contains("-nightly.") => "nightly".to_owned(),
        Some(tag) if tag.contains('-') => "preview".to_owned(),
        _ => "stable".to_owned(),
    }
}

fn resolve_source_commit(repo_root: &Path) -> Option<String> {
    if let Some(explicit) = env_non_empty("KYLVER_BUILD_COMMIT")
        && explicit.len() == 40
        && explicit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Some(explicit);
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8(output.stdout).ok()?;
    let trimmed = sha.trim();
    (trimmed.len() == 40
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| trimmed.to_owned())
}

fn env_non_empty(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
}

fn escape_toml_str(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn install_licenses(repo_root: &Path, dest: &Path) -> Result<()> {
    // Preserve the relative links in THIRD_PARTY_LICENSES.md.
    for name in LICENSE_DOCS {
        let src = repo_root.join(name);
        let bytes = fs::read(&src).with_context(|| format!("read {}", src.display()))?;
        atomic_write_file(&dest.join(name), &bytes, MODE_DATA_FILE)?;
    }
    atomic_sync_dir(&repo_root.join(LICENSE_TEXTS), &dest.join(LICENSE_TEXTS))
}

fn install_desktop_entries(
    repo_root: &Path,
    layout: &InstallLayout,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    let settings_desktop_tpl = fs::read_to_string(repo_root.join("data/kylver-settings.desktop"))
        .context("read data/kylver-settings.desktop")?;
    let settings_desktop_rendered =
        render_settings_desktop(&settings_desktop_tpl, &layout.runtime_bin_dir);
    let settings_desktop_dst = layout.applications_dir.join("kylver-settings.desktop");
    install_managed_with_warning(&settings_desktop_dst, &settings_desktop_rendered, ctx)?;

    if let Some(ws_dir) = &layout.wayland_sessions_dir {
        let wayland_desktop_tpl = fs::read_to_string(repo_root.join("data/kylver.desktop"))
            .context("read data/kylver.desktop")?;
        let wayland_desktop_rendered =
            render_wayland_session_desktop(&wayland_desktop_tpl, &layout.runtime_bin_dir);
        let wayland_desktop_dst = ws_dir.join("kylver.desktop");
        writeln!(
            ctx.stdout,
            "Installing Wayland session entry {}",
            wayland_desktop_dst.display()
        )?;
        atomic_write_file(
            &wayland_desktop_dst,
            wayland_desktop_rendered.as_bytes(),
            MODE_DATA_FILE,
        )?;
    } else {
        writeln!(
            ctx.stdout,
            "Note: display managers discover sessions from /usr/share/wayland-sessions/kylver.desktop; \
             install a system package or run `xtask install --destdir ... --prefix /usr` for display-manager login."
        )?;
    }
    Ok(())
}

fn install_services(
    repo_root: &Path,
    layout: &InstallLayout,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    for (rel_src, unit_name, ensure_malloc_tuning) in SYSTEMD_UNITS {
        let src_path = repo_root.join(rel_src);
        let template = fs::read_to_string(&src_path)
            .with_context(|| format!("read systemd template {}", src_path.display()))?;
        let rendered = render_systemd_unit(
            &template,
            &UnitRenderParams {
                bin_dir: &layout.runtime_bin_dir,
                data_dir: &layout.runtime_kylver_data_dir,
                ensure_malloc_tuning: *ensure_malloc_tuning,
                ensure_nvidia_vk_workaround: *unit_name == "kylver.service",
            },
        );
        let dst = layout.systemd_user_dir.join(unit_name);
        install_managed_with_warning(&dst, &rendered, ctx)?;
    }

    // 5. Render & install D-Bus activation files (0644, `# managed-by: kylver`).
    for (rel_src, dbus_name) in DBUS_TEMPLATES {
        let src_path = repo_root.join(rel_src);
        let template = fs::read_to_string(&src_path)
            .with_context(|| format!("read D-Bus template {}", src_path.display()))?;
        let rendered = render_dbus_service(&template, &layout.runtime_bin_dir);
        let dst = layout.dbus_services_dir.join(dbus_name);
        install_managed_with_warning(&dst, &rendered, ctx)?;
    }
    Ok(())
}

fn install_systemd_preset(
    repo_root: &Path,
    layout: &InstallLayout,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    let Some(preset_path) = &layout.systemd_user_preset_path else {
        return Ok(());
    };
    let preset_src = repo_root.join(SYSTEMD_PRESET_SRC);
    let preset_bytes =
        fs::read(&preset_src).with_context(|| format!("read {}", preset_src.display()))?;
    writeln!(
        ctx.stdout,
        "Installing systemd user preset {}",
        preset_path.display()
    )?;
    atomic_write_file(preset_path, &preset_bytes, MODE_DATA_FILE)?;
    Ok(())
}

fn install_portal_config(
    repo_root: &Path,
    layout: &InstallLayout,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    let portal_desc_tpl = fs::read_to_string(repo_root.join("data/kylver.portal"))
        .context("read data/kylver.portal")?;
    let portal_desc_rendered = render_managed_config_file(&portal_desc_tpl);
    let portal_desc_dst = layout.portal_backends_dir.join("kylver.portal");
    install_managed_with_warning(&portal_desc_dst, &portal_desc_rendered, ctx)?;

    let portal_conf_tpl = fs::read_to_string(repo_root.join("data/kylver-portals.conf"))
        .context("read data/kylver-portals.conf")?;
    let portal_conf_rendered = render_managed_config_file(&portal_conf_tpl);
    let portal_conf_dst = layout.portal_config_dir.join("kylver-portals.conf");
    install_managed_with_warning(&portal_conf_dst, &portal_conf_rendered, ctx)?;
    Ok(())
}

fn install_nvidia_profile(
    repo_root: &Path,
    layout: &InstallLayout,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    let Some(profile_path) = &layout.nvidia_profile_path else {
        return Ok(());
    };
    let profile_src = repo_root.join(NVIDIA_PROFILE_SRC);
    let profile_bytes =
        fs::read(&profile_src).with_context(|| format!("read {}", profile_src.display()))?;
    writeln!(
        ctx.stdout,
        "Installing NVIDIA application profile {}",
        profile_path.display()
    )?;
    atomic_write_file(profile_path, &profile_bytes, MODE_DATA_FILE)?;
    Ok(())
}

fn install_pam_policy(
    repo_root: &Path,
    layout: &InstallLayout,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    if let Some(pam_path) = &layout.pam_service_path {
        let pam_src = repo_root.join("data/pam/kylver-lock");
        let pam_bytes =
            fs::read(&pam_src).with_context(|| format!("read {}", pam_src.display()))?;
        writeln!(
            ctx.stdout,
            "Installing PAM lock-screen policy {}",
            pam_path.display()
        )?;
        atomic_write_file(pam_path, &pam_bytes, MODE_DATA_FILE)?;
    } else {
        writeln!(
            ctx.stdout,
            "Note: system PAM policy installs to /etc/pam.d/kylver-lock via `--destdir`/system packaging; \
             when absent, `kylver-shell --locker` automatically falls back to /etc/pam.d/login."
        )?;
    }
    Ok(())
}

fn reload_units(ctx: &mut TaskContext<'_>) -> Result<()> {
    let reload = ctx.systemctl.run_user(&["daemon-reload"])?;
    if !reload.success {
        writeln!(
            ctx.stderr,
            "warning: `systemctl --user daemon-reload` did not succeed: {}",
            reload.stderr.trim()
        )?;
    }
    Ok(())
}

pub(crate) fn unit_state_if_disabled_or_masked(outcome: &CommandOutcome) -> Option<&str> {
    let state = outcome.stdout.trim();
    matches!(state, "disabled" | "masked" | "masked-runtime").then_some(state)
}

fn should_enable_shell_unit(ctx: &mut TaskContext<'_>) -> Result<Option<String>> {
    if let (false, Some(reason)) = ctx.env_paths.shell_enabled() {
        return Ok(Some(format!("disabled via {reason}")));
    }
    let shell_state = ctx
        .systemctl
        .run_user(&["is-enabled", "kylver-shell.service"])?;
    match unit_state_if_disabled_or_masked(&shell_state) {
        Some(state @ ("masked" | "masked-runtime")) => {
            Ok(Some(format!("kylver-shell.service is {state}")))
        }
        Some("disabled") => {
            let compositor_state = ctx.systemctl.run_user(&["is-enabled", "kylver.service"])?;
            if compositor_state.success
                && matches!(
                    compositor_state.stdout.trim(),
                    "enabled" | "enabled-runtime"
                )
            {
                Ok(Some("kylver-shell.service is disabled".to_owned()))
            } else {
                Ok(None)
            }
        }
        _ => Ok(None),
    }
}

fn configure_local_services(enable_systemd: bool, ctx: &mut TaskContext<'_>) -> Result<()> {
    reload_units(ctx)?;
    if !enable_systemd {
        return Ok(());
    }
    let args: &[&str] = match should_enable_shell_unit(ctx)? {
        Some(reason) => {
            writeln!(
                ctx.stdout,
                "Skipping enabling kylver-shell.service ({reason})."
            )?;
            &["enable", "kylver.service"]
        }
        None => &["enable", "kylver.service", "kylver-shell.service"],
    };
    let enable = ctx.systemctl.run_user(args)?;
    if !enable.success {
        bail!(
            "`systemctl --user {}` failed: {}",
            args.join(" "),
            enable.stderr.trim()
        );
    }
    Ok(())
}

fn install_managed_with_warning(
    target: &Path,
    content: &str,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    match install_managed_file(target, content)? {
        ManagedWriteOutcome::Written => {
            writeln!(ctx.stdout, "Installed managed file {}", target.display())?;
        }
        ManagedWriteOutcome::Unchanged => {
            writeln!(ctx.stdout, "Managed file up to date: {}", target.display())?;
        }
        ManagedWriteOutcome::SkippedUnmanaged => {
            writeln!(
                ctx.stderr,
                "warning: refusing to overwrite unmanaged user file at {} (missing `{MANAGED_MARKER}`)",
                target.display()
            )?;
        }
    }
    Ok(())
}

pub fn run_uninstall(args: &UninstallArgs, ctx: &mut TaskContext<'_>) -> Result<()> {
    let bin_dir = match &args.bin_dir {
        Some(dir) => dir.clone(),
        None => ctx.env_paths.default_bin_dir()?,
    };
    let data_home = ctx.env_paths.data_home()?;
    let config_home = ctx.env_paths.config_home()?;

    let kylver_data_dir = data_home.join("kylver");
    let kylver_config_dir = config_home.join("kylver");
    let systemd_user_dir = config_home.join("systemd/user");
    let dbus_services_dir = data_home.join("dbus-1/services");

    if !args.only.is_empty() {
        let selected = normalize_components(&args.only);
        let paths = components::ComponentUninstallPaths {
            bin_dir: &bin_dir,
            kylver_data_dir: &kylver_data_dir,
            systemd_user_dir: &systemd_user_dir,
            dbus_services_dir: &dbus_services_dir,
            env_paths: ctx.env_paths,
        };
        if args.dry_run {
            return components::uninstall_selected_dry_run(&selected, &paths, ctx.stdout);
        }
        return components::uninstall_selected(&selected, &paths, ctx);
    }

    let portal_descriptor = data_home.join("xdg-desktop-portal/portals/kylver.portal");
    let portal_config = config_home.join("xdg-desktop-portal/kylver-portals.conf");
    let settings_desktop = data_home.join("applications/kylver-settings.desktop");

    let managed_files: Vec<_> = SYSTEMD_UNITS
        .iter()
        .map(|(_, name, _)| ("systemd unit", systemd_user_dir.join(name)))
        .chain(
            DBUS_TEMPLATES
                .iter()
                .map(|(_, name)| ("D-Bus activation file", dbus_services_dir.join(name))),
        )
        .chain([
            ("portal descriptor", portal_descriptor),
            ("portal config", portal_config),
            ("desktop entry", settings_desktop),
        ])
        .collect();

    let resolved = ResolvedUninstall {
        args,
        managed_files,
        bin_dir,
        kylver_data_dir,
        kylver_config_dir,
    };

    if args.dry_run {
        return uninstall_full_dry_run(&resolved, ctx);
    }
    uninstall_full(&resolved, ctx)
}

struct ResolvedUninstall<'a> {
    args: &'a UninstallArgs,
    managed_files: Vec<(&'static str, PathBuf)>,
    bin_dir: PathBuf,
    kylver_data_dir: PathBuf,
    kylver_config_dir: PathBuf,
}

fn detect_live_session_reason(ctx: &mut TaskContext<'_>) -> Result<Option<&'static str>> {
    if ctx.env_paths.is_live_kylver_session() {
        return Ok(Some("an active Kylver session environment was detected"));
    }
    let active = ctx.systemctl.run_user(&["is-active", "kylver.service"])?;
    Ok((active.success && active.stdout.trim() == "active")
        .then_some("`kylver.service` is currently active"))
}

fn uninstall_full_dry_run(
    resolved: &ResolvedUninstall<'_>,
    ctx: &mut TaskContext<'_>,
) -> Result<()> {
    if !resolved.args.stop_live_session
        && let Some(reason) = detect_live_session_reason(ctx)?
    {
        writeln!(
            ctx.stderr,
            "warning: {reason}; full `uninstall --local` refuses without `--stop-live-session`. Log out first or use `--only <component>`."
        )?;
    }
    let out = &mut *ctx.stdout;
    writeln!(
        out,
        "[dry-run] Would run: systemctl --user stop kylver-session.target kylver-shell.service xdg-desktop-portal-kylver.service kylver.service"
    )?;
    writeln!(
        out,
        "[dry-run] Would run: systemctl --user disable kylver-shell.service kylver.service"
    )?;
    for (kind, path) in &resolved.managed_files {
        writeln!(
            out,
            "[dry-run] Would remove managed {kind} (only if carrying `{MANAGED_MARKER}`): {}",
            path.display()
        )?;
    }
    dry_run::removal(out, &resolved.bin_dir, &resolved.kylver_data_dir)?;
    dry_run::config(out, &resolved.kylver_config_dir, resolved.args.purge_config)
}

fn ensure_safe_uninstall(stop_live_session: bool, ctx: &mut TaskContext<'_>) -> Result<()> {
    if stop_live_session {
        return Ok(());
    }
    if let Some(reason) = detect_live_session_reason(ctx)? {
        bail!(
            "refusing to run full `uninstall --local` while {reason} because stopping `kylver.service` would terminate the live desktop session. Log out and run `mise run uninstall-local` from a TTY or another session, remove individual overrides with `--only <component>`, or pass `--stop-live-session` to terminate the live session anyway."
        );
    }
    Ok(())
}

fn uninstall_full(resolved: &ResolvedUninstall<'_>, ctx: &mut TaskContext<'_>) -> Result<()> {
    ensure_safe_uninstall(resolved.args.stop_live_session, ctx)?;
    stop_and_disable_units(ctx)?;
    for (_, path) in &resolved.managed_files {
        remove_managed_with_log(path, ctx)?;
    }
    reload_units(ctx)?;
    remove_binaries(&resolved.bin_dir, ctx)?;
    remove_path_if_present(&resolved.kylver_data_dir, "bundled data directory", ctx)?;

    if resolved.args.purge_config {
        remove_path_if_present(&resolved.kylver_config_dir, "user config directory", ctx)?;
    } else if path_exists_or_symlink(&resolved.kylver_config_dir) {
        writeln!(
            ctx.stdout,
            "Preserving user config directory {} (pass --purge-config to remove)",
            resolved.kylver_config_dir.display()
        )?;
    }

    for prefix in ctx
        .env_paths
        .system_prefixes()
        .into_iter()
        .filter(|prefix| system_install_exists(prefix))
    {
        writeln!(
            ctx.stdout,
            "System installation under {} remains intact and will be used on next login.",
            prefix.display()
        )?;
    }

    writeln!(ctx.stdout, "Kylver uninstall complete.")?;
    Ok(())
}

fn stop_and_disable_units(ctx: &mut TaskContext<'_>) -> Result<()> {
    let stop = ctx.systemctl.run_user(&[
        "stop",
        "kylver-session.target",
        "kylver-shell.service",
        "xdg-desktop-portal-kylver.service",
        "kylver.service",
    ])?;
    if !stop.success {
        writeln!(
            ctx.stderr,
            "warning: `systemctl --user stop` did not succeed: {}",
            stop.stderr.trim()
        )?;
    }

    let disable = ctx
        .systemctl
        .run_user(&["disable", "kylver-shell.service", "kylver.service"])?;
    if !disable.success {
        writeln!(
            ctx.stderr,
            "warning: `systemctl --user disable` did not succeed: {}",
            disable.stderr.trim()
        )?;
    }
    Ok(())
}

fn remove_binaries(bin_dir: &Path, ctx: &mut TaskContext<'_>) -> Result<()> {
    for bin in BINARIES {
        let path = bin_dir.join(bin);
        if remove_file_if_present(&path)? {
            writeln!(ctx.stdout, "Removed binary {}", path.display())?;
        }
    }
    Ok(())
}

fn remove_managed_with_log(target: &Path, ctx: &mut TaskContext<'_>) -> Result<()> {
    match remove_managed_file(target)? {
        ManagedRemoveOutcome::Removed => {
            writeln!(ctx.stdout, "Removed managed file {}", target.display())?;
        }
        ManagedRemoveOutcome::Missing => {}
        ManagedRemoveOutcome::PreservedUnmanaged => {
            writeln!(
                ctx.stderr,
                "warning: preserving unmanaged user file at {} (missing `{MANAGED_MARKER}`)",
                target.display()
            )?;
        }
    }
    Ok(())
}

fn remove_path_if_present(path: &Path, label: &str, ctx: &mut TaskContext<'_>) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(err).with_context(|| format!("inspect {label} {}", path.display()));
        }
    };

    writeln!(ctx.stdout, "Removing {label} {}", path.display())?;
    if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
        fs::remove_dir_all(path).with_context(|| format!("remove {label} {}", path.display()))?;
    } else {
        fs::remove_file(path).with_context(|| format!("remove {label} {}", path.display()))?;
    }
    Ok(())
}
