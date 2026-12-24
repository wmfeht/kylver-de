// SPDX-License-Identifier: MIT

use std::env;
use std::ffi::OsString;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};

#[cfg(test)]
pub(crate) const SCRUBBED_ENV_KEYS: [&str; 8] = [
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "WAYLAND_SOCKET",
    "KYLVER_SOCKET",
    "KYLVER_AUTOMATION_SOCKET",
    "KYLVER_BROKER_SOCKET",
    "DBUS_SESSION_BUS_ADDRESS",
];

const XDG_DIRS: [(&str, &str); 5] = [
    ("XDG_RUNTIME_DIR", "runtime"),
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
    ("XDG_STATE_HOME", "state"),
];

pub(crate) const PRIVATE_DISPLAY_NAME: &str = "kylver-fixture";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParentDisplay {
    pub(crate) wayland_display: Option<OsString>,
    pub(crate) display: Option<OsString>,
    pub(crate) xauthority: Option<OsString>,
}

impl ParentDisplay {
    pub(crate) fn from_env() -> Option<Self> {
        let parent_runtime = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let wayland_display = env::var_os("WAYLAND_DISPLAY")
            .filter(|v| !v.is_empty())
            .and_then(|raw| resolve_wayland_display(raw, parent_runtime.as_deref()))
            .filter(|resolved| is_unix_socket(Path::new(resolved)));
        let display = env::var_os("DISPLAY").filter(|v| !v.is_empty());
        let xauthority = display
            .as_ref()
            .and_then(|_| env::var_os("XAUTHORITY").filter(|v| !v.is_empty()));
        if wayland_display.is_none() && display.is_none() {
            return None;
        }
        Some(Self {
            wayland_display,
            display,
            xauthority,
        })
    }

    #[cfg(test)]
    pub(crate) fn resolve_wayland(
        raw: OsString,
        parent_runtime: Option<&Path>,
    ) -> Option<OsString> {
        resolve_wayland_display(raw, parent_runtime)
    }
}

pub(crate) fn is_unix_socket(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_socket())
}

fn resolve_wayland_display(raw: OsString, parent_runtime: Option<&Path>) -> Option<OsString> {
    if raw.is_empty() {
        return None;
    }
    let candidate = Path::new(&raw);
    if candidate.is_absolute() {
        return Some(raw);
    }
    let mut components = candidate.components();
    let single_normal =
        matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none();
    if !single_normal {
        return None;
    }
    match parent_runtime {
        Some(runtime) if runtime.is_absolute() => Some(runtime.join(candidate).into_os_string()),
        _ => None,
    }
}

pub(crate) fn resolve_private_parent(xdg_runtime_dir: Option<&Path>) -> PathBuf {
    xdg_runtime_dir
        .filter(|p| p.is_absolute() && p.is_dir())
        .map_or_else(env::temp_dir, Path::to_path_buf)
}

pub(crate) struct PrivateDirs {
    _root: tempfile::TempDir,
    pub(crate) home: PathBuf,
    pub(crate) runtime: PathBuf,
    pub(crate) control_socket: PathBuf,
    pub(crate) display_path: PathBuf,
    pub(crate) broker_socket: PathBuf,
    pub(crate) ready_file: PathBuf,
}

impl PrivateDirs {
    pub(crate) fn create() -> Result<Self> {
        let xdg = env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let parent = resolve_private_parent(xdg.as_deref());
        Self::create_in(&parent)
    }

    pub(crate) fn create_in(parent: &Path) -> Result<Self> {
        ensure!(
            parent.is_absolute(),
            "private host runtime parent must be absolute"
        );
        let root = tempfile::Builder::new()
            .prefix("private-host-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(parent)?;
        let home = root.path().to_path_buf();
        for (_, subdir) in XDG_DIRS {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(home.join(subdir))?;
        }
        let runtime = home.join("runtime");
        let control_socket = runtime.join("control.sock");
        let display_path = runtime.join(PRIVATE_DISPLAY_NAME);
        let broker_socket = runtime.join("kylver-broker.sock");
        let ready_file = runtime.join("ready");
        Ok(Self {
            _root: root,
            home,
            runtime,
            control_socket,
            display_path,
            broker_socket,
            ready_file,
        })
    }

    pub(crate) fn socket_paths(&self) -> Vec<PathBuf> {
        let mut broker_ready = self.control_socket.as_os_str().to_owned();
        broker_ready.push(".broker");
        let mut broker_scene = broker_ready.clone();
        broker_scene.push(".scene");
        vec![
            self.control_socket.clone(),
            self.display_path.clone(),
            self.broker_socket.clone(),
            self.ready_file.clone(),
            PathBuf::from(broker_ready),
            PathBuf::from(broker_scene),
        ]
    }

    pub(crate) fn remove_runtime_files(&self) {
        for path in self.socket_paths() {
            let _ = std::fs::remove_file(path);
        }
    }

    pub(crate) fn base_env(&self) -> Vec<(OsString, OsString)> {
        let mut vars = vec![
            (OsString::from("HOME"), self.home.clone().into_os_string()),
            (OsString::from("LANG"), OsString::from("C.UTF-8")),
            (OsString::from("NO_AT_BRIDGE"), OsString::from("1")),
            (
                OsString::from("PATH"),
                env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin")),
            ),
        ];
        for (key, subdir) in XDG_DIRS {
            vars.push((OsString::from(key), self.home.join(subdir).into_os_string()));
        }
        vars
    }
}

pub(crate) fn nested_compositor_env(
    dirs: &PrivateDirs,
    parent: &ParentDisplay,
) -> Result<Vec<(OsString, OsString)>> {
    ensure!(
        parent.wayland_display.is_some() || parent.display.is_some(),
        "nested compositor requires a parent WAYLAND_DISPLAY or DISPLAY"
    );
    let mut vars = dirs.base_env();
    if let Some(wayland) = &parent.wayland_display {
        vars.push((OsString::from("WAYLAND_DISPLAY"), wayland.clone()));
    }
    if let Some(display) = &parent.display {
        vars.push((OsString::from("DISPLAY"), display.clone()));
        if let Some(xauth) = &parent.xauthority {
            vars.push((OsString::from("XAUTHORITY"), xauth.clone()));
        }
    }
    Ok(vars)
}

pub(crate) fn shell_env(
    dirs: &PrivateDirs,
    private_display_name: &str,
) -> Vec<(OsString, OsString)> {
    let mut vars = dirs.base_env();
    vars.push((
        OsString::from("WAYLAND_DISPLAY"),
        OsString::from(private_display_name),
    ));
    vars
}

pub(crate) fn broker_env(dirs: &PrivateDirs) -> Vec<(OsString, OsString)> {
    dirs.base_env()
}

#[cfg(test)]
pub(crate) fn app_env(dirs: &PrivateDirs, private_display_name: &str) -> Vec<(OsString, OsString)> {
    shell_env(dirs, private_display_name)
}

pub(crate) fn apply_clean_env(cmd: &mut Command, vars: &[(OsString, OsString)]) {
    cmd.env_clear();
    for (key, value) in vars {
        cmd.env(key, value);
    }
}

pub(crate) fn sibling_binary(name: &str) -> Result<PathBuf> {
    let exe = env::current_exe().context("missing driver executable path")?;
    let candidate = exe.with_file_name(name);
    ensure!(
        candidate.is_file(),
        "missing sibling executable {name} at {}",
        candidate.display()
    );
    Ok(candidate)
}
