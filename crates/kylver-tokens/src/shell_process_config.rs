// SPDX-License-Identifier: MIT

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::paths::XdgEnv;

pub const SYSTEM_SHELL_CONFIG_PATH: &str = "/usr/share/kylver/shell.toml";
pub const SHELL_CONFIG_FILENAME: &str = "shell.toml";
pub const KYLVER_CONFIG_FILENAME: &str = "kylver.toml";
pub const NO_SHELL_ENV_VAR: &str = "KYLVER_NO_SHELL";

const MAX_SHELL_CONFIG_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellDisableReason {
    CliFlag,
    EnvVar,
    Config,
}

impl ShellDisableReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CliFlag => "cli_flag",
            Self::EnvVar => "env_var",
            Self::Config => "config",
        }
    }
}

impl fmt::Display for ShellDisableReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShellProcessConfig {
    pub enabled: bool,
}

impl Default for ShellProcessConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl ShellProcessConfig {
    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut config = Self::default();
        apply_config_layers::<ShellSectionEnvelope>(paths, |parsed| {
            if let Some(enabled) = parsed.shell.enabled {
                config.enabled = enabled;
            }
        });
        config
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&default_shell_process_config_paths())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockerCommandConfig {
    BuiltinShell,
    CustomCommand { program: String, args: Vec<String> },
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockProcessConfig {
    pub command: Option<Vec<String>>,
    pub builtin_locker: bool,
}

impl Default for LockProcessConfig {
    fn default() -> Self {
        Self {
            command: None,
            builtin_locker: true,
        }
    }
}

impl LockProcessConfig {
    #[must_use]
    pub fn load_layered(paths: &[PathBuf]) -> Self {
        let mut config = Self::default();
        apply_config_layers::<LockSectionEnvelope>(paths, |parsed| {
            if let Some(command) = parsed.lock.command
                && valid_command_parts(&command).is_some()
            {
                config.command = Some(command);
            }
            if let Some(builtin_locker) = parsed.lock.builtin_locker {
                config.builtin_locker = builtin_locker;
            }
        });
        config
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_layered(&default_shell_process_config_paths())
    }

    #[must_use]
    pub fn to_locker_command_config(&self) -> LockerCommandConfig {
        if let Some(command) = self.command.as_deref()
            && let Some((program, args)) = valid_command_parts(command)
        {
            return LockerCommandConfig::CustomCommand {
                program: program.to_owned(),
                args: args.to_vec(),
            };
        }
        if self.builtin_locker {
            LockerCommandConfig::BuiltinShell
        } else {
            LockerCommandConfig::Disabled
        }
    }
}

#[must_use]
pub fn parse_no_shell_env(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed == "1" || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("yes")
}

#[must_use]
pub fn shell_process_config_paths_for(
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = vec![PathBuf::from(SYSTEM_SHELL_CONFIG_PATH)];
    let env = XdgEnv {
        home: home.map(Path::to_path_buf),
        xdg_config_home: xdg_config_home.map(Path::to_path_buf),
        ..XdgEnv::default()
    };
    if let Some(config_dir) = env.kylver_config_dir() {
        paths.push(config_dir.join(SHELL_CONFIG_FILENAME));
        paths.push(config_dir.join(KYLVER_CONFIG_FILENAME));
    }
    paths
}

#[must_use]
pub fn default_shell_process_config_paths() -> Vec<PathBuf> {
    let env = XdgEnv::from_env();
    shell_process_config_paths_for(env.xdg_config_home.as_deref(), env.home.as_deref())
}

#[must_use]
pub fn canonical_kylver_config_path() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join(KYLVER_CONFIG_FILENAME))
}

#[must_use]
pub fn resolve_shell_enabled(
    cli_no_shell: bool,
    env_no_shell: Option<&str>,
    paths: &[PathBuf],
) -> (bool, Option<ShellDisableReason>) {
    if cli_no_shell {
        return (false, Some(ShellDisableReason::CliFlag));
    }
    if env_no_shell.is_some_and(parse_no_shell_env) {
        return (false, Some(ShellDisableReason::EnvVar));
    }
    if !ShellProcessConfig::load_layered(paths).enabled {
        return (false, Some(ShellDisableReason::Config));
    }
    (true, None)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ShellSectionEnvelope {
    shell: PartialShellTable,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialShellTable {
    enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LockSectionEnvelope {
    lock: PartialLockTable,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialLockTable {
    command: Option<Vec<String>>,
    builtin_locker: Option<bool>,
}

fn valid_command_parts(command: &[String]) -> Option<(&str, &[String])> {
    let (program, args) = command.split_first()?;
    if program.trim().is_empty() {
        return None;
    }
    Some((program.as_str(), args))
}

fn apply_config_layers<T: DeserializeOwned>(paths: &[PathBuf], mut apply: impl FnMut(T)) {
    for path in paths {
        let Some(raw) = read_config_file(path) else {
            continue;
        };
        if let Ok(parsed) = toml::from_str::<T>(&raw) {
            apply(parsed);
        }
    }
}

fn read_config_file(path: &Path) -> Option<String> {
    // Allow symlinked dotfiles (e.g. Stow, Home Manager) while rejecting non-regular files and huge inputs.
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.file_type().is_file() {
        return None;
    }
    let mut raw = String::new();
    file.take(MAX_SHELL_CONFIG_BYTES + 1)
        .read_to_string(&mut raw)
        .ok()?;
    if raw.len() as u64 > MAX_SHELL_CONFIG_BYTES {
        return None;
    }
    Some(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create config parent dir");
        }
        fs::write(path, content).expect("write config file");
    }

    #[test]
    fn shell_disable_reason_as_str_and_display() {
        assert_eq!(ShellDisableReason::CliFlag.as_str(), "cli_flag");
        assert_eq!(ShellDisableReason::EnvVar.as_str(), "env_var");
        assert_eq!(ShellDisableReason::Config.as_str(), "config");
        assert_eq!(ShellDisableReason::CliFlag.to_string(), "cli_flag");
        assert_eq!(ShellDisableReason::EnvVar.to_string(), "env_var");
        assert_eq!(ShellDisableReason::Config.to_string(), "config");
    }

    #[test]
    fn defaults_match_contract() {
        let shell = ShellProcessConfig::default();
        assert!(shell.enabled);

        let lock = LockProcessConfig::default();
        assert_eq!(lock.command, None);
        assert!(lock.builtin_locker);
        assert_eq!(
            lock.to_locker_command_config(),
            LockerCommandConfig::BuiltinShell
        );
    }

    #[test]
    fn parse_no_shell_env_accepts_truthy_variants() {
        for raw in [
            "1",
            " 1 ",
            "true",
            "TRUE",
            "True",
            "yes",
            "YES",
            "  yEs\t\n",
        ] {
            assert!(parse_no_shell_env(raw), "expected truthy for {raw:?}");
        }
        for raw in ["", "   ", "0", "false", "no", "on", "2", "true1", "y"] {
            assert!(!parse_no_shell_env(raw), "expected falsy for {raw:?}");
        }
    }

    #[test]
    fn config_paths_respect_xdg_and_home_fallback() {
        assert_eq!(
            shell_process_config_paths_for(
                Some(Path::new("/custom/xdg")),
                Some(Path::new("/home/alice")),
            ),
            vec![
                PathBuf::from(SYSTEM_SHELL_CONFIG_PATH),
                PathBuf::from("/custom/xdg/kylver/shell.toml"),
                PathBuf::from("/custom/xdg/kylver/kylver.toml"),
            ]
        );
        assert_eq!(
            shell_process_config_paths_for(
                Some(Path::new("relative/xdg")),
                Some(Path::new("/home/alice")),
            ),
            vec![
                PathBuf::from(SYSTEM_SHELL_CONFIG_PATH),
                PathBuf::from("/home/alice/.config/kylver/shell.toml"),
                PathBuf::from("/home/alice/.config/kylver/kylver.toml"),
            ]
        );
        assert_eq!(
            shell_process_config_paths_for(Some(Path::new("")), Some(Path::new("/home/alice"))),
            vec![
                PathBuf::from(SYSTEM_SHELL_CONFIG_PATH),
                PathBuf::from("/home/alice/.config/kylver/shell.toml"),
                PathBuf::from("/home/alice/.config/kylver/kylver.toml"),
            ]
        );
        assert_eq!(
            shell_process_config_paths_for(None, None),
            vec![PathBuf::from(SYSTEM_SHELL_CONFIG_PATH)]
        );
    }

    #[test]
    fn shell_config_layering_and_reenable_override() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sys = dir.path().join("sys-shell.toml");
        let shell = dir.path().join("shell.toml");
        let kylver = dir.path().join("kylver.toml");
        let paths = [sys.clone(), shell.clone(), kylver.clone()];

        assert!(ShellProcessConfig::load_layered(&paths).enabled);

        write_file(&shell, "[shell]\nenabled = false\n");
        assert!(!ShellProcessConfig::load_layered(&paths).enabled);

        write_file(&kylver, "[lock]\ncommand = [\"hyprlock\"]\n");
        assert!(!ShellProcessConfig::load_layered(&paths).enabled);

        write_file(&kylver, "[shell]\nenabled = true\n");
        assert!(ShellProcessConfig::load_layered(&paths).enabled);

        write_file(&sys, "[shell]\nenabled = true\n");
        write_file(&shell, "[shell]\nenabled = true\n");
        write_file(&kylver, "[shell]\nenabled = false\n");
        assert!(!ShellProcessConfig::load_layered(&paths).enabled);
    }

    #[test]
    fn resolve_shell_enabled_precedence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shell = dir.path().join("shell.toml");
        let paths = [shell.clone()];

        assert_eq!(resolve_shell_enabled(false, None, &paths), (true, None));
        assert_eq!(
            resolve_shell_enabled(false, Some("0"), &paths),
            (true, None)
        );
        assert_eq!(
            resolve_shell_enabled(false, Some("yes"), &paths),
            (false, Some(ShellDisableReason::EnvVar))
        );
        assert_eq!(
            resolve_shell_enabled(true, Some("1"), &paths),
            (false, Some(ShellDisableReason::CliFlag))
        );

        write_file(&shell, "[shell]\nenabled = false\n");
        assert_eq!(
            resolve_shell_enabled(false, None, &paths),
            (false, Some(ShellDisableReason::Config))
        );
        assert_eq!(
            resolve_shell_enabled(false, Some("false"), &paths),
            (false, Some(ShellDisableReason::Config))
        );
        assert_eq!(
            resolve_shell_enabled(false, Some("TRUE"), &paths),
            (false, Some(ShellDisableReason::EnvVar))
        );
        assert_eq!(
            resolve_shell_enabled(true, Some("true"), &paths),
            (false, Some(ShellDisableReason::CliFlag))
        );
    }

    #[test]
    fn lock_config_layering_and_command_validation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shell = dir.path().join("shell.toml");
        let kylver = dir.path().join("kylver.toml");
        let paths = [shell.clone(), kylver.clone()];

        write_file(&shell, "[lock]\ncommand = []\n");
        let empty = LockProcessConfig::load_layered(&paths);
        assert_eq!(empty.command, None);
        assert_eq!(
            empty.to_locker_command_config(),
            LockerCommandConfig::BuiltinShell
        );

        write_file(&shell, "[lock]\ncommand = [\"   \", \"--flag\"]\n");
        assert_eq!(LockProcessConfig::load_layered(&paths).command, None);

        write_file(&shell, "[lock]\ncommand = []\nbuiltin_locker = false\n");
        let disabled = LockProcessConfig::load_layered(&paths);
        assert_eq!(disabled.command, None);
        assert!(!disabled.builtin_locker);
        assert_eq!(
            disabled.to_locker_command_config(),
            LockerCommandConfig::Disabled
        );

        write_file(
            &kylver,
            "[lock]\ncommand = [\"hyprlock\", \"--grace\", \"5\"]\n",
        );
        let custom = LockProcessConfig::load_layered(&paths);
        assert!(!custom.builtin_locker);
        assert_eq!(
            custom.to_locker_command_config(),
            LockerCommandConfig::CustomCommand {
                program: "hyprlock".to_owned(),
                args: vec!["--grace".to_owned(), "5".to_owned()],
            }
        );

        write_file(&shell, "[lock]\ncommand = [\"swaylock\"]\n");
        write_file(&kylver, "[lock]\ncommand = [\"\"]\n");
        assert_eq!(
            LockProcessConfig::load_layered(&paths).to_locker_command_config(),
            LockerCommandConfig::CustomCommand {
                program: "swaylock".to_owned(),
                args: Vec::new(),
            }
        );

        write_file(&kylver, "[lock]\ncommand = [\"  \\t  \"]\n");
        assert_eq!(
            LockProcessConfig::load_layered(&paths).to_locker_command_config(),
            LockerCommandConfig::CustomCommand {
                program: "swaylock".to_owned(),
                args: Vec::new(),
            }
        );

        let direct_empty = LockProcessConfig {
            command: Some(Vec::new()),
            builtin_locker: false,
        };
        assert_eq!(
            direct_empty.to_locker_command_config(),
            LockerCommandConfig::Disabled
        );

        let direct_blank = LockProcessConfig {
            command: Some(vec![" \t ".to_owned()]),
            builtin_locker: true,
        };
        assert_eq!(
            direct_blank.to_locker_command_config(),
            LockerCommandConfig::BuiltinShell
        );
    }

    #[test]
    fn malformed_toml_and_wrong_field_types_preserve_earlier_layers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shell = dir.path().join("shell.toml");
        let kylver = dir.path().join("kylver.toml");
        let paths = [shell.clone(), kylver.clone()];

        write_file(
            &shell,
            r#"
[shell]
enabled = false

[lock]
command = ["hyprlock"]
builtin_locker = false
lock_on_sleep = true

[overview]
show_top_chrome = true
"#,
        );
        write_file(&kylver, "[shell\nenabled = true\n");

        assert!(!ShellProcessConfig::load_layered(&paths).enabled);
        let lock = LockProcessConfig::load_layered(&paths);
        assert_eq!(lock.command, Some(vec!["hyprlock".to_owned()]));
        assert!(!lock.builtin_locker);

        write_file(
            &kylver,
            "[shell]\nenabled = true\n[lock]\ncommand = \"not-an-array\"\n",
        );
        assert!(ShellProcessConfig::load_layered(&paths).enabled);
        let lock_after_bad_lock = LockProcessConfig::load_layered(&paths);
        assert_eq!(
            lock_after_bad_lock.command,
            Some(vec!["hyprlock".to_owned()])
        );
        assert!(!lock_after_bad_lock.builtin_locker);

        write_file(
            &kylver,
            "[shell]\nenabled = \"nope\"\n[lock]\nbuiltin_locker = true\n",
        );
        assert!(!ShellProcessConfig::load_layered(&paths).enabled);
        assert!(LockProcessConfig::load_layered(&paths).builtin_locker);
    }

    #[test]
    fn directory_and_oversized_layers_are_skipped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let shell = dir.path().join("shell.toml");
        let dir_path = dir.path().join("kylver.toml");
        let big_path = dir.path().join("big.toml");
        fs::create_dir_all(&dir_path).expect("create dir at config path");
        write_file(&shell, "[shell]\nenabled = false\n");
        let oversized = format!(
            "[shell]\nenabled = true\n# {}",
            "a".repeat(MAX_SHELL_CONFIG_BYTES as usize)
        );
        write_file(&big_path, &oversized);

        let paths = [shell, dir_path, big_path];
        assert!(!ShellProcessConfig::load_layered(&paths).enabled);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_config_file_is_loaded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("real-kylver.toml");
        let link = dir.path().join("kylver.toml");
        write_file(&target, "[shell]\nenabled = false\n");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");

        assert!(!ShellProcessConfig::load_layered(&[link]).enabled);
    }
}
