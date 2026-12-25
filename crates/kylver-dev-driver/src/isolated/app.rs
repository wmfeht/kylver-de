// SPDX-License-Identifier: MIT

mod dialog;
mod listener;
mod sandbox;

use std::io::Read;
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use kylver_protocol::ipc::{CompositorSnapshot, WindowSummary};
use serde_json::{Value, json};

use super::{App, Code, Isolated, Response, accessibility::Bus};
pub(super) use dialog::{Dialog, DialogChain};
use listener::Listener;
use sandbox::Sandbox;

const MAX_TEXT_BYTES: usize = 4096;

pub(super) struct Application {
    sandbox: Sandbox,
    window: u64,
    listener: Option<Listener>,
    pub(super) bus: Option<Bus>,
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

impl Isolated {
    pub(super) fn start_applications(
        &mut self,
        apps: Vec<App>,
        display: &Path,
        mut scene: CompositorSnapshot,
        deadline: Instant,
    ) -> Result<()> {
        ensure!(
            (1..=scene.windows.len()).all(|index| {
                let expected = format!("org.kylver.Fixture{index}");
                scene.windows.iter().any(|w| w.app_id == expected)
            }),
            "unexpected client in fixture"
        );
        self.fixtures = scene.windows.iter().map(|w| w.id).collect();
        let group = apps.len() > 1;
        for (index, app) in apps.into_iter().enumerate() {
            let slot = group.then_some(index + 1);
            let (application, after) =
                Application::start(self, app, display, &scene, slot, deadline)?;
            self.apps.push(application);
            scene = after;
        }
        Ok(())
    }

    pub(super) fn application(
        &mut self,
        scene: &CompositorSnapshot,
        window: u64,
    ) -> Result<&Application, Code> {
        self.application_before(scene, window, Instant::now() + Duration::from_secs(2))
    }

    pub(super) fn application_before(
        &mut self,
        scene: &CompositorSnapshot,
        window: u64,
        deadline: Instant,
    ) -> Result<&Application, Code> {
        if !self.apps.iter().any(|a| a.window == window)
            && !scene
                .windows
                .iter()
                .any(|w| w.id == window && w.modal_parent.is_some())
        {
            return Err(Code::Denied);
        }
        let dialog = self.check_group(scene, deadline)?;
        self.bound_application(scene, window, dialog.as_ref(), deadline)
    }

    pub(super) fn bound_application(
        &mut self,
        scene: &CompositorSnapshot,
        window: u64,
        dialog: Option<&DialogChain>,
        deadline: Instant,
    ) -> Result<&Application, Code> {
        if let Some(dialog) = dialog {
            if dialog.blocks(window) {
                return Err(Code::Blocked);
            }
            if window == dialog.leaf {
                return self
                    .apps
                    .iter()
                    .find(|a| a.window == dialog.root)
                    .ok_or(Code::Denied);
            }
        }
        let index = self.app_index(window)?;
        if let Some(listener) = &self.apps[index].listener {
            if !scene.windows.iter().any(|w| w.id == window) {
                return Err(Code::StaleTarget);
            }
            self.verify_slot(window, listener.slot, deadline)?;
            self.apps[index].require_running()?;
        }
        Ok(&self.apps[index])
    }

    fn app_index(&self, window: u64) -> Result<usize, Code> {
        self.apps
            .iter()
            .position(|app| app.window == window)
            .ok_or(Code::Denied)
    }

    pub(super) fn check_group(
        &mut self,
        scene: &CompositorSnapshot,
        deadline: Instant,
    ) -> Result<Option<DialogChain>, Code> {
        if self.apps.len() < 2 {
            return Ok(None);
        }
        let dialog = dialog::resolve(&scene.windows, &self.fixtures, |id| {
            self.apps.iter().any(|app| app.window == id)
        })?;
        if let Some(dialog) = &dialog {
            let index = self.app_index(dialog.root)?;
            let slot = self.apps[index].listener.as_ref().ok_or(Code::Denied)?.slot;
            for &edge in &dialog.edges {
                self.verify_dialog(edge, slot, deadline)?;
            }
            self.apps[index].require_running()?;
        }
        Ok(dialog)
    }
}

impl Application {
    fn require_running(&mut self) -> Result<(), Code> {
        match self
            .sandbox
            .child
            .try_wait()
            .map_err(|_| Code::Unavailable)?
        {
            None => Ok(()),
            Some(_) => Err(Code::StaleTarget),
        }
    }

    fn start(
        session: &mut Isolated,
        app: App,
        display: &Path,
        before: &CompositorSnapshot,
        slot: Option<usize>,
        deadline: Instant,
    ) -> Result<(Self, CompositorSnapshot)> {
        let root = session.runtime.path();
        let dir = if let Some(index) = slot {
            let dir = root.join(index.to_string());
            std::fs::create_dir(&dir)?;
            dir
        } else {
            root.to_owned()
        };
        let listener = slot
            .map(|n| Listener::start(display, &dir, n, deadline))
            .transpose()?;
        let display = listener.as_ref().map_or(display, |l| l.path.as_path());
        let bus = session
            .require("inspect")
            .ok()
            .and_then(|()| Bus::start(&dir).ok());
        let mut sandbox = sandbox::launch(&app, display, bus.as_ref().map(Bus::path))?;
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
                if let Some(slot) = slot {
                    session
                        .verify_slot(window, slot, deadline)
                        .map_err(|_| anyhow::anyhow!("unverified application window"))?;
                }
                return Ok((
                    Self {
                        sandbox,
                        listener,
                        bus,
                        window,
                        submission: submission_rx,
                        result: None,
                    },
                    scene,
                ));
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
