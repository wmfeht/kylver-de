//! Pure-Rust installer, uninstaller, and packaging tool (`xtask`) for `kylver-de`.
//!
//! Replaces brittle shell scripts with a single safe-Rust binary that supports:
//! - Per-user local installation (`xtask install --local`) into `~/.local` and `~/.config/systemd/user`
//! - Distribution/FHS staged packaging (`xtask install --destdir <DIR> --prefix <PATH>`)
//! - Safe reversible uninstallation (`xtask uninstall --local [--purge-config]`)
//! - Staged FHS verification (`xtask verify-staging`) and Arch Linux package verification
//!   (`xtask verify-arch-pkg`)
//! - Strict `--dry-run` simulation with zero filesystem mutations or `systemctl` calls
//! - Atomic directory swaps (with backup/rollback) for bundled assets and `# managed-by: kylver`
//!   protection against overwriting or deleting unmanaged user unit and D-Bus files.

pub mod arch;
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

use crate::fs_ops::{
    MANAGED_MARKER, MODE_DATA_FILE, ManagedRemoveOutcome, ManagedWriteOutcome,
    atomic_install_binary, atomic_sync_dir, atomic_write_file, install_managed_file, join_destdir,
    path_exists_or_symlink, remove_managed_file,
};
use crate::render::{
    UnitRenderParams, render_dbus_service, render_managed_config_file, render_settings_desktop,
    render_systemd_unit, render_wayland_session_desktop,
};
use crate::runner::{BuildRunner, CargoBuildRunner, ProcessSystemctlRunner, SystemctlRunner};

/// Workspace binaries installed by `xtask`.
pub const BINARIES: &[&str] = &[
    "kylver",
    "kylver-portal",
    "kylver-shell",
    "kylver-settings",
    "kylverctl",
];

/// Bundled asset directories synced atomically into `<data_dir>/kylver/<dest>`.
///
/// Each tuple is `(repo_relative_src, dest_subdir_under_kylver_data)`.
pub const BUNDLED_ASSET_DIRS: &[(&str, &str)] = &[
    ("extensions", "extensions"),
    ("layouts", "layouts"),
    ("decorations", "decorations"),
    ("workflows", "workflows"),
    ("sync", "sync"),
    ("types", "types"),
    ("data/themes", "themes"),
    ("data/emojis", "emojis"),
];

/// Systemd user units rendered and installed by `xtask`.
///
/// Each tuple is `(repo_relative_src, installed_filename, ensure_malloc_tuning)`.
pub const SYSTEMD_UNITS: &[(&str, &str, bool)] = &[
    (
        "systemd/kylver-session.target",
        "kylver-session.target",
        false,
    ),
    ("systemd/kylver.service", "kylver.service", false),
    ("systemd/kylver-shell.service", "kylver-shell.service", true),
    (
        "systemd/xdg-desktop-portal-kylver.service",
        "xdg-desktop-portal-kylver.service",
        false,
    ),
];

/// D-Bus activation templates rendered and installed by `xtask`.
///
/// Each tuple is `(repo_relative_src, installed_filename)`.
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

/// Top-level CLI for `kylver-de` workspace installation and packaging tasks.
#[derive(Debug, Parser)]
#[command(
    name = "xtask",
    about = "Native Rust installer, uninstaller, and packaging tool for kylver-de"
)]
pub struct Cli {
    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Supported `xtask` subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Install Kylver binaries, bundled data, desktop entries, systemd user units, and D-Bus files.
    Install(InstallArgs),
    /// Remove a local Kylver installation while preserving user configuration unless purged.
    Uninstall(UninstallArgs),
    /// Verify a staged FHS installation tree produced by `xtask install --destdir`.
    VerifyStaging(VerifyStagingArgs),
    /// Verify a built Arch Linux `.pkg.tar.*` archive's metadata and FHS payload.
    VerifyArchPkg(VerifyArchPkgArgs),
    /// Stage or build an Arch Linux `kylver-de` package (`PKGBUILD`, `.SRCINFO`, deterministic
    /// source tarball, optional `makepkg` + `verify-arch-pkg` + `repo-add`).
    PkgArch(PkgArchArgs),
}

/// CLI arguments for `xtask install`.
#[derive(Debug, Clone, Args)]
pub struct InstallArgs {
    /// Install for the current user into `~/.local` and `~/.config/systemd/user` (default when
    /// `--destdir` is not provided).
    #[arg(long, conflicts_with_all = ["destdir", "prefix"])]
    pub local: bool,

    /// Staging root directory for system/distribution packaging (for example Arch `$pkgdir`).
    #[arg(long, value_name = "DIR", conflicts_with_all = ["local", "bin_dir", "enable_systemd"])]
    pub destdir: Option<PathBuf>,

    /// FHS install prefix used together with `--destdir` (defaults to `/usr`).
    #[arg(long, value_name = "PATH", requires = "destdir")]
    pub prefix: Option<PathBuf>,

    /// Print every planned action without modifying disk, building, or invoking `systemctl`.
    #[arg(long)]
    pub dry_run: bool,

    /// Skip `cargo build --release` and install pre-built binaries from the release output directory.
    #[arg(long)]
    pub skip_build: bool,

    /// Override target binary directory in `--local` mode (defaults to `$BIN_DIR` or `~/.local/bin`).
    #[arg(long, value_name = "DIR")]
    pub bin_dir: Option<PathBuf>,

    /// Enable `kylver.service` and `kylver-shell.service` via `systemctl --user enable` after a
    /// local install.
    #[arg(long)]
    pub enable_systemd: bool,

    /// Override directory containing pre-built release binaries (defaults to
    /// `${CARGO_TARGET_DIR:-<repo>/target}/release`).
    #[arg(long, value_name = "DIR")]
    pub source_bin_dir: Option<PathBuf>,

    /// Override workspace root containing `data/`, `systemd/`, `extensions/`, `layouts/`, etc.
    #[arg(long, value_name = "DIR")]
    pub repo_root: Option<PathBuf>,
}

/// CLI arguments for `xtask uninstall`.
#[derive(Debug, Clone, Args)]
pub struct UninstallArgs {
    /// Uninstall the per-user local installation (default).
    #[arg(long)]
    pub local: bool,

    /// Print every planned action without modifying disk or invoking `systemctl`.
    #[arg(long)]
    pub dry_run: bool,

    /// Also remove user configuration under `$XDG_CONFIG_HOME/kylver` (preserved by default).
    #[arg(long)]
    pub purge_config: bool,

    /// Override target binary directory (defaults to `$BIN_DIR` or `~/.local/bin`).
    #[arg(long, value_name = "DIR")]
    pub bin_dir: Option<PathBuf>,
}

/// Process environment paths consulted when resolving local install/uninstall destinations.
#[derive(Debug, Clone, Default)]
pub struct EnvPaths {
    /// Optional user home directory (`$HOME`); required only for `--local` operations when the
    /// corresponding `XDG_*` or `BIN_DIR` overrides are unset.
    pub home: Option<PathBuf>,
    /// Optional binary directory override (`$BIN_DIR`).
    pub bin_dir: Option<PathBuf>,
    /// Optional XDG config root (`$XDG_CONFIG_HOME`).
    pub xdg_config_home: Option<PathBuf>,
    /// Optional XDG data root (`$XDG_DATA_HOME`).
    pub xdg_data_home: Option<PathBuf>,
    /// Optional Cargo target directory (`$CARGO_TARGET_DIR`).
    pub cargo_target_dir: Option<PathBuf>,
}

impl EnvPaths {
    /// Reads environment variables from the current process without requiring `$HOME` to be set
    /// (allowing clean-chroot `--destdir` builds where `$HOME` is unset).
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            home: read_non_empty_path("HOME"),
            bin_dir: read_non_empty_path("BIN_DIR"),
            xdg_config_home: read_non_empty_path("XDG_CONFIG_HOME"),
            xdg_data_home: read_non_empty_path("XDG_DATA_HOME"),
            cargo_target_dir: read_non_empty_path("CARGO_TARGET_DIR"),
        }
    }

    fn require_home(&self) -> Result<&Path> {
        self.home
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("`HOME` environment variable is not set or empty"))
    }

    /// Resolves `$XDG_CONFIG_HOME` or `$HOME/.config`.
    pub fn config_home(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.xdg_config_home {
            return Ok(dir.clone());
        }
        Ok(self.require_home()?.join(".config"))
    }

    /// Resolves `$XDG_DATA_HOME` or `$HOME/.local/share`.
    pub fn data_home(&self) -> Result<PathBuf> {
        if let Some(dir) = &self.xdg_data_home {
            return Ok(dir.clone());
        }
        Ok(self.require_home()?.join(".local/share"))
    }

    /// Resolves `$BIN_DIR` or `$HOME/.local/bin`.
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

/// Resolves the workspace root directory from an explicit override, `CARGO_MANIFEST_DIR`, or CWD.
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

/// Fully resolved installation paths for either `--local` or `--destdir` mode.
#[derive(Debug, Clone)]
struct InstallLayout {
    is_local: bool,
    install_bin_dir: PathBuf,
    runtime_bin_dir: PathBuf,
    install_kylver_data_dir: PathBuf,
    runtime_kylver_data_dir: PathBuf,
    applications_dir: PathBuf,
    wayland_sessions_dir: Option<PathBuf>,
    systemd_user_dir: PathBuf,
    dbus_services_dir: PathBuf,
    portal_backends_dir: PathBuf,
    portal_config_dir: PathBuf,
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
                runtime_kylver_data_dir: runtime_prefix.join("share/kylver"),
                applications_dir: staged_prefix.join("share/applications"),
                wayland_sessions_dir: Some(staged_prefix.join("share/wayland-sessions")),
                systemd_user_dir: staged_prefix.join("lib/systemd/user"),
                dbus_services_dir: staged_prefix.join("share/dbus-1/services"),
                portal_backends_dir: staged_prefix.join("share/xdg-desktop-portal/portals"),
                portal_config_dir: staged_prefix.join("share/xdg-desktop-portal"),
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
                runtime_kylver_data_dir: kylver_data,
                applications_dir: data_home.join("applications"),
                wayland_sessions_dir: None,
                systemd_user_dir: config_home.join("systemd/user"),
                dbus_services_dir: data_home.join("dbus-1/services"),
                portal_backends_dir: data_home.join("xdg-desktop-portal/portals"),
                portal_config_dir: config_home.join("xdg-desktop-portal"),
                pam_service_path: None,
                user_config_dir: Some(user_config_dir),
            })
        }
    }
}

/// Injectable execution context (environment, runners, and stdout/stderr streams).
pub struct TaskContext<'a> {
    /// Environment paths (`HOME`, `BIN_DIR`, `XDG_*`, `CARGO_TARGET_DIR`).
    pub env_paths: &'a EnvPaths,
    /// Runner for `systemctl --user` invocations.
    pub systemctl: &'a mut dyn SystemctlRunner,
    /// Runner for `cargo build --release` invocations.
    pub builder: &'a mut dyn BuildRunner,
    /// Writer receiving informational and `[dry-run]` output.
    pub stdout: &'a mut dyn Write,
    /// Writer receiving warnings (such as skipped unmanaged user files).
    pub stderr: &'a mut dyn Write,
}

/// Parses process arguments and executes the selected `xtask` subcommand.
pub fn run_cli() -> Result<()> {
    let cli = Cli::parse();
    let env_paths = EnvPaths::from_env();
    let mut systemctl = ProcessSystemctlRunner;
    let mut builder = CargoBuildRunner;
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    let mut ctx = TaskContext {
        env_paths: &env_paths,
        systemctl: &mut systemctl,
        builder: &mut builder,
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

fn resolve_source_bin_dir(args: &InstallArgs, repo_root: &Path, env_paths: &EnvPaths) -> PathBuf {
    if let Some(dir) = &args.source_bin_dir {
        return dir.clone();
    }
    let target_root = env_paths
        .cargo_target_dir
        .clone()
        .unwrap_or_else(|| repo_root.join("target"));
    target_root.join("release")
}

fn validate_install_sources(repo_root: &Path, source_bin_dir: &Path) -> Result<()> {
    for bin in BINARIES {
        let bin_path = source_bin_dir.join(bin);
        if !bin_path.is_file() {
            bail!(
                "built binary `{bin}` not found at {} (run `cargo build --release` or pass --source-bin-dir)",
                bin_path.display()
            );
        }
    }

    for (rel_src, _) in BUNDLED_ASSET_DIRS {
        let src_dir = repo_root.join(rel_src);
        if !src_dir.is_dir() {
            bail!("bundled asset directory not found at {}", src_dir.display());
        }
    }

    for rel_file in [
        "data/kylver.desktop",
        "data/kylver-settings.desktop",
        "data/input.toml",
        "data/kylver.portal",
        "data/kylver-portals.conf",
        "data/pam/kylver-lock",
    ]
    .into_iter()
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

/// Executes `xtask install` using the supplied [`InstallArgs`] and [`TaskContext`].
pub fn run_install(args: &InstallArgs, ctx: &mut TaskContext<'_>) -> Result<()> {
    let repo_root = resolve_repo_root(args.repo_root.as_deref())?;
    let source_bin_dir = resolve_source_bin_dir(args, &repo_root, ctx.env_paths);
    let layout = InstallLayout::resolve(args, ctx.env_paths)?;

    if args.dry_run {
        if !args.skip_build {
            writeln!(
                ctx.stdout,
                "[dry-run] Would run: cargo build --release -p {} (in {})",
                BINARIES.join(" -p "),
                repo_root.display()
            )?;
        }
        for bin in BINARIES {
            writeln!(
                ctx.stdout,
                "[dry-run] Would install binary: {} -> {} (0755)",
                source_bin_dir.join(bin).display(),
                layout.install_bin_dir.join(bin).display()
            )?;
        }
        for (rel_src, dest_subdir) in BUNDLED_ASSET_DIRS {
            if let Some(user_config_dir) = &layout.user_config_dir {
                writeln!(
                    ctx.stdout,
                    "[dry-run] Would atomically sync directory: {} -> {} (preserving {})",
                    repo_root.join(rel_src).display(),
                    layout.install_kylver_data_dir.join(dest_subdir).display(),
                    user_config_dir.display()
                )?;
            } else {
                writeln!(
                    ctx.stdout,
                    "[dry-run] Would atomically sync directory: {} -> {}",
                    repo_root.join(rel_src).display(),
                    layout.install_kylver_data_dir.join(dest_subdir).display()
                )?;
            }
        }
        writeln!(
            ctx.stdout,
            "[dry-run] Would install reference input config: {} -> {} (0644)",
            repo_root.join("data/input.toml").display(),
            layout.install_kylver_data_dir.join("input.toml").display()
        )?;
        writeln!(
            ctx.stdout,
            "[dry-run] Would install managed desktop entry: {} -> {} (0644)",
            repo_root.join("data/kylver-settings.desktop").display(),
            layout
                .applications_dir
                .join("kylver-settings.desktop")
                .display()
        )?;
        if let Some(ws_dir) = &layout.wayland_sessions_dir {
            writeln!(
                ctx.stdout,
                "[dry-run] Would install Wayland session entry: {} -> {} (0644)",
                repo_root.join("data/kylver.desktop").display(),
                ws_dir.join("kylver.desktop").display()
            )?;
        } else {
            writeln!(
                ctx.stdout,
                "[dry-run] Note: display managers read /usr/share/wayland-sessions/kylver.desktop; use `--destdir` or a system package for login-manager integration."
            )?;
        }
        for (rel_src, unit_name, _) in SYSTEMD_UNITS {
            writeln!(
                ctx.stdout,
                "[dry-run] Would install managed systemd unit ({MANAGED_MARKER}): {} -> {} (0644)",
                repo_root.join(rel_src).display(),
                layout.systemd_user_dir.join(unit_name).display()
            )?;
        }
        for (rel_src, dbus_name) in DBUS_TEMPLATES {
            writeln!(
                ctx.stdout,
                "[dry-run] Would install managed D-Bus activation file ({MANAGED_MARKER}): {} -> {} (0644)",
                repo_root.join(rel_src).display(),
                layout.dbus_services_dir.join(dbus_name).display()
            )?;
        }
        writeln!(
            ctx.stdout,
            "[dry-run] Would install managed portal descriptor ({MANAGED_MARKER}): {} -> {} (0644)",
            repo_root.join("data/kylver.portal").display(),
            layout.portal_backends_dir.join("kylver.portal").display()
        )?;
        writeln!(
            ctx.stdout,
            "[dry-run] Would install managed portal config ({MANAGED_MARKER}): {} -> {} (0644)",
            repo_root.join("data/kylver-portals.conf").display(),
            layout
                .portal_config_dir
                .join("kylver-portals.conf")
                .display()
        )?;
        if let Some(pam_path) = &layout.pam_service_path {
            writeln!(
                ctx.stdout,
                "[dry-run] Would install PAM lock-screen policy: {} -> {} (0644)",
                repo_root.join("data/pam/kylver-lock").display(),
                pam_path.display()
            )?;
        } else {
            writeln!(
                ctx.stdout,
                "[dry-run] Note: system PAM policy installs to /etc/pam.d/kylver-lock via `--destdir`/system packaging; when absent, `kylver-shell --locker` automatically falls back to /etc/pam.d/login."
            )?;
        }
        if layout.is_local {
            writeln!(
                ctx.stdout,
                "[dry-run] Would run: systemctl --user daemon-reload"
            )?;
            if args.enable_systemd {
                writeln!(
                    ctx.stdout,
                    "[dry-run] Would run: systemctl --user enable kylver.service kylver-shell.service"
                )?;
            }
        }
        writeln!(
            ctx.stdout,
            "[dry-run] Dry run complete; no changes were made."
        )?;
        return Ok(());
    }

    if !args.skip_build {
        writeln!(ctx.stdout, "Building release binaries...")?;
        ctx.builder.build_release(&repo_root, BINARIES)?;
    }

    // Validate all required sources before mutating any destination paths on disk.
    validate_install_sources(&repo_root, &source_bin_dir)?;

    // 1. Install all 5 binaries atomically with mode 0755.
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

    // 2. Atomically sync bundled data directories (extensions, layouts, decorations, workflows,
    //    sync, types, themes, emojis) and install reference `input.toml` without ever touching
    //    `~/.config/kylver/*`.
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

    // 3. Install desktop entries (0644).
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

    // 4. Render & install systemd user units (0644, `# managed-by: kylver`).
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

    // 6. Install XDG Desktop Portal descriptor & routing config (0644, `# managed-by: kylver`).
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

    // 7. Install PAM lock-screen policy in `--destdir` mode (0644), or emit fallback note locally.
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

    // 8. Reload (and optionally enable) systemd user units in `--local` mode only.
    if layout.is_local {
        let reload = ctx.systemctl.run_user(&["daemon-reload"])?;
        if !reload.success {
            writeln!(
                ctx.stderr,
                "warning: `systemctl --user daemon-reload` did not succeed: {}",
                reload.stderr.trim()
            )?;
        }
        if args.enable_systemd {
            let enable =
                ctx.systemctl
                    .run_user(&["enable", "kylver.service", "kylver-shell.service"])?;
            if !enable.success {
                bail!(
                    "`systemctl --user enable kylver.service kylver-shell.service` failed: {}",
                    enable.stderr.trim()
                );
            }
        }
    }

    writeln!(ctx.stdout, "Kylver installation complete.")?;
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

/// Executes `xtask uninstall` using the supplied [`UninstallArgs`] and [`TaskContext`].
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
    let portal_descriptor = data_home.join("xdg-desktop-portal/portals/kylver.portal");
    let portal_config = config_home.join("xdg-desktop-portal/kylver-portals.conf");
    let settings_desktop = data_home.join("applications/kylver-settings.desktop");

    if args.dry_run {
        writeln!(
            ctx.stdout,
            "[dry-run] Would run: systemctl --user stop kylver-session.target kylver-shell.service xdg-desktop-portal-kylver.service kylver.service"
        )?;
        writeln!(
            ctx.stdout,
            "[dry-run] Would run: systemctl --user disable kylver-shell.service kylver.service"
        )?;
        for (_, unit_name, _) in SYSTEMD_UNITS {
            writeln!(
                ctx.stdout,
                "[dry-run] Would remove managed systemd unit (only if carrying `{MANAGED_MARKER}`): {}",
                systemd_user_dir.join(unit_name).display()
            )?;
        }
        for (_, dbus_name) in DBUS_TEMPLATES {
            writeln!(
                ctx.stdout,
                "[dry-run] Would remove managed D-Bus activation file (only if carrying `{MANAGED_MARKER}`): {}",
                dbus_services_dir.join(dbus_name).display()
            )?;
        }
        writeln!(
            ctx.stdout,
            "[dry-run] Would remove managed portal descriptor (only if carrying `{MANAGED_MARKER}`): {}",
            portal_descriptor.display()
        )?;
        writeln!(
            ctx.stdout,
            "[dry-run] Would remove managed portal config (only if carrying `{MANAGED_MARKER}`): {}",
            portal_config.display()
        )?;
        writeln!(
            ctx.stdout,
            "[dry-run] Would remove managed desktop entry (only if carrying `{MANAGED_MARKER}`): {}",
            settings_desktop.display()
        )?;
        writeln!(
            ctx.stdout,
            "[dry-run] Would run: systemctl --user daemon-reload"
        )?;
        for bin in BINARIES {
            writeln!(
                ctx.stdout,
                "[dry-run] Would remove binary: {}",
                bin_dir.join(bin).display()
            )?;
        }
        writeln!(
            ctx.stdout,
            "[dry-run] Would remove bundled data directory: {}",
            kylver_data_dir.display()
        )?;
        if args.purge_config {
            writeln!(
                ctx.stdout,
                "[dry-run] Would purge user config directory: {}",
                kylver_config_dir.display()
            )?;
        } else {
            writeln!(
                ctx.stdout,
                "[dry-run] Would preserve user config directory: {} (pass --purge-config to remove)",
                kylver_config_dir.display()
            )?;
        }
        writeln!(
            ctx.stdout,
            "[dry-run] Dry run complete; no changes were made."
        )?;
        return Ok(());
    }

    // 1. Stop and disable user services (best-effort).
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

    // 2. Remove managed systemd user units, D-Bus activation files, portal files, and desktop entry.
    for (_, unit_name, _) in SYSTEMD_UNITS {
        remove_managed_with_log(&systemd_user_dir.join(unit_name), ctx)?;
    }
    for (_, dbus_name) in DBUS_TEMPLATES {
        remove_managed_with_log(&dbus_services_dir.join(dbus_name), ctx)?;
    }
    remove_managed_with_log(&portal_descriptor, ctx)?;
    remove_managed_with_log(&portal_config, ctx)?;
    remove_managed_with_log(&settings_desktop, ctx)?;

    let reload = ctx.systemctl.run_user(&["daemon-reload"])?;
    if !reload.success {
        writeln!(
            ctx.stderr,
            "warning: `systemctl --user daemon-reload` did not succeed: {}",
            reload.stderr.trim()
        )?;
    }

    // 3. Remove installed binaries.
    for bin in BINARIES {
        let path = bin_dir.join(bin);
        if path_exists_or_symlink(&path) {
            writeln!(ctx.stdout, "Removing binary {}", path.display())?;
            fs::remove_file(&path).with_context(|| format!("remove binary {}", path.display()))?;
        }
    }

    // 4. Remove bundled data directory `<data_home>/kylver`.
    remove_path_if_present(&kylver_data_dir, "bundled data directory", ctx)?;

    // 5. Preserve user config directory `<config_home>/kylver` unless `--purge-config` is passed.
    if args.purge_config {
        remove_path_if_present(&kylver_config_dir, "user config directory", ctx)?;
    } else if path_exists_or_symlink(&kylver_config_dir) {
        writeln!(
            ctx.stdout,
            "Preserving user config directory {} (pass --purge-config to remove)",
            kylver_config_dir.display()
        )?;
    }

    writeln!(ctx.stdout, "Kylver uninstall complete.")?;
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
