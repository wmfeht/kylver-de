// SPDX-License-Identifier: MIT

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use kylver_protocol::ipc::{CompositorSnapshot, WindowSummary};
use serde_json::{Value, json};

use super::{App, Code, Isolated, Response};

const MAX_TEXT_BYTES: usize = 4096;

struct Sandbox(Child);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) struct Application {
    sandbox: Sandbox,
    window: u64,
    submission: Receiver<Option<String>>,
    result: Option<Value>,
}

fn zenity(display: &Path, bus: Option<&Path>) -> Result<Sandbox> {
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
        .args(["--setenv", "GSK_RENDERER", "cairo"])
        .args(["--setenv", "GSETTINGS_BACKEND", "memory"])
        .args(["--setenv", "WAYLAND_DISPLAY", "wayland-0"])
        .arg("--ro-bind")
        .arg(display)
        .arg("/run/user/wayland-0");
    if let Some(bus) = bus {
        command.arg("--ro-bind").arg(bus).arg("/run/user/atspi");
        command.args([
            "--setenv",
            "GTK_A11Y",
            "atspi",
            "--setenv",
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/run/user/atspi",
            "--setenv",
            "AT_SPI_BUS_ADDRESS",
            "unix:path=/run/user/atspi",
        ]);
    } else {
        command.args(["--setenv", "GTK_A11Y", "none"]);
    }
    let child = command
        .args([
            "--",
            "/usr/bin/zenity",
            "--entry",
            "--title",
            "Kylver text input",
            "--text",
            "Submit a message",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("could not launch /usr/bin/bwrap")?;
    Ok(Sandbox(child))
}

fn submission(output: impl Read) -> Option<String> {
    let mut text = String::new();
    output
        .take((MAX_TEXT_BYTES + 2) as u64)
        .read_to_string(&mut text)
        .ok()?;
    if text.pop() != Some('\n') || text.len() > MAX_TEXT_BYTES || text.chars().any(char::is_control)
    {
        return None;
    }
    Some(text)
}

fn mapped_window(before: &[WindowSummary], after: &[WindowSummary]) -> Result<Option<u64>> {
    ensure!(
        before
            .iter()
            .all(|w| after.iter().any(|next| next.id == w.id)),
        "fixture window disappeared"
    );
    let mut new = after
        .iter()
        .filter(|w| !before.iter().any(|old| old.id == w.id));
    let Some(window) = new.next() else {
        return Ok(None);
    };
    ensure!(
        new.next().is_none() && window.app_id == "zenity",
        "unexpected application window"
    );
    Ok(Some(window.id))
}

impl Application {
    pub(super) fn start(
        session: &mut Isolated,
        app: App,
        display: &Path,
        before: &CompositorSnapshot,
        deadline: Instant,
    ) -> Result<Self> {
        ensure!(
            (1..=before.windows.len()).all(|index| {
                let expected = format!("org.kylver.Fixture{index}");
                before.windows.iter().any(|w| w.app_id == expected)
            }),
            "unexpected client in fixture"
        );
        let mut sandbox = match app {
            App::Zenity => zenity(
                display,
                session.accessibility.as_ref().map(|bus| bus.path()),
            )?,
        };
        let output = sandbox
            .0
            .stdout
            .take()
            .context("missing application output")?;
        let (tx, submission_rx) = mpsc::sync_channel(1);
        std::thread::Builder::new().spawn(move || {
            let _ = tx.send(submission(output));
        })?;
        loop {
            ensure!(Instant::now() < deadline, "application startup timed out");
            ensure!(
                sandbox.0.try_wait()?.is_none(),
                "could not start /usr/bin/zenity in Bubblewrap"
            );
            let scene = session
                .poll_snapshot(deadline)
                .map_err(|_| anyhow::anyhow!("fixture unavailable"))?;
            if let Some(window) = mapped_window(&before.windows, &scene.windows)? {
                return Ok(Self {
                    sandbox,
                    window,
                    submission: submission_rx,
                    result: None,
                });
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn window_id(&self) -> u64 {
        self.window
    }

    pub(super) fn observation(&mut self, window: String) -> Response {
        if let Some(result) = &self.result {
            return Ok(result.clone());
        }
        let running = json!({"window":window,"status":"running"});
        let Some(exit) = self.sandbox.0.try_wait().map_err(|_| Code::Unavailable)? else {
            return Ok(running);
        };
        let result = match exit.code() {
            Some(0) => match self.submission.try_recv() {
                Ok(Some(text)) => json!({"window":window,"status":"submitted","text":text}),
                Err(TryRecvError::Empty) => return Ok(running),
                _ => json!({"window":window,"status":"exited"}),
            },
            Some(1) => json!({"window":window,"status":"cancelled"}),
            _ => json!({"window":window,"status":"exited"}),
        };
        self.result = Some(result.clone());
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: u64, name: &str) -> WindowSummary {
        WindowSummary {
            id,
            app_id: name.into(),
            ..WindowSummary::default()
        }
    }

    #[test]
    fn isolated_app_binds_only_one_new_zenity_window() {
        let fixtures = [window(1, "a"), window(2, "b")];
        assert_eq!(mapped_window(&fixtures, &fixtures).expect("mapped"), None);
        let mut mapped = fixtures.to_vec();
        mapped.push(window(3, "wrong"));
        assert!(mapped_window(&fixtures, &mapped).is_err());
        mapped[2] = window(3, "zenity");
        assert_eq!(mapped_window(&fixtures, &mapped).expect("mapped"), Some(3));
        assert!(mapped_window(&fixtures, &mapped[1..]).is_err());
        mapped.push(window(4, "zenity"));
        assert!(mapped_window(&fixtures, &mapped).is_err());
    }

    #[test]
    fn isolated_app_reports_only_complete_bounded_single_line_submissions() {
        assert_eq!(submission(&b" Hi!  \n"[..]), Some(" Hi!  ".into()));
        assert_eq!(submission(&b"\n"[..]), Some(String::new()));
        assert_eq!(submission(&b"incomplete"[..]), None);
        assert_eq!(submission(&b"two\nlines\n"[..]), None);
        let max = "a".repeat(MAX_TEXT_BYTES);
        assert_eq!(submission(format!("{max}\n").as_bytes()), Some(max.clone()));
        assert_eq!(submission(format!("{max}b\n").as_bytes()), None);
    }
}
