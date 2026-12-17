// SPDX-License-Identifier: MIT

use super::*;
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::reexports::wayland_protocols::ext::{
    foreign_toplevel_list::v1::client::{
        ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
        ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
    },
    image_capture_source::v1::client::{
        ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
        ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1,
        ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
        ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
    },
};
use std::os::fd::AsFd;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_callback,
    wl_pointer::WlPointer,
    wl_shm::{Format, WlShm},
    wl_shm_pool::WlShmPool,
};

delegate_noop!(DesktopProtoClient: ignore WlBuffer);
delegate_noop!(DesktopProtoClient: ignore WlPointer);
delegate_noop!(DesktopProtoClient: ignore WlShm);
delegate_noop!(DesktopProtoClient: ignore WlShmPool);
delegate_noop!(DesktopProtoClient: ignore ExtForeignToplevelImageCaptureSourceManagerV1);
delegate_noop!(DesktopProtoClient: ignore ExtImageCaptureSourceV1);
delegate_noop!(DesktopProtoClient: ignore ExtImageCopyCaptureManagerV1);
delegate_noop!(DesktopProtoClient: ignore ExtImageCopyCaptureSessionV1);
delegate_noop!(DesktopProtoClient: ignore ExtImageCopyCaptureCursorSessionV1);
desktop_event!(wl_callback::WlCallback, usize => frame_done);
desktop_event!(ExtForeignToplevelListV1, () => foreign_toplevel;
    wayland_client::event_created_child!(DesktopProtoClient, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
);
desktop_event!(ExtForeignToplevelHandleV1, () => foreign_title);

#[derive(Default)]
pub(super) struct FrameEvents {
    done: [usize; 2],
    handles: Vec<(ExtForeignToplevelHandleV1, String)>,
}

impl DesktopProtoClient {
    fn frame_done(&mut self, _: &wl_callback::WlCallback, event: wl_callback::Event, slot: &usize) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            self.frames.done[*slot] += 1;
        }
    }

    fn foreign_toplevel(
        &mut self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        (): &(),
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            self.frames.handles.push((toplevel, String::new()));
        }
    }

    fn foreign_title(
        &mut self,
        proxy: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        (): &(),
    ) {
        if let ext_foreign_toplevel_handle_v1::Event::Title { title } = event
            && let Some((_, name)) = self
                .frames
                .handles
                .iter_mut()
                .find(|(handle, _)| handle == proxy)
        {
            *name = title;
        }
    }
}

pub(super) fn square_buffer(client: &DesktopClient, side: i32) -> WlBuffer {
    let shm = client.bind::<WlShm>(1);
    let qh = client.queue.handle();
    let memfd = memfd_create(c"kylver-commit-test", MemfdFlags::CLOEXEC).expect("memfd_create");
    let file = std::fs::File::from(memfd);
    let len = side * side * 4;
    file.set_len(len.try_into().expect("positive size"))
        .expect("set_len");
    let pool = shm.create_pool(file.as_fd(), len, &qh, ());
    pool.create_buffer(0, side, side, side * 4, Format::Argb8888, &qh, ())
}

fn hide_workspace(state: &mut KylverState) {
    state.dispatch(Action::SwitchWorkspace(2));
    let _ = state
        .reconciler
        .reconcile_with_animations(&state.core, 1.0, false);
    assert!(!state.reconciler.is_workspace_sliding());
}

#[test]
fn commit_filtering_ignores_empty_and_inactive_workspace_commits() {
    let (mut display, mut state, mut app) =
        desktop("kylver-commit-filter-test", Size::new(1280, 720));
    let qh = app.queue.handle();
    let buf = square_buffer(&app, 256);
    let window = app.shell(6, 5).window();
    let surf = &window.surface;
    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(0, 0, 256, 256);
    surf.commit();
    app.pump(&mut display, &mut state);

    // Initial buffer attach on active workspace 1 marks redraw dirty.
    assert!(state.take_needs_redraw());

    // 1. Frame-callback-only commit (no buffer, no damage) must NOT mark needs_redraw!
    let _cb1 = surf.frame(&qh, 0);
    surf.commit();
    app.pump(&mut display, &mut state);
    assert!(
        !state.take_needs_redraw(),
        "frame-callback-only commit on visible surface must not trigger redraw"
    );
    assert!(state.has_visible_pending_frame_callbacks());
    assert!(!state.has_inactive_pending_frame_callbacks());
    state.send_visible_frame_callbacks();
    app.pump(&mut display, &mut state);
    assert_eq!(app.events.frames.done[0], 1);

    // 2. Real damage commit on visible surface DOES mark needs_redraw.
    surf.damage_buffer(0, 0, 16, 16);
    surf.commit();
    app.pump(&mut display, &mut state);
    assert!(
        state.take_needs_redraw(),
        "damaged commit on visible surface must trigger redraw"
    );

    hide_workspace(&mut state);
    let _ = state.take_needs_redraw();
    let _ = state.take_inactive_sync_commit();

    // New buffer + damage + frame callback on inactive workspace 1 must NOT trigger redraw,
    // MUST flag inactive_sync_commit, and MUST only show up under inactive frame callbacks.
    let _cb2 = surf.frame(&qh, 0);
    surf.attach(Some(&buf), 0, 0);
    surf.damage_buffer(0, 0, 256, 256);
    surf.commit();
    app.pump(&mut display, &mut state);
    assert!(
        !state.take_needs_redraw(),
        "commit on inactive workspace must not trigger active-output redraw"
    );
    assert!(
        state.take_inactive_sync_commit(),
        "new-buffer commit on inactive workspace must flag inactive_sync_commit"
    );
    assert!(!state.has_visible_pending_frame_callbacks());
    assert!(state.has_inactive_pending_frame_callbacks());
    state.send_inactive_frame_callbacks();
    app.pump(&mut display, &mut state);
    assert_eq!(app.events.frames.done[0], 2);
    assert!(!state.has_inactive_pending_frame_callbacks());
}

const CAPTURED: &str = "captured-win";

struct CaptureClient {
    client: DesktopClient,
    source: ExtImageCaptureSourceV1,
    manager: ExtImageCopyCaptureManagerV1,
    pointer: WlPointer,
}

impl CaptureClient {
    fn connect(display: &mut Display<KylverState>, state: &mut KylverState) -> Self {
        let mut client = DesktopClient::connect(display, state, ClientState::default());
        let qh = client.queue.handle();
        let pointer = client.bind::<WlSeat>(7).get_pointer(&qh, ());
        let _list = client.bind::<ExtForeignToplevelListV1>(1);
        let sources = client.bind::<ExtForeignToplevelImageCaptureSourceManagerV1>(1);
        let manager = client.bind(1);
        client.pump(display, state);
        let (handle, _) = client
            .events
            .frames
            .handles
            .iter()
            .find(|(_, title)| title == CAPTURED)
            .expect("foreign handle for captured window");
        let source = sources.create_source(handle, &qh, ());
        Self {
            client,
            source,
            manager,
            pointer,
        }
    }

    fn check_cursor_only(&mut self, scene: &mut InactiveWindows) {
        let qh = self.client.queue.handle();
        let cursor =
            self.manager
                .create_pointer_cursor_session(&self.source, &self.pointer, &qh, ());
        let inner = cursor.get_capture_session(&qh, ());
        self.client.pump(&mut scene.display, &mut scene.state);
        scene.assert_throttled();
        inner.destroy();
        cursor.destroy();
        self.client.pump(&mut scene.display, &mut scene.state);
    }

    fn start(&mut self, scene: &mut InactiveWindows) -> ExtImageCopyCaptureSessionV1 {
        let session = self.manager.create_session(
            &self.source,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &self.client.queue.handle(),
            (),
        );
        self.client.pump(&mut scene.display, &mut scene.state);
        assert!(scene.state.is_window_actively_captured(scene.captured));
        session
    }
}

struct InactiveWindows {
    display: Display<KylverState>,
    state: KylverState,
    app: DesktopClient,
    windows: [ClientWindow; 2],
    captured: WindowId,
    sibling: WindowId,
}

impl InactiveWindows {
    fn new() -> Self {
        let (mut display, mut state) =
            test_state("kylver-capture-pacing-test", Size::new(1280, 720));
        state.headless_mode = true;
        let mut app = DesktopClient::connect(&mut display, &mut state, ClientState::default());
        let shell = app.shell(6, 5);
        let buf = square_buffer(&app, 128);
        let windows = [CAPTURED, "uncaptured-win"].map(|title| {
            let window = shell.window();
            window.top.set_title(title.to_owned());
            window.surface.attach(Some(&buf), 0, 0);
            window.surface.damage_buffer(0, 0, 128, 128);
            window.surface.commit();
            window
        });
        app.pump(&mut display, &mut state);
        let [captured, sibling] = [CAPTURED, "uncaptured-win"].map(|title| {
            *state
                .windows
                .keys()
                .find(|&&id| state.core.window(id).is_some_and(|w| w.title == title))
                .expect("mapped window")
        });
        hide_workspace(&mut state);
        assert!(!state.is_window_visible(captured));
        assert!(!state.is_window_visible(sibling));
        Self {
            display,
            state,
            app,
            windows,
            captured,
            sibling,
        }
    }

    fn request_frames(&mut self, slots: &[usize]) {
        for &slot in slots {
            let surface = &self.windows[slot].surface;
            surface.frame(&self.app.queue.handle(), slot);
            surface.commit();
        }
        self.app.pump(&mut self.display, &mut self.state);
    }

    fn assert_throttled(&self) {
        assert!(!self.state.is_window_actively_captured(self.captured));
        assert!(!self.state.has_visible_pending_frame_callbacks());
        assert!(self.state.has_inactive_pending_frame_callbacks());
    }

    fn send_visible(&mut self, expected: [usize; 2]) {
        self.state.send_visible_frame_callbacks();
        self.app.pump(&mut self.display, &mut self.state);
        assert_eq!(self.app.events.frames.done, expected, "[captured, sibling]");
    }

    fn check_content_pacing(&mut self) {
        assert!(!self.state.is_window_actively_captured(self.sibling));
        assert!(!self.state.should_hide_x11_window(self.captured));
        assert!(self.state.should_hide_x11_window(self.sibling));
        assert!(self.state.has_visible_pending_frame_callbacks());
        assert!(self.state.has_inactive_pending_frame_callbacks());
        self.send_visible([1, 0]);
        assert!(!self.state.has_visible_pending_frame_callbacks());
        assert!(self.state.has_inactive_pending_frame_callbacks());
    }

    fn check_lock_pacing(&mut self) {
        self.request_frames(&[0]);
        self.state.dispatch(Action::LockSession);
        assert!(!self.state.is_window_actively_captured(self.captured));
        assert!(!self.state.has_visible_pending_frame_callbacks());
        self.send_visible([1, 0]);
        self.state.dispatch(Action::SessionUnlocked);
        assert!(self.state.is_window_actively_captured(self.captured));
        assert!(self.state.has_visible_pending_frame_callbacks());
        self.send_visible([2, 0]);
    }

    fn check_disconnect(&mut self) {
        {
            let mut capture = CaptureClient::connect(&mut self.display, &mut self.state);
            let _session = capture.start(self);
        }
        for _ in 0..4 {
            self.display
                .dispatch_clients(&mut self.state)
                .expect("dispatch disconnect");
            self.display.flush_clients().expect("flush disconnect");
        }
        assert!(
            !self.state.is_window_actively_captured(self.captured),
            "disconnect must resume throttling"
        );
    }
}

#[test]
fn inactive_workspace_toplevel_capture_exempts_frame_callback_throttling() {
    let mut scene = InactiveWindows::new();
    let mut capture = CaptureClient::connect(&mut scene.display, &mut scene.state);
    scene.request_frames(&[0, 1]);
    scene.assert_throttled();
    capture.check_cursor_only(&mut scene);

    let session = capture.start(&mut scene);
    scene.check_content_pacing();
    scene.check_lock_pacing();

    session.destroy();
    capture.client.pump(&mut scene.display, &mut scene.state);
    assert!(!scene.state.is_window_actively_captured(scene.captured));
    assert!(scene.state.should_hide_x11_window(scene.captured));
    scene.request_frames(&[0]);
    scene.assert_throttled();
    scene.state.send_inactive_frame_callbacks();
    scene.app.pump(&mut scene.display, &mut scene.state);
    assert_eq!(scene.app.events.frames.done, [3, 1]);
    scene.check_disconnect();
}

#[test]
fn native_recording_unthrottles_only_the_target_until_stop() {
    let mut scene = InactiveWindows::new();
    let tmp_dir = tempfile::tempdir().expect("tempdir");
    let rec_path = tmp_dir
        .path()
        .join("win-rec.mp4")
        .to_string_lossy()
        .into_owned();
    scene
        .state
        .execute_capture_action(CaptureAction::RecordStart {
            target: CaptureTarget::Window {
                id: scene.captured.0,
            },
            include_cursor: false,
            audio: CaptureAudioMode::None,
            fps: 30,
            save_path: Some(rec_path),
        })
        .expect("start single-window recording");
    assert!(scene.state.is_window_actively_captured(scene.captured));
    assert!(!scene.state.is_window_actively_captured(scene.sibling));
    scene.request_frames(&[0]);
    assert!(scene.state.has_visible_pending_frame_callbacks());
    scene.send_visible([1, 0]);

    scene
        .state
        .execute_capture_action(CaptureAction::RecordStop)
        .expect("stop single-window recording");
    assert!(!scene.state.is_window_actively_captured(scene.captured));
    scene.request_frames(&[0]);
    scene.assert_throttled();
}
