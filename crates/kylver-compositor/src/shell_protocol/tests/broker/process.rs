// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::process::Child;
use std::time::Instant;

use kylver_broker::scene::SceneWatch;
use kylver_protocol::ipc::broker::{
    TrustedExecutable,
    scene::{InspectPanel, VERSION, path},
};
use smithay::reexports::wayland_server::{Display, Resource};

use super::*;
use crate::shell_protocol::{ShellPanelRecord, spawn_trusted_shell_for_state};

#[cfg(debug_assertions)]
mod consent;
mod queries;

const BUNDLED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions");
const TTL: Duration = Duration::from_secs(30);

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Fixture {
    display: Display<KylverState>,
    state: KylverState,
    server: IpcServer,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let (dir, display, state, ..) = make_hdr_state("panel-process");
        let server = trusted_server(dir.path());
        Self {
            display,
            state,
            server,
            _dir: dir,
        }
    }

    fn bar(&self) -> Option<&ShellPanelRecord> {
        self.state.shell.panels().find(|p| {
            p.panel_key == "bar:DP-1"
                && p.visible
                && p.ring_layout.is_some()
                && p.last_frame_seq.is_some()
        })
    }

    fn pump(&mut self) {
        self.display
            .dispatch_clients(&mut self.state)
            .expect("dispatch");
        self.server.poll(&mut self.state);
        self.display.flush_clients().expect("flush");
    }

    async fn until(&mut self, mut ready: impl FnMut(&Self) -> bool) {
        tokio::time::timeout(TTL, async {
            while !ready(self) {
                self.pump();
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("shell condition timed out");
    }

    async fn launch(&mut self, extensions: &str) -> Process {
        let binary = PathBuf::from(
            env::var_os("KYLVER_SHELL_BIN").expect("run mise run test-panel-inspection"),
        );
        assert!(binary.is_absolute());
        let (_, child) = spawn_trusted_shell_for_state(
            &self.state,
            Some(&binary),
            &["--no-watchers", "--extensions-dir", extensions],
            &[],
        )
        .expect("private shell");
        let shell = Process(child);
        self.wait_for_settled_bar().await;
        shell
    }

    async fn wait_for_settled_bar(&mut self) {
        // The first bar frame precedes the geometry changes from initial panel configures.
        let mut last = None;
        let mut since = Instant::now();
        self.until(|f| {
            let current = f
                .bar()
                .filter(|bar| {
                    f.state.shell.supports_protection()
                        && bar.pending_commit.is_none()
                        && !bar.wants_next_frame
                        && bar.last_frame_seq.is_some_and(|seq| seq > 1)
                })
                .map(|bar| {
                    (
                        f.state.structural_revision,
                        bar.id,
                        bar.last_frame_seq,
                        bar.effective_output_id(),
                        bar.geometry,
                    )
                });
            if last != current {
                last = current;
                since = Instant::now();
            }
            current.is_some() && since.elapsed() >= Duration::from_millis(30)
        })
        .await;
    }

    fn scope(&self, grant: u64) -> InspectPanel {
        InspectPanel {
            version: VERSION,
            grant: grant.try_into().expect("grant"),
            panel: self.bar().expect("bar").id.0.try_into().expect("panel"),
        }
    }

    fn grant(&mut self, grant: u64) -> InspectPanel {
        let scope = self.scope(grant);
        self.server
            .grant_panel_for_test(&self.state, scope, Instant::now() + TTL);
        scope
    }

    async fn open(&mut self, scope: InspectPanel) -> Option<SceneWatch> {
        let socket = path(self.server.socket_path());
        self.drive(SceneWatch::open(
            &socket,
            compositor(),
            scope,
            Instant::now() + TTL,
        ))
        .await
    }

    async fn drive<T>(&mut self, operation: impl Future<Output = T>) -> T {
        tokio::pin!(operation);
        loop {
            tokio::select! {
                biased;
                result = &mut operation => return result,
                () = tokio::task::yield_now() => self.pump(),
            }
        }
    }
}

fn compositor() -> TrustedExecutable {
    let binary = env::current_exe().expect("test binary");
    TrustedExecutable::sibling("kylver", Some(&binary)).expect("compositor")
}

#[tokio::test]
#[ignore = "run mise run test-panel-inspection to build the matching shell"]
async fn panel_process_watch_is_revoked_on_shell_restart() {
    let mut fixture = Fixture::new();
    let shell = fixture.launch(BUNDLED).await;
    let issued = Instant::now();
    let scope = fixture.grant(1);
    let watch = fixture.open(scope).await.expect("first scene");
    let scene = *watch.current().expect("live");
    let bar = fixture.bar().expect("bar");
    assert_eq!(scene.last_frame_seq, bar.last_frame_seq);
    assert_eq!(scene.wl_surface_id, bar.surface.id().protocol_id());
    assert_eq!(
        scene.shell_generation,
        fixture.state.shell.manager_connect_seq()
    );

    drop(shell);
    fixture.until(|f| !f.state.shell.is_connected()).await;
    assert!(issued.elapsed() < TTL);
    assert!(watch.current().is_none());
    let _replacement = fixture.launch(BUNDLED).await;
    assert_ne!(
        fixture.state.shell.manager_connect_seq(),
        scene.shell_generation
    );
    assert!(fixture.open(scope).await.is_none());
    let fresh = fixture.grant(2);
    let next = fixture.open(fresh).await.expect("new scene");
    assert_eq!(
        next.current().expect("live").shell_generation,
        fixture.state.shell.manager_connect_seq()
    );
}
