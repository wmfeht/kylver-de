// SPDX-License-Identifier: MIT

//! Pure, environment-injectable XDG Base Directory path resolution for Kylver data, config,
//! state, cache, and layered asset discovery across all workspace layers.

use std::path::{Component, Path, PathBuf};

/// Subdirectory name used beneath XDG data, config, state, and cache roots (`"kylver"`).
pub const SYSTEM_DATA_SUBDIR: &str = "kylver";

/// Default colon-separated `$XDG_DATA_DIRS` search path per the XDG Base Directory Specification.
pub const DEFAULT_XDG_DATA_DIRS: &str = "/usr/local/share:/usr/share";

/// Default colon-separated `$XDG_CONFIG_DIRS` search path per the XDG Base Directory
/// Specification.
pub const DEFAULT_XDG_CONFIG_DIRS: &str = "/etc/xdg";

/// Immutable distribution-level directory containing bundled external sync plugins.
pub const SYSTEM_SYNC_DIR: &str = "/usr/share/kylver/sync";

/// Environment variable specifying an extra external sync plugin directory override.
pub const SYNC_DIR_ENV_VAR: &str = "KYLVER_SYNC_DIR";

/// Immutable distribution-level directory containing bundled window rule TOML files.
pub const SYSTEM_RULES_DIR: &str = "/usr/share/kylver/rules";

/// Environment variable specifying an extra window rule directory override.
pub const RULES_DIR_ENV_VAR: &str = "KYLVER_RULES_DIR";

/// Environment-injectable snapshot of XDG Base Directory variables and process paths.
///
/// Construct via [`XdgEnv::from_env`] in production code or populate fields directly in hermetic
/// unit tests without mutating process environment variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XdgEnv {
    /// User home directory (`$HOME`).
    pub home: Option<PathBuf>,
    /// User configuration root (`$XDG_CONFIG_HOME`).
    pub xdg_config_home: Option<PathBuf>,
    /// Colon-separated system configuration search directories (`$XDG_CONFIG_DIRS`).
    pub xdg_config_dirs: Option<String>,
    /// User data root (`$XDG_DATA_HOME`).
    pub xdg_data_home: Option<PathBuf>,
    /// Colon-separated system data search directories (`$XDG_DATA_DIRS`).
    pub xdg_data_dirs: Option<String>,
    /// User state root (`$XDG_STATE_HOME`).
    pub xdg_state_home: Option<PathBuf>,
    /// User cache root (`$XDG_CACHE_HOME`).
    pub xdg_cache_home: Option<PathBuf>,
    /// Directory containing the currently running executable.
    pub exe_dir: Option<PathBuf>,
    /// Current working directory of the process.
    pub cwd: Option<PathBuf>,
}

impl XdgEnv {
    /// Captures the current process environment, executable directory, and working directory.
    #[must_use]
    pub fn from_env() -> Self {
        Self {
            home: read_non_empty_path("HOME"),
            xdg_config_home: read_non_empty_path("XDG_CONFIG_HOME"),
            xdg_config_dirs: read_non_empty_string("XDG_CONFIG_DIRS"),
            xdg_data_home: read_non_empty_path("XDG_DATA_HOME"),
            xdg_data_dirs: read_non_empty_string("XDG_DATA_DIRS"),
            xdg_state_home: read_non_empty_path("XDG_STATE_HOME"),
            xdg_cache_home: read_non_empty_path("XDG_CACHE_HOME"),
            exe_dir: std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf)),
            cwd: std::env::current_dir().ok(),
        }
    }

    /// Resolves `$XDG_CONFIG_HOME`, falling back to `$HOME/.config`.
    #[must_use]
    pub fn config_home(&self) -> Option<PathBuf> {
        resolve_xdg_home(
            self.xdg_config_home.as_deref(),
            self.home.as_deref(),
            ".config",
        )
    }

    /// Resolves `$XDG_DATA_HOME`, falling back to `$HOME/.local/share`.
    #[must_use]
    pub fn data_home(&self) -> Option<PathBuf> {
        resolve_xdg_home(
            self.xdg_data_home.as_deref(),
            self.home.as_deref(),
            ".local/share",
        )
    }

    /// Resolves `$XDG_STATE_HOME`, falling back to `$HOME/.local/state`.
    #[must_use]
    pub fn state_home(&self) -> Option<PathBuf> {
        resolve_xdg_home(
            self.xdg_state_home.as_deref(),
            self.home.as_deref(),
            ".local/state",
        )
    }

    /// Resolves `$XDG_CACHE_HOME`, falling back to `$HOME/.cache`.
    #[must_use]
    pub fn cache_home(&self) -> Option<PathBuf> {
        resolve_xdg_home(
            self.xdg_cache_home.as_deref(),
            self.home.as_deref(),
            ".cache",
        )
    }

    /// Resolves deduplicated `$XDG_DATA_DIRS` entries in descending XDG priority order (highest
    /// priority first), falling back to [`DEFAULT_XDG_DATA_DIRS`] when unset or empty.
    #[must_use]
    pub fn data_dirs(&self) -> Vec<PathBuf> {
        parse_xdg_dir_list(self.xdg_data_dirs.as_deref(), DEFAULT_XDG_DATA_DIRS)
    }

    /// Resolves deduplicated `$XDG_CONFIG_DIRS` entries in descending XDG priority order (highest
    /// priority first), falling back to [`DEFAULT_XDG_CONFIG_DIRS`] when unset or empty.
    #[must_use]
    pub fn config_dirs(&self) -> Vec<PathBuf> {
        parse_xdg_dir_list(self.xdg_config_dirs.as_deref(), DEFAULT_XDG_CONFIG_DIRS)
    }

    /// Resolves the per-user Kylver configuration root (`$XDG_CONFIG_HOME/kylver` or
    /// `~/.config/kylver`).
    #[must_use]
    pub fn kylver_config_dir(&self) -> Option<PathBuf> {
        self.config_home().map(|dir| dir.join(SYSTEM_DATA_SUBDIR))
    }

    /// Resolves the per-user Kylver data root (`$XDG_DATA_HOME/kylver` or
    /// `~/.local/share/kylver`).
    #[must_use]
    pub fn kylver_data_home_dir(&self) -> Option<PathBuf> {
        self.data_home().map(|dir| dir.join(SYSTEM_DATA_SUBDIR))
    }

    /// Resolves the per-user Kylver state root (`$XDG_STATE_HOME/kylver` or
    /// `~/.local/state/kylver`).
    #[must_use]
    pub fn kylver_state_dir(&self) -> Option<PathBuf> {
        self.state_home().map(|dir| dir.join(SYSTEM_DATA_SUBDIR))
    }

    /// Resolves the per-user Kylver cache root (`$XDG_CACHE_HOME/kylver` or
    /// `~/.cache/kylver`).
    #[must_use]
    pub fn kylver_cache_dir(&self) -> Option<PathBuf> {
        self.cache_home().map(|dir| dir.join(SYSTEM_DATA_SUBDIR))
    }
}

/// Returns deduplicated data roots for `kylver/<subdir>` in ascending precedence:
///
/// 1. `$XDG_DATA_DIRS` entries (reversed, so `/usr/share/kylver/<subdir>` is lowest and
///    `/usr/local/share/kylver/<subdir>` overrides it)
/// 2. `<exe_dir>/../share/kylver/<subdir>` (relocatable prefix installs)
/// 3. `$XDG_DATA_HOME/kylver/<subdir>` (fallback `~/.local/share/kylver/<subdir>`)
///
/// When `subdir` is empty, returns the `.../kylver` root directories themselves.
#[must_use]
pub fn kylver_data_dirs(env: &XdgEnv, subdir: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    for data_root in env.data_dirs().into_iter().rev() {
        let candidate = join_kylver_subdir(&data_root, subdir);
        push_unique(&mut dirs, candidate);
    }

    if let Some(exe_dir) = non_empty_path(env.exe_dir.as_deref()) {
        let prefix_share = normalize_lexical(&exe_dir.join("../share"));
        let candidate = join_kylver_subdir(&prefix_share, subdir);
        push_unique(&mut dirs, candidate);
    }

    if let Some(data_home) = env.data_home() {
        let candidate = join_kylver_subdir(&data_home, subdir);
        push_unique_promote(&mut dirs, candidate);
    }

    dirs
}

/// Returns deduplicated layered asset roots for `<subdir>` in ascending precedence:
///
/// 1. [`kylver_data_dirs`] (`$XDG_DATA_DIRS` reversed, `<exe_dir>/../share/kylver/<subdir>`,
///    `$XDG_DATA_HOME/kylver/<subdir>`)
/// 2. Optional development checkout directories when `include_dev_tree` is `true`
///    (`<exe_dir>/../../<subdir>`, then `<cwd>/<subdir>`)
/// 3. Optional environment override (`env_override`, e.g. `$KYLVER_LAYOUTS_DIR`)
/// 4. Optional explicit CLI/caller override (`explicit_override`)
/// 5. `$XDG_CONFIG_HOME/kylver/<subdir>` (fallback `~/.config/kylver/<subdir>`) as highest
///    precedence
#[must_use]
pub fn kylver_layered_asset_dirs(
    env: &XdgEnv,
    subdir: &str,
    env_override: Option<&Path>,
    explicit_override: Option<&Path>,
    include_dev_tree: bool,
) -> Vec<PathBuf> {
    let mut dirs = kylver_data_dirs(env, subdir);

    if include_dev_tree {
        if let Some(exe_dir) = non_empty_path(env.exe_dir.as_deref()) {
            let repo_root = normalize_lexical(&exe_dir.join("../.."));
            push_unique(&mut dirs, join_optional_subdir(&repo_root, subdir));
        }
        if let Some(cwd) = non_empty_path(env.cwd.as_deref()) {
            let cwd_norm = normalize_lexical(cwd);
            push_unique(&mut dirs, join_optional_subdir(&cwd_norm, subdir));
        }
    }

    let overrides = [env_override, explicit_override];
    for override_dir in overrides.into_iter().filter_map(non_empty_path) {
        push_unique_promote(&mut dirs, normalize_lexical(override_dir));
    }

    if let Some(config_dir) = env.kylver_config_dir() {
        push_unique_promote(&mut dirs, join_optional_subdir(&config_dir, subdir));
    }

    dirs
}

/// Returns ascending-precedence file candidates for system/data defaults such as `shell.toml` or
/// `theme.toml` (e.g. `/usr/share/kylver/shell.toml` -> `/usr/local/share/kylver/shell.toml` ->
/// `~/.local/share/kylver/shell.toml`).
///
/// Returns an empty list if `rel_file` is empty or an absolute path.
#[must_use]
pub fn kylver_data_file_candidates(env: &XdgEnv, rel_file: &str) -> Vec<PathBuf> {
    if rel_file.is_empty() || Path::new(rel_file).is_absolute() {
        return Vec::new();
    }
    kylver_data_dirs(env, "")
        .into_iter()
        .map(|root| normalize_lexical(&root.join(rel_file)))
        .collect()
}

/// Resolves the per-user external sync plugins directory: `$XDG_CONFIG_HOME/kylver/sync` or
/// `~/.config/kylver/sync`.
#[must_use]
pub fn user_sync_dir() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("sync"))
}

/// Returns layered external sync plugin search directories in ascending precedence order using
/// the current process environment and [`SYNC_DIR_ENV_VAR`] (`$KYLVER_SYNC_DIR`) when set:
///
/// 1. `$XDG_DATA_DIRS` entries (reversed, e.g. `/usr/share/kylver/sync` ->
///    `/usr/local/share/kylver/sync`)
/// 2. `<exe_dir>/../share/kylver/sync` (relocatable prefix installs)
/// 3. `$XDG_DATA_HOME/kylver/sync` (`~/.local/share/kylver/sync`)
/// 4. Development checkout directories (`<exe_dir>/../../sync`, `<cwd>/sync`) when present
/// 5. `$KYLVER_SYNC_DIR` (if set and non-empty)
/// 6. `$XDG_CONFIG_HOME/kylver/sync` (`~/.config/kylver/sync`) as highest precedence
#[must_use]
pub fn default_sync_dirs() -> Vec<PathBuf> {
    let env = XdgEnv::from_env();
    let env_override = read_non_empty_path(SYNC_DIR_ENV_VAR);
    default_sync_dirs_with_env(&env, env_override.as_deref(), None)
}

/// Deterministic helper backing [`default_sync_dirs`] for isolated unit tests and explicit CLI
/// overrides.
///
/// Passes `env_override` (e.g. `$KYLVER_SYNC_DIR`) and `explicit_override` through to
/// [`kylver_layered_asset_dirs`] (`"sync"`).
#[must_use]
pub fn default_sync_dirs_with_env(
    env: &XdgEnv,
    env_override: Option<&Path>,
    explicit_override: Option<&Path>,
) -> Vec<PathBuf> {
    kylver_layered_asset_dirs(env, "sync", env_override, explicit_override, true)
}

/// Resolves the per-user window rules directory: `$XDG_CONFIG_HOME/kylver/rules` or
/// `~/.config/kylver/rules`.
#[must_use]
pub fn user_rules_dir() -> Option<PathBuf> {
    XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("rules"))
}

/// Returns layered window rule search directories in ascending precedence order using the current
/// process environment and [`RULES_DIR_ENV_VAR`] (`$KYLVER_RULES_DIR`) when set.
#[must_use]
pub fn default_rules_dirs() -> Vec<PathBuf> {
    let env = XdgEnv::from_env();
    let env_override = read_non_empty_path(RULES_DIR_ENV_VAR);
    default_rules_dirs_with_env(&env, env_override.as_deref(), None)
}

/// Deterministic helper backing [`default_rules_dirs`] for isolated tests and explicit overrides.
#[must_use]
pub fn default_rules_dirs_with_env(
    env: &XdgEnv,
    env_override: Option<&Path>,
    explicit_override: Option<&Path>,
) -> Vec<PathBuf> {
    kylver_layered_asset_dirs(env, "rules", env_override, explicit_override, true)
}

fn read_non_empty_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn read_non_empty_string(var: &str) -> Option<String> {
    std::env::var(var).ok().filter(|value| !value.is_empty())
}

fn non_empty_path(path: Option<&Path>) -> Option<&Path> {
    path.filter(|p| !p.as_os_str().is_empty())
}

fn resolve_xdg_home(
    explicit: Option<&Path>,
    home: Option<&Path>,
    home_suffix: &str,
) -> Option<PathBuf> {
    // Per XDG Base Directory Specification, relative paths in XDG_*_HOME are invalid and ignored.
    if let Some(dir) = non_empty_path(explicit).filter(|dir| dir.is_absolute()) {
        return Some(normalize_lexical(dir));
    }
    non_empty_path(home).map(|h| normalize_lexical(&h.join(home_suffix)))
}

fn dir_entries(raw: &str) -> impl Iterator<Item = &Path> {
    raw.split(':').filter(|s| !s.is_empty()).map(Path::new)
}

fn parse_xdg_dir_list(raw: Option<&str>, default_raw: &str) -> Vec<PathBuf> {
    let mut parsed = Vec::new();
    // Per XDG Base Directory Specification, relative paths in XDG_*_DIRS are invalid.
    for path in raw
        .into_iter()
        .flat_map(dir_entries)
        .filter(|p| p.is_absolute())
    {
        push_unique(&mut parsed, normalize_lexical(path));
    }

    if parsed.is_empty() {
        for path in dir_entries(default_raw) {
            push_unique(&mut parsed, normalize_lexical(path));
        }
    }

    parsed
}

fn join_kylver_subdir(base: &Path, subdir: &str) -> PathBuf {
    let kylver_root = base.join(SYSTEM_DATA_SUBDIR);
    join_optional_subdir(&kylver_root, subdir)
}

fn join_optional_subdir(base: &Path, subdir: &str) -> PathBuf {
    if subdir.is_empty() {
        normalize_lexical(base)
    } else {
        normalize_lexical(&base.join(subdir))
    }
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.contains(&path) {
        out.push(path);
    }
}

fn push_unique_promote(out: &mut Vec<PathBuf>, path: PathBuf) {
    if let Some(pos) = out.iter().position(|existing| existing == &path) {
        out.remove(pos);
    }
    out.push(path);
}

pub(crate) fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match normalized.components().next_back() {
                Some(Component::Normal(_)) => {
                    normalized.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::ParentDir | Component::CurDir) | None => {
                    normalized.push(component.as_os_str());
                }
            },
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_missing_homes(env: &XdgEnv) {
        assert_eq!(env.config_home(), None);
        assert_eq!(env.data_home(), None);
        assert_eq!(env.state_home(), None);
        assert_eq!(env.cache_home(), None);
    }

    fn assert_missing_kylver_dirs(env: &XdgEnv) {
        assert_eq!(env.kylver_config_dir(), None);
        assert_eq!(env.kylver_data_home_dir(), None);
        assert_eq!(env.kylver_state_dir(), None);
        assert_eq!(env.kylver_cache_dir(), None);
    }

    #[test]
    fn xdg_env_defaults_and_fallbacks_when_vars_missing() {
        let empty = XdgEnv::default();
        assert_missing_homes(&empty);
        assert_missing_kylver_dirs(&empty);
        assert_eq!(
            empty.data_dirs(),
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share")
            ]
        );
        assert_eq!(empty.config_dirs(), vec![PathBuf::from("/etc/xdg")]);

        let home_only = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            ..XdgEnv::default()
        };
        assert_default_homes(&home_only);
        assert_default_kylver_dirs(&home_only);
    }

    fn assert_default_kylver_dirs(home_only: &XdgEnv) {
        assert_eq!(
            home_only.kylver_config_dir(),
            Some(PathBuf::from("/home/alice/.config/kylver"))
        );
        assert_eq!(
            home_only.kylver_data_home_dir(),
            Some(PathBuf::from("/home/alice/.local/share/kylver"))
        );
        assert_eq!(
            home_only.kylver_state_dir(),
            Some(PathBuf::from("/home/alice/.local/state/kylver"))
        );
        assert_eq!(
            home_only.kylver_cache_dir(),
            Some(PathBuf::from("/home/alice/.cache/kylver"))
        );
    }

    #[test]
    fn xdg_env_explicit_homes_override_home_and_empty_falls_back() {
        let env = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_config_home: Some(PathBuf::from("/custom/config")),
            xdg_data_home: Some(PathBuf::new()),
            xdg_state_home: Some(PathBuf::from("/custom/state")),
            xdg_cache_home: Some(PathBuf::from("/custom/cache")),
            ..XdgEnv::default()
        };
        assert_eq!(env.config_home(), Some(PathBuf::from("/custom/config")));
        assert_default_data_home(&env);
        assert_eq!(env.state_home(), Some(PathBuf::from("/custom/state")));
        assert_eq!(env.cache_home(), Some(PathBuf::from("/custom/cache")));
    }

    fn assert_default_data_home(env: &XdgEnv) {
        assert_eq!(
            env.data_home(),
            Some(PathBuf::from("/home/alice/.local/share"))
        );
    }

    #[test]
    fn kylver_data_dirs_reverses_xdg_data_dirs_and_deduplicates_preserving_precedence() {
        // Duplicate `/opt/a` in XDG_DATA_DIRS keeps its higher-priority first occurrence, so in
        // ascending order `/opt/b` is lowest and `/opt/a` overrides it. Relative and empty segments
        // are ignored per XDG Base Directory Specification.
        let env = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_data_dirs: Some(":/opt/a:relative/ignored:/opt/b:/opt/a/:".to_owned()),
            exe_dir: Some(PathBuf::from("/opt/kylver/bin")),
            ..XdgEnv::default()
        };

        assert_eq!(
            kylver_data_dirs(&env, "themes"),
            vec![
                PathBuf::from("/opt/b/kylver/themes"),
                PathBuf::from("/opt/a/kylver/themes"),
                PathBuf::from("/opt/kylver/share/kylver/themes"),
                PathBuf::from("/home/alice/.local/share/kylver/themes"),
            ]
        );
    }

    #[test]
    fn kylver_data_dirs_standard_usr_prefix_does_not_shadow_usr_local() {
        assert_default_data_order("/usr/bin", "layouts");
    }

    #[test]
    fn kylver_data_dirs_local_prefix_deduplicates_with_xdg_data_home() {
        assert_default_data_order("/home/alice/.local/bin", "extensions");
    }

    fn assert_default_data_order(exe_dir: &str, subdir: &str) {
        let env = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            exe_dir: Some(PathBuf::from(exe_dir)),
            ..XdgEnv::default()
        };

        assert_eq!(
            kylver_data_dirs(&env, subdir),
            vec![
                PathBuf::from("/usr/share/kylver").join(subdir),
                PathBuf::from("/usr/local/share/kylver").join(subdir),
                PathBuf::from("/home/alice/.local/share/kylver").join(subdir),
            ]
        );
    }

    #[test]
    fn kylver_data_dirs_invalid_only_xdg_data_dirs_falls_back_to_default() {
        let env = XdgEnv {
            xdg_data_dirs: Some(":relative/one:./two:".to_owned()),
            ..XdgEnv::default()
        };

        assert_eq!(
            kylver_data_dirs(&env, "themes"),
            vec![
                PathBuf::from("/usr/share/kylver/themes"),
                PathBuf::from("/usr/local/share/kylver/themes"),
            ]
        );
    }

    fn checkout_env() -> XdgEnv {
        XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_config_home: Some(PathBuf::from("/home/alice/.config")),
            xdg_data_dirs: Some("/usr/local/share:/usr/share".to_owned()),
            exe_dir: Some(PathBuf::from("/work/kylver-de/target/debug")),
            cwd: Some(PathBuf::from("/work/kylver-de")),
            ..XdgEnv::default()
        }
    }

    #[test]
    fn kylver_layered_asset_dirs_orders_data_dev_overrides_and_user_config() {
        let env = checkout_env();

        // Dev tree enabled: `<exe_dir>/../../layouts` and `<cwd>/layouts` resolve to the same
        // path and deduplicate cleanly, followed by env override, explicit override, and config.
        let with_dev = kylver_layered_asset_dirs(
            &env,
            "layouts",
            Some(Path::new("/env/layouts")),
            Some(Path::new("/cli/layouts")),
            true,
        );
        assert_eq!(
            with_dev,
            vec![
                PathBuf::from("/usr/share/kylver/layouts"),
                PathBuf::from("/usr/local/share/kylver/layouts"),
                PathBuf::from("/work/kylver-de/target/share/kylver/layouts"),
                PathBuf::from("/home/alice/.local/share/kylver/layouts"),
                PathBuf::from("/work/kylver-de/layouts"),
                PathBuf::from("/env/layouts"),
                PathBuf::from("/cli/layouts"),
                PathBuf::from("/home/alice/.config/kylver/layouts"),
            ]
        );

        // Dev tree disabled omits repo checkout paths, and empty overrides are ignored.
        let without_dev =
            kylver_layered_asset_dirs(&env, "layouts", Some(Path::new("")), None, false);
        assert_eq!(
            without_dev,
            vec![
                PathBuf::from("/usr/share/kylver/layouts"),
                PathBuf::from("/usr/local/share/kylver/layouts"),
                PathBuf::from("/work/kylver-de/target/share/kylver/layouts"),
                PathBuf::from("/home/alice/.local/share/kylver/layouts"),
                PathBuf::from("/home/alice/.config/kylver/layouts"),
            ]
        );
    }

    #[test]
    fn worktree_cwd_overrides_executable_checkout() {
        let worktree_env = XdgEnv {
            cwd: Some(PathBuf::from("/work/worktrees/feat")),
            ..checkout_env()
        };
        let worktree_dirs = kylver_layered_asset_dirs(&worktree_env, "layouts", None, None, true);
        let exe_repo_idx = worktree_dirs
            .iter()
            .position(|p| p == Path::new("/work/kylver-de/layouts"))
            .expect("exe repo root present");
        let cwd_repo_idx = worktree_dirs
            .iter()
            .position(|p| p == Path::new("/work/worktrees/feat/layouts"))
            .expect("cwd repo root present");
        assert!(exe_repo_idx < cwd_repo_idx);
    }

    #[test]
    fn explicit_override_promotes_data_dir_below_user_config() {
        let promoted = kylver_layered_asset_dirs(
            &checkout_env(),
            "layouts",
            None,
            Some(Path::new("/usr/share/kylver/layouts")),
            false,
        );
        assert_eq!(
            promoted,
            vec![
                PathBuf::from("/usr/local/share/kylver/layouts"),
                PathBuf::from("/work/kylver-de/target/share/kylver/layouts"),
                PathBuf::from("/home/alice/.local/share/kylver/layouts"),
                PathBuf::from("/usr/share/kylver/layouts"),
                PathBuf::from("/home/alice/.config/kylver/layouts"),
            ]
        );
    }

    #[test]
    fn kylver_data_file_candidates_returns_ascending_defaults() {
        let env = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_data_dirs: Some("/usr/local/share:/usr/share".to_owned()),
            exe_dir: Some(PathBuf::from("/opt/kylver/bin")),
            ..XdgEnv::default()
        };

        assert_eq!(
            kylver_data_file_candidates(&env, "shell.toml"),
            vec![
                PathBuf::from("/usr/share/kylver/shell.toml"),
                PathBuf::from("/usr/local/share/kylver/shell.toml"),
                PathBuf::from("/opt/kylver/share/kylver/shell.toml"),
                PathBuf::from("/home/alice/.local/share/kylver/shell.toml"),
            ]
        );
        assert_eq!(
            kylver_data_file_candidates(&env, "theme.toml"),
            vec![
                PathBuf::from("/usr/share/kylver/theme.toml"),
                PathBuf::from("/usr/local/share/kylver/theme.toml"),
                PathBuf::from("/opt/kylver/share/kylver/theme.toml"),
                PathBuf::from("/home/alice/.local/share/kylver/theme.toml"),
            ]
        );
        for invalid in ["", "/etc/kylver/shell.toml"] {
            assert!(kylver_data_file_candidates(&env, invalid).is_empty());
        }
    }

    #[test]
    fn xdg_env_rejects_relative_xdg_homes_with_and_without_home() {
        let with_home = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_config_home: Some(PathBuf::from("relative/config")),
            xdg_data_home: Some(PathBuf::from("./data")),
            xdg_state_home: Some(PathBuf::from("../state")),
            xdg_cache_home: Some(PathBuf::from("cache")),
            ..XdgEnv::default()
        };
        assert_default_homes(&with_home);

        let without_home = XdgEnv {
            home: None,
            ..with_home
        };
        assert_missing_homes(&without_home);
    }

    fn assert_default_homes(env: &XdgEnv) {
        assert_eq!(
            env.config_home(),
            Some(PathBuf::from("/home/alice/.config"))
        );
        assert_default_data_home(env);
        assert_eq!(
            env.state_home(),
            Some(PathBuf::from("/home/alice/.local/state"))
        );
        assert_eq!(env.cache_home(), Some(PathBuf::from("/home/alice/.cache")));
    }

    #[test]
    fn kylver_data_dirs_promotes_xdg_data_home_above_xdg_data_dirs_and_exe_prefix() {
        let env = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            xdg_data_home: Some(PathBuf::from("/home/alice/.local/share")),
            xdg_data_dirs: Some("/usr/local/share:/home/alice/.local/share:/usr/share".to_owned()),
            exe_dir: Some(PathBuf::from("/opt/kylver/bin")),
            ..XdgEnv::default()
        };

        assert_eq!(
            kylver_data_dirs(&env, "themes"),
            vec![
                PathBuf::from("/usr/share/kylver/themes"),
                PathBuf::from("/usr/local/share/kylver/themes"),
                PathBuf::from("/opt/kylver/share/kylver/themes"),
                PathBuf::from("/home/alice/.local/share/kylver/themes"),
            ]
        );
    }

    #[test]
    fn kylver_data_dirs_deduplicates_lexical_parent_and_trailing_slash_paths() {
        let env = XdgEnv {
            xdg_data_dirs: Some("/opt/a/sub/..:/opt/b/:/opt/a/:/opt/b/nested/..".to_owned()),
            ..XdgEnv::default()
        };

        assert_eq!(
            kylver_data_dirs(&env, "extensions"),
            vec![
                PathBuf::from("/opt/b/kylver/extensions"),
                PathBuf::from("/opt/a/kylver/extensions"),
            ]
        );
    }

    #[test]
    fn xdg_env_from_env_always_yields_non_empty_data_and_config_dirs() {
        let live = XdgEnv::from_env();
        assert!(!live.data_dirs().is_empty());
        assert!(!live.config_dirs().is_empty());
    }

    #[test]
    fn default_sync_dirs_follows_layered_precedence() {
        assert_eq!(SYSTEM_SYNC_DIR, "/usr/share/kylver/sync");
        assert_eq!(SYNC_DIR_ENV_VAR, "KYLVER_SYNC_DIR");

        let env = checkout_env();

        assert_eq!(
            default_sync_dirs_with_env(
                &env,
                Some(Path::new("/env/sync")),
                Some(Path::new("/cli/sync")),
            ),
            vec![
                PathBuf::from("/usr/share/kylver/sync"),
                PathBuf::from("/usr/local/share/kylver/sync"),
                PathBuf::from("/work/kylver-de/target/share/kylver/sync"),
                PathBuf::from("/home/alice/.local/share/kylver/sync"),
                PathBuf::from("/work/kylver-de/sync"),
                PathBuf::from("/env/sync"),
                PathBuf::from("/cli/sync"),
                PathBuf::from("/home/alice/.config/kylver/sync"),
            ]
        );

        let installed_env = XdgEnv {
            home: Some(PathBuf::from("/home/alice")),
            ..XdgEnv::default()
        };
        assert_eq!(
            default_sync_dirs_with_env(&installed_env, None, None),
            vec![
                PathBuf::from(SYSTEM_SYNC_DIR),
                PathBuf::from("/usr/local/share/kylver/sync"),
                PathBuf::from("/home/alice/.local/share/kylver/sync"),
                PathBuf::from("/home/alice/.config/kylver/sync"),
            ]
        );

        // Process-env convenience wrapper returns at least the default system data dirs.
        assert!(!default_sync_dirs().is_empty());
    }
}
