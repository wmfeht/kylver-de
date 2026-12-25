// SPDX-License-Identifier: MIT

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, ensure};
use rustix::fs::{Mode, OFlags, open};

use super::App;
use crate::session::{DemoCheck, DemoFiles};

pub(super) struct Sandbox {
    pub(super) child: Child,
    pub(super) verifies_workspace: bool,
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
        .args(["--setenv", "KYLVER_PRIVATE_APP_QA", "1"])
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

fn studio(root: &Path) -> Result<()> {
    let design = root.join("Design");
    let aurora = design.join("Aurora");
    fs::create_dir_all(&aurora)?;
    for name in [
        "Audio",
        "Brand",
        "Editorial",
        "Exports",
        "Fonts",
        "Motion",
        "Photography",
        "Print",
        "Research",
        "Shared",
        "Templates",
        "Typography",
        "Video",
        "Workshops",
        "Writing",
    ] {
        fs::create_dir(root.join(name))?;
    }
    for name in [
        "Atlas",
        "Beacon",
        "Cascade",
        "Cirrus",
        "Dune",
        "Echo",
        "Fable",
        "Fieldwork",
        "Flux",
        "Glacier",
        "Horizon",
        "Lighthouse",
        "Monochrome",
        "Nightfall",
        "Orbit",
        "Polaris",
        "Prism",
    ] {
        fs::create_dir(design.join(name))?;
    }
    for name in ["Assets", "Drafts", "Print", "Renders", "Source"] {
        fs::create_dir(aurora.join(name))?;
    }
    for name in [
        "Accessibility.csv",
        "Brand notes.md",
        "Budget.csv",
        "Colors.json",
        "Concepts.txt",
        "Copy deck.txt",
        "Credits.txt",
        "Dimensions.csv",
        "Feedback.txt",
        "Launch plan.md",
        "Milestones.csv",
        "Palette.css",
        "Release.txt",
        "Schedule.csv",
        "Spec.json",
        "Storyboards.txt",
        "Type scale.css",
    ] {
        fs::write(aurora.join(name), "")?;
    }
    fs::write(
        aurora.join("Project brief.md"),
        "# Aurora\n\nA field guide to the northern lights.\n",
    )?;
    Ok(())
}

fn demo_tree(
    command: &mut Command,
    app: &Path,
    mode: DemoFiles,
) -> Result<Option<tempfile::TempDir>> {
    if mode == DemoFiles::None {
        return Ok(None);
    }
    let root = tempfile::tempdir()?;
    let demo = root.path().join("Demo");
    fs::create_dir(&demo)?;
    command.arg("--ro-bind").arg(&demo).arg("/tmp/Demo");
    if app == Path::new("/usr/bin/firefox") {
        ensure!(
            mode == DemoFiles::ReadOnly,
            "the Firefox demo has no writable workspace"
        );
        let prefs = root.path().join("user.js");
        fs::write(&prefs, include_str!("firefox/user.js"))?;
        fs::write(demo.join("index.html"), include_str!("firefox/index.html"))?;
        fs::write(
            demo.join("pointer.html"),
            include_str!("firefox/pointer.html"),
        )?;
        command
            .args(["--dir", "/tmp/profile", "--ro-bind"])
            .arg(prefs)
            .arg("/tmp/profile/user.js");
        return Ok(Some(root));
    }
    studio(&demo.join("Studio"))?;
    let projects = demo.join("Projects");
    fs::create_dir(&projects)?;
    fs::write(demo.join("Welcome.txt"), "Welcome to Kylver!\n")?;
    fs::write(projects.join("Launch.txt"), "Launch Strata on Wayland.\n")?;
    fs::write(
        projects.join("Notes.txt"),
        "Open this file in the preview pane.\n",
    )?;
    if matches!(mode, DemoFiles::Workspace(_)) {
        command
            .arg("--overlay-src")
            .arg(&demo)
            .args(["--tmp-overlay", "/tmp/Workspace"]);
    }
    Ok(Some(root))
}

fn verify_after_exit(command: &mut Command, check: DemoCheck) {
    let mode = match check {
        DemoCheck::Create => "create",
        DemoCheck::Rename => "rename",
    };
    command.args([
        "/usr/bin/sh",
        "-c",
        r#"check=$1; shift; "$@" && exec /usr/bin/python3 -ISB -c "$check" "$0""#,
        mode,
        include_str!("verify_demo.py"),
    ]);
}

pub(super) fn launch(app: &App, display: &Path, bus: Option<&Path>) -> Result<Sandbox> {
    let mut command = base(display, bus);
    let mut demo = None;
    let mut verifies_workspace = false;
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
            demo = demo_tree(&mut command, path, *demo_files)?;
            command.arg("--");
            if let DemoFiles::Workspace(Some(check)) = demo_files {
                verify_after_exit(&mut command, *check);
                verifies_workspace = true;
            }
            command.arg(program).args(args);
        }
    }
    let child = command.spawn().context("could not launch /usr/bin/bwrap")?;
    Ok(Sandbox {
        child,
        verifies_workspace,
        _demo: demo,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_app_keeps_firefox_preferences_outside_demo_files() {
        for (app, browser) in [("/usr/bin/firefox", true), ("/app/strata", false)] {
            let mut command = Command::new("/usr/bin/bwrap");
            let root = demo_tree(&mut command, Path::new(app), DemoFiles::ReadOnly)
                .expect("demo tree")
                .expect("mounted");
            let demo = root.path().join("Demo");
            assert!(!demo.join("user.js").exists());
            assert_eq!(demo.join("index.html").is_file(), browser);
            assert_eq!(demo.join("pointer.html").is_file(), browser);
            assert_eq!(root.path().join("user.js").is_file(), browser);
            assert_eq!(demo.join("Projects/Notes.txt").is_file(), !browser);
            let brief = demo.join("Studio/Design/Aurora/Project brief.md");
            assert_eq!(brief.is_file(), !browser);
            assert_eq!(
                command.get_args().any(|arg| arg == "/tmp/profile/user.js"),
                browser
            );
        }
    }

    #[test]
    fn isolated_app_workspace_requires_regular_demo_files() {
        let mut command = Command::new("/usr/bin/bwrap");
        let path = Path::new("/app/strata");
        assert!(
            demo_tree(&mut command, path, DemoFiles::None)
                .expect("no demo")
                .is_none()
        );
        assert_eq!(command.get_args().count(), 0);
        assert!(
            demo_tree(
                &mut command,
                Path::new("/usr/bin/firefox"),
                DemoFiles::Workspace(Some(DemoCheck::Create))
            )
            .is_err()
        );
    }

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
