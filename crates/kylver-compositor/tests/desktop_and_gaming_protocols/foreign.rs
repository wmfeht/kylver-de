// SPDX-License-Identifier: MIT

//! Observe the same foreign handle through creation, metadata changes and destruction.
use super::{ForeignListObserver, ObservedForeignHandle, fixture::App};
use kylver_compositor::{BackendKind, CompositorConfig, ShellOwnershipMode, spawn_headless};
use kylver_core::Size;
use std::{
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};
use wayland_client::{Connection, EventQueue};

impl ObservedForeignHandle {
    fn has_metadata(&self, title: &str, app_id: &str) -> bool {
        self.title.as_deref() == Some(title) && self.app_id.as_deref() == Some(app_id)
    }

    fn assert_metadata(&self, title: &str, app_id: &str) {
        assert_eq!(self.title.as_deref(), Some(title));
        assert_eq!(self.app_id.as_deref(), Some(app_id));
    }
}

impl ForeignListObserver {
    fn poll_until(
        &mut self,
        queue: &mut EventQueue<Self>,
        context: &str,
        ready: impl Fn(&Self) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            queue.roundtrip(self).expect(context);
            if ready(self) {
                break;
            }
        }
    }

    fn expect_created(&mut self, queue: &mut EventQueue<Self>) -> usize {
        self.poll_until(queue, "obs create poll", |obs| {
            obs.handles.iter().any(|(_, r)| {
                r.identifier.is_some()
                    && r.has_metadata("Initial Editor", "org.kylver.Editor")
                    && r.done_count >= 1
            })
        });
        assert_eq!(self.handles.len(), 1);
        let rec = &self.handles[0].1;
        let initial_done = rec.done_count;
        rec.assert_metadata("Initial Editor", "org.kylver.Editor");
        assert!(rec.identifier.is_some());
        assert!(!rec.closed);
        initial_done
    }

    fn expect_renamed(&mut self, queue: &mut EventQueue<Self>, initial_done: usize) {
        self.poll_until(queue, "obs rename poll", |obs| {
            let rec = &obs.handles[0].1;
            rec.has_metadata("Renamed Editor", "org.kylver.EditorV2")
                && rec.done_count > initial_done
        });
        let rec = &self.handles[0].1;
        rec.assert_metadata("Renamed Editor", "org.kylver.EditorV2");
        assert!(rec.done_count > initial_done);
    }
}

pub(super) fn track_editor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("kylver-foreign-tl.sock");
    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    // 1. Connect observer binding `ext_foreign_toplevel_list_v1`.
    let obs_conn = Connection::from_socket(
        UnixStream::connect(handle.socket_path()).expect("connect observer"),
    )
    .expect("obs conn");
    let mut obs_q = obs_conn.new_event_queue::<ForeignListObserver>();
    let obs_qh = obs_q.handle();
    let _obs_reg = obs_conn.display().get_registry(&obs_qh, ());
    let mut observer = ForeignListObserver::default();
    obs_q.roundtrip(&mut observer).expect("observer registry");
    assert!(
        observer.list.is_some(),
        "unsandboxed observer must bind ext_foreign_toplevel_list_v1"
    );

    // 2. Connect app client and map a toplevel with initial title & app_id.
    let app_conn =
        Connection::from_socket(UnixStream::connect(handle.socket_path()).expect("connect app"))
            .expect("app conn");
    let mut app = App::new(app_conn);
    app.queue.roundtrip(&mut app.client).expect("app registry");
    let editor = app.titled("Initial Editor");
    editor.role.set_app_id("org.kylver.Editor".to_owned());
    editor.surface.commit();
    app.queue
        .roundtrip(&mut app.client)
        .expect("initial commit");
    app.attach_solid_shm(&editor.surface, (64, 64));
    app.queue.roundtrip(&mut app.client).expect("attach commit");

    let initial_done = observer.expect_created(&mut obs_q);
    // 3. Rename both title and app_id -> observer receives updated metadata + fresh `done`.
    editor.role.set_title("Renamed Editor".to_owned());
    editor.role.set_app_id("org.kylver.EditorV2".to_owned());
    editor.surface.commit();
    app.queue.roundtrip(&mut app.client).expect("rename commit");

    observer.expect_renamed(&mut obs_q, initial_done);
    // 4. Close/destroy toplevel -> observer receives `closed`.
    editor.destroy();
    app.queue
        .roundtrip(&mut app.client)
        .expect("destroy commit");

    let close_dl = Instant::now() + Duration::from_secs(2);
    while !observer.handles[0].1.closed && Instant::now() < close_dl {
        obs_q.roundtrip(&mut observer).expect("obs close poll");
    }
    assert!(
        observer.handles[0].1.closed,
        "observer must receive ext_foreign_toplevel_handle_v1::closed on window destroy"
    );

    handle.stop().expect("stop headless compositor");
}
