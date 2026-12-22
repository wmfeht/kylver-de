// SPDX-License-Identifier: MIT

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, ensure};
use rustix::fs::{Mode, OFlags, open};

use super::App;

pub(super) struct Sandbox {
    pub(super) child: Child,
    _demo: Option<tempfile::TempDir>,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn base(display: &Path, bus: Option<&Path>) -> Command {
    let mut command = Command::new("/usr/bin/bwrap");
    command
        .env_clear()
        .current_dir("/")
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--die-with-parent",
            "--new-session",
            "--clearenv",
        ])
        .args(["--ro-bind", "/usr", "/usr"])
        .args(["--ro-bind-try", "/etc/fonts", "/etc/fonts"])
        .args([
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
        ])
        .args(["--symlink", "usr/bin", "/bin"])
        .args(["--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp"])
        .args(["--chdir", "/tmp", "--perms", "0700", "--dir", "/run/user"])
        .args(["--setenv", "HOME", "/tmp", "--setenv", "PATH", "/usr/bin"])
        .args(["--setenv", "LANG", "C.UTF-8"])
        .args(["--setenv", "XDG_RUNTIME_DIR", "/run/user"])
        .args(["--setenv", "GDK_BACKEND", "wayland"])
        .args(["--setenv", "MOZ_ENABLE_WAYLAND", "1"])
        .args(["--setenv", "GSK_RENDERER", "cairo"])
        .args(["--setenv", "RUNE_CPU_FIRST", "only"])
        .args(["--setenv", "LIBGL_ALWAYS_SOFTWARE", "1"])
        .args(["--setenv", "GSETTINGS_BACKEND", "memory"])
        .args(["--setenv", "WAYLAND_DISPLAY", "wayland-0"])
        .arg("--ro-bind")
        .arg(display)
        .arg("/run/user/wayland-0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(bus) = bus {
        command
            .arg("--ro-bind")
            .arg(bus)
            .arg("/run/user/atspi")
            .args(["--setenv", "GTK_A11Y", "atspi"])
            .args([
                "--setenv",
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/run/user/atspi",
            ])
            .args([
                "--setenv",
                "AT_SPI_BUS_ADDRESS",
                "unix:path=/run/user/atspi",
            ]);
    } else {
        command.args(["--setenv", "GTK_A11Y", "none"]);
    }
    command
}

fn executable(command: &mut Command, path: &Path) -> Result<PathBuf> {
    ensure!(path.is_absolute(), "expected an absolute application path");
    let path = path
        .canonicalize()
        .context("cannot resolve application path")?;
    let file = File::from(open(&path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?);
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        "expected an executable file"
    );
    if path.starts_with("/usr") {
        return Ok(path);
    }
    // Pin the exact file we checked, without sharing its parent directory.
    let name = path.file_name().context("missing executable name")?;
    let dest = Path::new("/app").join(name);
    command.stdin(file).args(["--ro-bind-fd", "0"]).arg(&dest);
    Ok(dest)
}

fn demo_tree() -> Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    let projects = root.path().join("Projects");
    fs::create_dir(&projects)?;
    fs::write(root.path().join("Welcome.txt"), "Welcome to Kylver!\n")?;
    fs::write(projects.join("Launch.txt"), "Launch Strata on Wayland.\n")?;
    fs::write(
        projects.join("Notes.txt"),
        "Open this file in the preview pane.\n",
    )?;
    Ok(root)
}

pub(super) fn launch(app: &App, display: &Path, bus: Option<&Path>) -> Result<Sandbox> {
    let mut command = base(display, bus);
    let mut demo = None;
    match app {
        App::Zenity => {
            command.stdout(Stdio::piped()).args([
                "--",
                "/usr/bin/zenity",
                "--entry",
                "--title",
                "Kylver text input",
                "--text",
                "Submit a message",
            ]);
        }
        App::Executable {
            path,
            args,
            demo_files,
        } => {
            let program = executable(&mut command, path)?;
            if *demo_files {
                let files = demo_tree()?;
                command.arg("--ro-bind").arg(files.path()).arg("/tmp/Demo");
                demo = Some(files);
            }
            command.arg("--").arg(program).args(args);
        }
    }
    let child = command.spawn().context("could not launch /usr/bin/bwrap")?;
    Ok(Sandbox { child, _demo: demo })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_app_refuses_directories_and_non_executables() {
        let root = tempfile::tempdir().expect("directory");
        let file = root.path().join("document");
        fs::write(&file, "contents").expect("document");
        let mut command = Command::new("/usr/bin/bwrap");
        for path in [root.path(), file.as_path(), Path::new("relative")] {
            assert!(executable(&mut command, path).is_err());
        }
    }
}
