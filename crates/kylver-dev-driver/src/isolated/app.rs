// SPDX-License-Identifier: MIT

mod sandbox;

use std::io::Read;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use kylver_protocol::ipc::{CompositorSnapshot, WindowSummary};
use serde_json::{Value, json};

use super::{App, Code, Isolated, Response};
use sandbox::Sandbox;

const MAX_TEXT_BYTES: usize = 4096;

pub(super) struct Application {
    sandbox: Sandbox,
    window: u64,
    submission: Option<Receiver<Option<String>>>,
    result: Option<Value>,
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

fn mapped_window(
    app: &App,
    before: &[WindowSummary],
    after: &[WindowSummary],
) -> Result<Option<u64>> {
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
        new.next().is_none() && (!matches!(app, App::Zenity) || window.app_id == "zenity"),
        "unexpected application window"
    );
    Ok(Some(window.id))
}

fn window_title(windows: &[WindowSummary], id: u64) -> Option<String> {
    let mut matching = windows.iter().filter(|w| w.id == id);
    let window = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    Some(
        window
            .title
            .chars()
            .filter(|ch| !ch.is_control())
            .take(256)
            .collect(),
    )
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
        let bus = session.accessibility.as_ref().map(|bus| bus.path());
        let mut sandbox = sandbox::launch(&app, display, bus)?;
        let submission_rx = if let Some(output) = sandbox.child.stdout.take() {
            let (tx, rx) = mpsc::sync_channel(1);
            std::thread::Builder::new().spawn(move || {
                let _ = tx.send(submission(output));
            })?;
            Some(rx)
        } else {
            None
        };
        loop {
            ensure!(Instant::now() < deadline, "application startup timed out");
            ensure!(
                sandbox.child.try_wait()?.is_none(),
                "application exited before mapping in Bubblewrap"
            );
            let scene = session
                .poll_snapshot(deadline)
                .map_err(|_| anyhow::anyhow!("fixture unavailable"))?;
            if let Some(window) = mapped_window(&app, &before.windows, &scene.windows)? {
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

    pub(super) fn observation(&mut self, window: String, windows: &[WindowSummary]) -> Response {
        if let Some(result) = &self.result {
            return Ok(result.clone());
        }
        let mut running = json!({"window":window,"status":"running"});
        let Some(exit) = self
            .sandbox
            .child
            .try_wait()
            .map_err(|_| Code::Unavailable)?
        else {
            if self.submission.is_none()
                && let Some(title) = window_title(windows, self.window)
            {
                running["title"] = title.into();
            }
            return Ok(running);
        };
        let result = match (&self.submission, exit.code()) {
            (None, _) if self.sandbox.verifies_workspace => {
                json!({"window":window,"status":"exited","workspace_verified":exit.success()})
            }
            (Some(receiver), Some(0)) => match receiver.try_recv() {
                Ok(Some(text)) => json!({"window":window,"status":"submitted","text":text}),
                Err(TryRecvError::Empty) => return Ok(running),
                _ => json!({"window":window,"status":"exited"}),
            },
            (Some(_), Some(1)) => json!({"window":window,"status":"cancelled"}),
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
        assert_eq!(
            mapped_window(&App::Zenity, &fixtures, &fixtures).expect("mapped"),
            None
        );
        let mut mapped = fixtures.to_vec();
        mapped.push(window(3, "wrong"));
        assert!(mapped_window(&App::Zenity, &fixtures, &mapped).is_err());
        mapped[2] = window(3, "zenity");
        assert_eq!(
            mapped_window(&App::Zenity, &fixtures, &mapped).expect("mapped"),
            Some(3)
        );
        assert!(mapped_window(&App::Zenity, &fixtures, &mapped[1..]).is_err());
        mapped.push(window(4, "zenity"));
        assert!(mapped_window(&App::Zenity, &fixtures, &mapped).is_err());
    }

    #[test]
    fn isolated_app_executable_binds_by_new_window_id_not_app_id() {
        let app = App::Executable {
            path: "/opt/strata".into(),
            args: Vec::new(),
            demo_files: crate::session::DemoFiles::None,
        };
        let windows = [
            window(1, "a"),
            window(2, "b"),
            window(3, "strata"),
            window(4, "strata"),
        ];
        let fixtures = &windows[..2];
        assert_eq!(
            mapped_window(&app, fixtures, &windows[..3]).expect("mapped"),
            Some(3)
        );
        assert!(mapped_window(&app, fixtures, &windows).is_err());
        assert!(mapped_window(&app, fixtures, &windows[1..3]).is_err());
    }

    #[test]
    fn isolated_app_title_is_bounded_and_requires_a_unique_window() {
        let mut target = window(2, "strata");
        target.title = format!("A\nB\0{}", "é".repeat(512));
        let windows = [window(1, "fixture"), target.clone(), target];
        let title = window_title(&windows[..2], 2).expect("present");
        assert_eq!(title, format!("AB{}", "é".repeat(254)));
        assert!(window_title(&windows, 2).is_none());
        assert!(window_title(&windows, 3).is_none());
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
