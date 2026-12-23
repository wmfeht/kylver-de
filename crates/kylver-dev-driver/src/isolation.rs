// SPDX-License-Identifier: MIT

use std::env;
use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::process::Command;

use anyhow::{Result, ensure};

const PRIVATE_HOME: &str = "KYLVER_DRIVER_PRIVATE_HOME";
const DIRECTORIES: [(&str, &str); 5] = [
    ("XDG_RUNTIME_DIR", "runtime"),
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
    ("XDG_STATE_HOME", "state"),
];

pub(crate) fn private_directory(path: &std::path::Path) -> Result<()> {
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == rustix::process::getuid().as_raw()
            && metadata.mode() & 0o777 == 0o700,
        "expected a private directory"
    );
    Ok(())
}

pub fn run(worker: impl FnOnce() -> Result<()>) -> Result<()> {
    if let Some(root) = env::var_os(PRIVATE_HOME) {
        let root = std::path::PathBuf::from(root);
        ensure!(
            env::var_os("HOME").as_deref() == Some(root.as_os_str()),
            "invalid worker home"
        );
        private_directory(&root)?;
        for (key, dir) in DIRECTORIES {
            private_directory(&root.join(dir))?;
            ensure!(
                env::var_os(key).as_deref() == Some(root.join(dir).as_os_str()),
                "invalid worker directory"
            );
        }
        for key in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "WAYLAND_SOCKET",
            "KYLVER_SOCKET",
            "KYLVER_BROKER_SOCKET",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            ensure!(env::var_os(key).is_none(), "ambient desktop in worker");
        }
        return worker();
    }
    let home = tempfile::Builder::new()
        .prefix("kylver-driver-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let mut child = Command::new(env::current_exe()?);
    child
        .args(env::args_os().skip(1))
        .env_clear()
        .env(PRIVATE_HOME, home.path())
        .env("HOME", home.path())
        .env("NO_AT_BRIDGE", "1")
        .env("LANG", "C.UTF-8");
    for (key, dir) in DIRECTORIES {
        let path = home.path().join(dir);
        DirBuilder::new().mode(0o700).create(&path)?;
        child.env(key, path);
    }
    let status = child.status()?;
    ensure!(status.success(), "driver exited with {status}");
    Ok(())
}
