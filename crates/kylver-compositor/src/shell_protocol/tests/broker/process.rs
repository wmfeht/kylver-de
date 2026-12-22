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

const TTL: Duration = Duration::from_secs(10);

struct Shell(Child);

impl Drop for Shell {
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

    async fn until(&mut self, ready: impl Fn(&Self) -> bool) {
        tokio::time::timeout(TTL, async {
            while !ready(self) {
                self.pump();
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("shell condition timed out");
    }

    async fn launch(&mut self) -> Shell {
        let binary = PathBuf::from(
            env::var_os("KYLVER_SHELL_BIN").expect("run mise run test-panel-inspection"),
        );
        assert!(binary.is_absolute());
        let extensions = concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions");
        let (_, child) = spawn_trusted_shell_for_state(
            &self.state,
            Some(&binary),
            &["--no-watchers", "--extensions-dir", extensions],
            &[],
        )
        .expect("private shell");
        let shell = Shell(child);
        self.until(|f| f.state.shell.supports_protection() && f.bar().is_some())
            .await;
        shell
    }

    fn grant(&mut self, grant: u64) -> InspectPanel {
        let scope = InspectPanel {
            version: VERSION,
            grant: grant.try_into().expect("grant"),
            panel: self.bar().expect("bar").id.0.try_into().expect("panel"),
        };
        self.server
            .grant_panel_for_test(&self.state, scope, Instant::now() + TTL);
        scope
    }

    async fn open(&mut self, scope: InspectPanel) -> Option<SceneWatch> {
        let binary = env::current_exe().expect("test binary");
        let compositor = TrustedExecutable::sibling("kylver", Some(&binary)).expect("compositor");
        let socket = path(self.server.socket_path());
        let open = SceneWatch::open(&socket, compositor, scope, Instant::now() + TTL);
        tokio::pin!(open);
        loop {
            tokio::select! {
                biased;
                result = &mut open => return result,
                () = tokio::task::yield_now() => { self.server.poll(&mut self.state); }
            }
        }
    }
}

#[tokio::test]
#[ignore = "run mise run test-panel-inspection to build the matching shell"]
async fn panel_process_watch_is_revoked_on_shell_restart() {
    let mut fixture = Fixture::new();
    let shell = fixture.launch().await;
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
    let _replacement = fixture.launch().await;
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
