// SPDX-License-Identifier: MIT

//! Extension search paths in override, installation and development order.

use std::path::{Path, PathBuf};

/// Discovers the bundled Kylver extensions directory using the canonical lookup order:
///
/// 1. `KYLVER_EXTENSIONS_DIR` environment variable
/// 2. `<exe_dir>/../share/kylver/extensions`
/// 3. `$XDG_DATA_HOME/kylver/extensions` (`~/.local/share/kylver/extensions`)
/// 4. `$XDG_DATA_DIRS` (`<dir>/kylver/extensions`, e.g. `/usr/local/share/kylver/extensions`,
///    `/usr/share/kylver/extensions`)
/// 5. `./extensions`
/// 6. `<exe_dir>/../../extensions`
#[must_use]
pub fn discover_bundled_extensions_dir() -> Option<PathBuf> {
    let env = kylver_tokens::XdgEnv::from_env();
    let env_override = std::env::var_os("KYLVER_EXTENSIONS_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    discover_bundled_extensions_dir_with(&env, env_override.as_deref())
}

/// Deterministic helper backing [`discover_bundled_extensions_dir`] for isolated unit tests.
#[must_use]
pub fn discover_bundled_extensions_dir_with(
    env: &kylver_tokens::XdgEnv,
    env_override: Option<&Path>,
) -> Option<PathBuf> {
    let exe = env.exe_dir.as_deref().filter(|p| !p.as_os_str().is_empty());
    let cwd = env.cwd.as_deref().filter(|p| !p.as_os_str().is_empty());
    let system_dirs = env.data_dirs().into_iter().map(|root| {
        root.join(kylver_tokens::SYSTEM_DATA_SUBDIR)
            .join("extensions")
    });
    let candidates = env_override
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .into_iter()
        .chain(exe.map(|dir| dir.join("../share/kylver/extensions")))
        .chain(env.kylver_data_home_dir().map(|dir| dir.join("extensions")))
        .chain(system_dirs)
        .chain(cwd.map(|dir| dir.join("extensions")))
        .chain(exe.map(|dir| dir.join("../../extensions")));
    let mut unique = Vec::new();
    for path in candidates {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique.into_iter().find(|path| path.is_dir())
}

/// Discovers the per-user Kylver extensions directory (`$XDG_CONFIG_HOME/kylver/extensions` or
/// `~/.config/kylver/extensions`).
#[must_use]
pub fn discover_user_extensions_dir() -> Option<PathBuf> {
    kylver_tokens::XdgEnv::from_env()
        .kylver_config_dir()
        .map(|dir| dir.join("extensions"))
}

/// Deterministic helper backing [`discover_user_extensions_dir`] for isolated unit tests.
#[must_use]
pub fn discover_user_extensions_dir_with(
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let env = kylver_tokens::XdgEnv {
        home: home.map(Path::to_path_buf),
        xdg_config_home: xdg_config_home.map(Path::to_path_buf),
        ..kylver_tokens::XdgEnv::default()
    };
    env.kylver_config_dir().map(|dir| dir.join("extensions"))
}
