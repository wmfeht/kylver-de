// SPDX-License-Identifier: MIT

mod backup;
mod detect;
mod render;
#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;

use backup::{BackupStore, RestoreManagerReport, atomic_write_with_owner};
use detect::{
    DetectionState, GREETD_CONFIG_REL, LoginManager, SDDM_NEW_AUTOLOGIN_REL, TargetProfile,
    detect_state, join_root, normalize_root,
};
use render::{
    render_greetd_config, render_sddm_autologin, render_sddm_new_autologin, render_sddm_picker,
    validate_username,
};

const DEFAULT_STATE_DIR_REL: &str = "/var/lib/kylver-installer";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SessionMode {
    Autologin,
    Picker,
    Keep,
}

impl SessionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Autologin => "autologin",
            Self::Picker => "picker",
            Self::Keep => "keep",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TargetArg {
    Auto,
    Arch,
    Omarchy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ManagerArg {
    Auto,
    Greetd,
    Sddm,
}

#[derive(Debug, Clone, PartialEq, Eq, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct LoginManagerArgs {
    #[arg(long, global = true, value_name = "DIR")]
    pub root: Option<PathBuf>,

    #[arg(long, global = true, value_name = "DIR")]
    pub state_dir: Option<PathBuf>,

    #[arg(long, global = true, value_name = "DIR")]
    pub user_home: Option<PathBuf>,

    #[arg(long, global = true, value_enum, default_value_t = TargetArg::Auto)]
    pub target: TargetArg,

    #[arg(long, global = true, value_enum, default_value_t = ManagerArg::Auto)]
    pub manager: ManagerArg,

    #[arg(long, global = true, default_value_t = false)]
    pub dry_run: bool,

    #[arg(long, default_value_t = false, help = "Alias for `restore`")]
    pub revert: bool,

    #[command(subcommand)]
    pub command: Option<LoginManagerSubcommand>,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum LoginManagerSubcommand {
    #[command(about = "Detect active login manager, distro profile, and backup state")]
    Status,
    #[command(
        visible_alias = "configure",
        about = "Configure autologin, picker, or keep mode with idempotent backup"
    )]
    Setup {
        #[arg(long, value_enum)]
        mode: SessionMode,
        #[arg(long, value_name = "USER")]
        user: Option<String>,
    },
    #[command(
        visible_alias = "revert",
        about = "Restore backed-up greetd and SDDM configs byte-for-byte"
    )]
    Restore,
}

#[derive(Debug, Clone)]
pub(crate) struct LoginManagerEnv {
    pub(crate) root: PathBuf,
    pub(crate) state_dir: PathBuf,
    pub(crate) user_home: Option<PathBuf>,
    pub(crate) default_user: Option<String>,
}

impl LoginManagerEnv {
    pub(crate) fn from_args(args: &LoginManagerArgs) -> Self {
        let root_raw = args
            .root
            .clone()
            .or_else(|| non_empty_env_path("KYLVER_ROOT_PREFIX"))
            .unwrap_or_else(|| PathBuf::from("/"));
        let root = normalize_root(&root_raw);

        let state_dir = args
            .state_dir
            .clone()
            .or_else(|| non_empty_env_path("KYLVER_STATE_DIR"))
            .unwrap_or_else(|| join_root(&root, DEFAULT_STATE_DIR_REL));

        let user_home = args
            .user_home
            .clone()
            .or_else(|| non_empty_env_path("KYLVER_USER_HOME"))
            .or_else(|| non_empty_env_path("HOME"));

        let default_user = non_empty_env_str("KYLVER_TARGET_USER")
            .or_else(|| non_empty_env_str("SUDO_USER"))
            .or_else(|| non_empty_env_str("USER"));

        Self {
            root,
            state_dir,
            user_home,
            default_user,
        }
    }

    pub(crate) fn is_live_root(&self) -> bool {
        self.root == Path::new("/")
    }
}

pub(crate) trait SystemProbe {
    fn unit_enabled(&self, unit: &str) -> bool;
    fn pkg_installed(&self, pkg: &str) -> bool;
}

pub(crate) struct StdSystemProbe;

impl SystemProbe for StdSystemProbe {
    fn unit_enabled(&self, unit: &str) -> bool {
        Command::new("systemctl")
            .args(["is-enabled", "--quiet", unit])
            .status()
            .is_ok_and(|status| status.success())
    }

    fn pkg_installed(&self, pkg: &str) -> bool {
        Command::new("pacman")
            .args(["-Qq", pkg])
            .output()
            .is_ok_and(|out| out.status.success())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SetupOutcome {
    manager: String,
    mode: SessionMode,
    target: TargetProfile,
    dry_run: bool,
    changed_files: Vec<PathBuf>,
    backup_dir: Option<PathBuf>,
    notes: Vec<String>,
}

pub fn execute(
    args: &LoginManagerArgs,
    json_mode: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    let env = LoginManagerEnv::from_args(args);
    let probe = StdSystemProbe;
    execute_with_env(args, &env, &probe, json_mode, out, err)
}

pub(crate) fn execute_with_env(
    args: &LoginManagerArgs,
    env: &LoginManagerEnv,
    probe: &dyn SystemProbe,
    json_mode: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    let res = dispatch(args, env, probe, json_mode, out);
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if json_mode {
                let _ = writeln!(
                    err,
                    "{}",
                    json!({ "ok": false, "error": error.to_string() })
                );
            } else {
                let _ = writeln!(err, "error: {error}");
            }
            ExitCode::FAILURE
        }
    }
}

fn dispatch(
    args: &LoginManagerArgs,
    env: &LoginManagerEnv,
    probe: &dyn SystemProbe,
    json_mode: bool,
    out: &mut impl Write,
) -> Result<()> {
    let command = if args.revert {
        LoginManagerSubcommand::Restore
    } else {
        args.command
            .clone()
            .unwrap_or(LoginManagerSubcommand::Status)
    };

    match command {
        LoginManagerSubcommand::Status => {
            let state = detect_state(env, probe, args.target, args.manager)?;
            let rendered = format_status(&state, env, json_mode);
            writeln!(out, "{rendered}")?;
        }
        LoginManagerSubcommand::Setup { mode, user } => {
            let outcome = run_setup(args, env, probe, mode, user.as_deref())?;
            let rendered = format_setup(&outcome, json_mode);
            writeln!(out, "{rendered}")?;
        }
        LoginManagerSubcommand::Restore => {
            let reports = run_restore(args, env)?;
            let rendered = format_restore(&reports, json_mode);
            writeln!(out, "{rendered}")?;
        }
    }
    Ok(())
}

fn run_setup(
    args: &LoginManagerArgs,
    env: &LoginManagerEnv,
    probe: &dyn SystemProbe,
    mode: SessionMode,
    explicit_user: Option<&str>,
) -> Result<SetupOutcome> {
    let state = detect_state(env, probe, args.target, args.manager)?;
    match &state.active_manager {
        LoginManager::Greetd => apply_greetd(env, &state, mode, explicit_user, args.dry_run),
        LoginManager::Sddm => apply_sddm(env, &state, mode, explicit_user, args.dry_run),
        LoginManager::Other(other) => {
            if mode == SessionMode::Keep {
                return Ok(SetupOutcome {
                    manager: other.clone(),
                    mode,
                    target: state.target.profile,
                    dry_run: args.dry_run,
                    changed_files: Vec::new(),
                    backup_dir: None,
                    notes: vec![format!(
                        "Leaving {other} untouched (keep). Select 'Kylver' in {other} to start a session."
                    )],
                });
            }
            bail!(
                "automated setup is supported for greetd and sddm, not `{other}`; select 'Kylver' from {other} or pass --manager greetd|sddm"
            );
        }
        LoginManager::None => {
            if mode == SessionMode::Keep {
                return Ok(SetupOutcome {
                    manager: "none".to_owned(),
                    mode,
                    target: state.target.profile,
                    dry_run: args.dry_run,
                    changed_files: Vec::new(),
                    backup_dir: None,
                    notes: vec![
                        "No enabled display manager detected; launch Kylver from a TTY with `kylver --session`."
                            .to_owned(),
                    ],
                });
            }
            bail!(
                "no enabled display manager detected; pass --manager greetd|sddm or launch from a TTY with `kylver --session`"
            );
        }
    }
}

fn apply_greetd(
    env: &LoginManagerEnv,
    state: &DetectionState,
    mode: SessionMode,
    explicit_user: Option<&str>,
    dry_run: bool,
) -> Result<SetupOutcome> {
    let mut notes = Vec::new();
    if mode == SessionMode::Keep {
        notes.push("Leaving greetd configuration untouched (keep).".to_owned());
        notes.push(
            "To launch Kylver via greetd, run `sudo kylverctl login-manager setup --mode autologin` or `--mode picker`."
                .to_owned(),
        );
        return Ok(SetupOutcome {
            manager: "greetd".to_owned(),
            mode,
            target: state.target.profile,
            dry_run,
            changed_files: Vec::new(),
            backup_dir: None,
            notes,
        });
    }

    let user = resolve_user_for_mode(env, explicit_user, mode)?;
    if !state.tuigreet_available {
        notes.push(
            "greetd-tuigreet is not installed; using agreety fallback. Install `greetd-tuigreet` and re-run `--mode picker` for a multi-session menu."
                .to_owned(),
        );
    }
    if state.target.profile == TargetProfile::Omarchy {
        notes.push(
            "omarchy-system-login or omarchy updates may overwrite /etc/greetd/config.toml."
                .to_owned(),
        );
    }

    let store = BackupStore::greetd(env.root.clone(), env.state_dir.clone());
    let config_path = join_root(&env.root, GREETD_CONFIG_REL);
    let rendered = render_greetd_config(
        mode,
        state.target.profile,
        user.as_deref(),
        state.tuigreet_available,
    );

    if !dry_run {
        let entry = store.backup_once(&config_path, GREETD_CONFIG_REL)?;
        let (mode, owner) = store.write_attrs_for(&config_path, &entry)?;
        atomic_write_with_owner(&config_path, rendered.as_bytes(), mode, owner)?;
    }

    notes.push(format!(
        "Restore original greetd config later with: sudo kylverctl login-manager restore (manifest: {}).",
        store.manifest_path().display()
    ));

    Ok(SetupOutcome {
        manager: "greetd".to_owned(),
        mode,
        target: state.target.profile,
        dry_run,
        changed_files: vec![config_path],
        backup_dir: Some(store.backup_dir().to_path_buf()),
        notes,
    })
}

fn apply_sddm(
    env: &LoginManagerEnv,
    state: &DetectionState,
    mode: SessionMode,
    explicit_user: Option<&str>,
    dry_run: bool,
) -> Result<SetupOutcome> {
    let mut notes = Vec::new();
    if mode == SessionMode::Keep {
        notes.push("Leaving SDDM configuration untouched (keep).".to_owned());
        notes.push(
            "To switch manually, select 'Kylver' on the SDDM login screen or run `sudo kylverctl login-manager setup --mode autologin|picker`."
                .to_owned(),
        );
        return Ok(SetupOutcome {
            manager: "sddm".to_owned(),
            mode,
            target: state.target.profile,
            dry_run,
            changed_files: Vec::new(),
            backup_dir: None,
            notes,
        });
    }

    let store = BackupStore::sddm(env.root.clone(), env.state_dir.clone());
    let mut changed_files = Vec::new();

    match mode {
        SessionMode::Autologin => {
            let user = resolve_user_for_mode(env, explicit_user, mode)?
                .expect("autologin mode always resolves a validated user");
            if state.sddm_autologin_files.is_empty() {
                let target_path = join_root(&env.root, SDDM_NEW_AUTOLOGIN_REL);
                let rendered = render_sddm_new_autologin(&user);
                if !dry_run {
                    let entry = store.backup_once(&target_path, SDDM_NEW_AUTOLOGIN_REL)?;
                    let (mode, owner) = store.write_attrs_for(&target_path, &entry)?;
                    atomic_write_with_owner(&target_path, rendered.as_bytes(), mode, owner)?;
                }
                changed_files.push(target_path);
            } else {
                for target in &state.sddm_autologin_files {
                    if !dry_run {
                        let entry = store.backup_once(&target.abs_path, &target.rel_path)?;
                        let (mode, owner) = store.write_attrs_for(&target.abs_path, &entry)?;
                        let src =
                            store.original_or_current_text(&target.abs_path, &target.rel_path)?;
                        let rendered = render_sddm_autologin(&src, &user);
                        atomic_write_with_owner(
                            &target.abs_path,
                            rendered.as_bytes(),
                            mode,
                            owner,
                        )?;
                    }
                    changed_files.push(target.abs_path.clone());
                }
            }
            if state.target.profile == TargetProfile::Omarchy {
                notes.push(
                    "omarchy-settings package upgrades may modify /etc/sddm.conf.d/*.".to_owned(),
                );
            }
        }
        SessionMode::Picker => {
            if state.sddm_autologin_files.is_empty() {
                notes.push(
                    "No active [Autologin] section found in SDDM configs; picker mode is already active."
                        .to_owned(),
                );
                return Ok(SetupOutcome {
                    manager: "sddm".to_owned(),
                    mode,
                    target: state.target.profile,
                    dry_run,
                    changed_files: Vec::new(),
                    backup_dir: None,
                    notes,
                });
            }
            for target in &state.sddm_autologin_files {
                if !dry_run {
                    let entry = store.backup_once(&target.abs_path, &target.rel_path)?;
                    let (mode, owner) = store.write_attrs_for(&target.abs_path, &entry)?;
                    let src = store.original_or_current_text(&target.abs_path, &target.rel_path)?;
                    let rendered = render_sddm_picker(&src);
                    atomic_write_with_owner(&target.abs_path, rendered.as_bytes(), mode, owner)?;
                }
                changed_files.push(target.abs_path.clone());
            }
            notes.push("SDDM will now present installed Wayland sessions at login.".to_owned());
        }
        SessionMode::Keep => unreachable!(),
    }

    notes.push(format!(
        "Restore original SDDM config later with: sudo kylverctl login-manager restore (manifest: {}).",
        store.manifest_path().display()
    ));

    Ok(SetupOutcome {
        manager: "sddm".to_owned(),
        mode,
        target: state.target.profile,
        dry_run,
        changed_files,
        backup_dir: Some(store.backup_dir().to_path_buf()),
        notes,
    })
}

fn run_restore(
    args: &LoginManagerArgs,
    env: &LoginManagerEnv,
) -> Result<Vec<RestoreManagerReport>> {
    let mut reports = Vec::new();
    let restore_sddm = matches!(args.manager, ManagerArg::Auto | ManagerArg::Sddm);
    let restore_greetd = matches!(args.manager, ManagerArg::Auto | ManagerArg::Greetd);

    if restore_sddm {
        let store = BackupStore::sddm(env.root.clone(), env.state_dir.clone());
        reports.push(store.restore(args.dry_run)?);
    }
    if restore_greetd {
        let store = BackupStore::greetd(env.root.clone(), env.state_dir.clone());
        reports.push(store.restore(args.dry_run)?);
    }

    Ok(reports)
}

fn resolve_user_for_mode(
    env: &LoginManagerEnv,
    explicit_user: Option<&str>,
    mode: SessionMode,
) -> Result<Option<String>> {
    if let Some(user) = explicit_user {
        validate_username(user)?;
        return Ok(Some(user.to_owned()));
    }

    if let Some(user) = env.default_user.as_deref() {
        // Never implicitly configure autologin for root when invoked without --user or SUDO_USER.
        if user == "root" {
            if mode == SessionMode::Autologin {
                bail!("cannot infer non-root autologin user; pass --user <USER>");
            }
            return Ok(None);
        }
        if validate_username(user).is_ok() {
            return Ok(Some(user.to_owned()));
        }
        if mode == SessionMode::Autologin {
            validate_username(user)?;
        }
    }

    if mode == SessionMode::Autologin {
        bail!("cannot determine target user for autologin; pass --user <USER>");
    }
    Ok(None)
}

fn format_status(state: &DetectionState, env: &LoginManagerEnv, json_mode: bool) -> String {
    if json_mode {
        let sddm_files: Vec<String> = state
            .sddm_autologin_files
            .iter()
            .map(|f| f.rel_path.clone())
            .collect();
        return serde_json::to_string_pretty(&json!({
            "ok": true,
            "target": state.target.profile.as_str(),
            "target_reason": state.target.reason,
            "enabled_dm": state.enabled_dm,
            "active_manager": state.active_manager.as_str(),
            "greetd_config_exists": state.greetd_config_exists,
            "tuigreet_available": state.tuigreet_available,
            "sddm_autologin_files": sddm_files,
            "sddm_backup_present": state.sddm_backup_present,
            "greetd_backup_present": state.greetd_backup_present,
            "state_dir": env.state_dir.display().to_string(),
        }))
        .unwrap_or_else(|_| "{}".to_owned());
    }

    let mut lines = vec![
        format!(
            "Target profile : {} ({})",
            state.target.profile.as_str(),
            state.target.reason
        ),
        format!(
            "Enabled DM     : {}",
            state.enabled_dm.as_deref().unwrap_or("none")
        ),
        format!("Active manager : {}", state.active_manager.as_str()),
        format!(
            "greetd config  : {}",
            if state.greetd_config_exists {
                "present"
            } else {
                "absent"
            }
        ),
        format!(
            "tuigreet       : {}",
            if state.tuigreet_available {
                "available"
            } else {
                "absent (agreety fallback)"
            }
        ),
        format!(
            "SDDM backups   : {}",
            if state.sddm_backup_present {
                "present"
            } else {
                "none"
            }
        ),
        format!(
            "greetd backups : {}",
            if state.greetd_backup_present {
                "present"
            } else {
                "none"
            }
        ),
        format!("State dir      : {}", env.state_dir.display()),
    ];
    if !state.sddm_autologin_files.is_empty() {
        let joined = state
            .sddm_autologin_files
            .iter()
            .map(|f| f.rel_path.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!("SDDM autologin : {joined}"));
    }
    lines.join("\n")
}

fn format_setup(outcome: &SetupOutcome, json_mode: bool) -> String {
    if json_mode {
        let changed: Vec<String> = outcome
            .changed_files
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        return serde_json::to_string_pretty(&json!({
            "ok": true,
            "manager": outcome.manager,
            "mode": outcome.mode.as_str(),
            "target": outcome.target.as_str(),
            "dry_run": outcome.dry_run,
            "changed_files": changed,
            "backup_dir": outcome.backup_dir.as_ref().map(|p| p.display().to_string()),
            "notes": outcome.notes,
        }))
        .unwrap_or_else(|_| "{}".to_owned());
    }

    let prefix = if outcome.dry_run { "[dry-run] " } else { "" };
    let mut lines = vec![format!(
        "{prefix}Configured {} ({}, profile: {}).",
        outcome.manager,
        outcome.mode.as_str(),
        outcome.target.as_str()
    )];
    for file in &outcome.changed_files {
        lines.push(format!("  Updated: {}", file.display()));
    }
    if let Some(dir) = &outcome.backup_dir {
        lines.push(format!("  Backup : {}", dir.display()));
    }
    for note in &outcome.notes {
        lines.push(format!("  Note   : {note}"));
    }
    lines.join("\n")
}

fn format_restore(reports: &[RestoreManagerReport], json_mode: bool) -> String {
    if json_mode {
        let entries: Vec<_> = reports
            .iter()
            .map(|r| {
                json!({
                    "manager": r.manager,
                    "found_manifest": r.found_manifest,
                    "dry_run": r.dry_run,
                    "restored": r.restored.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                    "removed": r.removed.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                    "warnings": r.warnings,
                })
            })
            .collect();
        return serde_json::to_string_pretty(&json!({
            "ok": true,
            "reports": entries,
        }))
        .unwrap_or_else(|_| "{}".to_owned());
    }

    let mut lines = Vec::new();
    for report in reports {
        let prefix = if report.dry_run { "[dry-run] " } else { "" };
        if !report.found_manifest {
            lines.push(format!("No {} backups found.", report.manager));
            continue;
        }
        lines.push(format!("{prefix}Restored {} backup:", report.manager));
        for path in &report.restored {
            lines.push(format!("  Restored: {}", path.display()));
        }
        for path in &report.removed {
            lines.push(format!("  Removed : {}", path.display()));
        }
        for warning in &report.warnings {
            lines.push(format!("  Warning : {warning}"));
        }
    }
    lines.join("\n")
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|val| !val.is_empty())
        .map(PathBuf::from)
}

fn non_empty_env_str(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|val| !val.trim().is_empty())
}
