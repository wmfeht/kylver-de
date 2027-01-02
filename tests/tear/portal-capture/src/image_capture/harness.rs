// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::{Action, OutputId, Rect, Size};
use serde::Serialize;
use smithay::{
    reexports::wayland_server::Display,
    utils::{Logical, Point},
    wayland::security_context::SecurityContext,
};
use tear_host::Failure;
use tempfile::TempDir;
use wayland_client::protocol::{wl_shm, wl_surface};
use wayland_protocols::{
    ext::{
        image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1,
        image_copy_capture::v1::client::{
            ext_image_copy_capture_cursor_session_v1::ExtImageCopyCaptureCursorSessionV1,
            ext_image_copy_capture_frame_v1::{ExtImageCopyCaptureFrameV1, FailureReason},
            ext_image_copy_capture_manager_v1::Options as CaptureOptions,
            ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        },
        session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1,
    },
    xdg::shell::client::{xdg_surface, xdg_toplevel},
};

use super::{
    actions::{BufferKind, ImageCaptureAction, ScreencopySpec},
    client::{CaptureClientState, ConnectedPeer, FrameRecord, ScreencopyHandle, ScreencopyLog},
};
use kylver_tear_support::wayland::{
    OwnedShmBuffer, ShmSpec, connect_pair, create_owned_shm_buffer, init_headless_compositor,
    pump_queue, secondary_output_summary,
};

struct MappedWindow {
    title: String,
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    _buf: OwnedShmBuffer,
}

impl Drop for MappedWindow {
    fn drop(&mut self) {
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

struct LiveFrame {
    proxy: ExtImageCopyCaptureFrameV1,
    record_idx: usize,
    _buf: OwnedShmBuffer,
    buffer_kind: BufferKind,
    captured_while_locked: bool,
}

impl Drop for LiveFrame {
    fn drop(&mut self) {
        self.proxy.destroy();
    }
}

struct LiveSession {
    source: Option<ExtImageCaptureSourceV1>,
    cursor_session: Option<ExtImageCopyCaptureCursorSessionV1>,
    session: Option<ExtImageCopyCaptureSessionV1>,
    record_idx: usize,
    target_window_slot: Option<u8>,
    target_secondary_output: bool,
    frame: Option<LiveFrame>,
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.frame.take();
        if let Some(s) = self.session.take() {
            s.destroy();
        }
        if let Some(cs) = self.cursor_session.take() {
            cs.destroy();
        }
        if let Some(src) = self.source.take() {
            src.destroy();
        }
    }
}

struct FrameSubmission {
    was_stopped: bool,
    locked_now: bool,
    buffer_kind: BufferKind,
}

#[derive(Clone, Debug, Serialize)]
pub struct ImageCaptureSnap {
    pub window_count: usize,
    pub foreign_live_count: usize,
    pub active_sessions: usize,
    pub locked: bool,
    pub output_size: (u32, u32),
}

pub struct ImageCaptureApp {
    _tmp: TempDir,
    display: Display<KylverState>,
    state: KylverState,
    app_peer: ConnectedPeer,
    cap_peer: ConnectedPeer,
    locker_peer: ConnectedPeer,
    screencopy: ScreencopyHandle,
    windows: BTreeMap<u8, MappedWindow>,
    sessions: Vec<LiveSession>,
    active_lock: Option<ExtSessionLockV1>,
    output_size: (u32, u32),
    secondary_output_id: Option<OutputId>,
    pointer_time_ms: u32,
    pub err: Option<(String, String)>,
}

impl ImageCaptureApp {
    pub fn open() -> Result<Self, Failure> {
        let (mut display, mut state, tmp) =
            init_headless_compositor("kylver-tear-image-capture", Size::new(320, 240))?;
        let app_peer = ConnectedPeer::connect(&mut display, &mut state)
            .map_err(|e| Failure::assert("connect-app", e))?;
        let cap_peer = ConnectedPeer::connect(&mut display, &mut state)
            .map_err(|e| Failure::assert("connect-cap", e))?;
        let locker_peer = ConnectedPeer::connect(&mut display, &mut state)
            .map_err(|e| Failure::assert("connect-locker", e))?;
        let screencopy =
            ScreencopyHandle::bind(&cap_peer).map_err(|e| Failure::assert("bind-screencopy", e))?;
        Self::verify_sandbox_gating(&mut display, &mut state)
            .map_err(|(n, m)| Failure::assert(n, m))?;
        Ok(Self {
            _tmp: tmp,
            display,
            state,
            app_peer,
            cap_peer,
            locker_peer,
            screencopy,
            windows: BTreeMap::new(),
            sessions: Vec::new(),
            active_lock: None,
            output_size: (320, 240),
            secondary_output_id: None,
            pointer_time_ms: 10,
            err: None,
        })
    }

    fn verify_sandbox_gating(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Result<(), (String, String)> {
        let (app_srv, _app_cli) = std::os::unix::net::UnixStream::pair()
            .map_err(|e| ("pair".to_owned(), e.to_string()))?;
        let creator = display
            .handle()
            .insert_client(app_srv, std::sync::Arc::new(ClientState::default()))
            .map_err(|e| ("insert".to_owned(), e.to_string()))?;
        let sbx_state = ClientState::sandboxed(SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.example.Untrusted".to_owned()),
            instance_id: Some("inst-tear".to_owned()),
            creator_client_id: creator.id(),
        });
        let conn = connect_pair(display, sbx_state).map_err(|e| ("sbx-conn".to_owned(), e))?;
        let mut queue = conn.new_event_queue::<CaptureClientState>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut cli_state = CaptureClientState::default();
        pump_queue(&conn, &mut queue, &mut cli_state, (display, state))
            .map_err(|e| ("sbx-pump".to_owned(), e))?;
        if cli_state.has_privileged_capture_globals() {
            return Err((
                "sandbox-saw-capture-globals".to_owned(),
                "sandboxed client was advertised privileged capture globals".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn snapshot(&self) -> ImageCaptureSnap {
        let foreign_live_count = self
            .cap_peer
            .state
            .foreign_handles
            .iter()
            .filter(|h| !h.closed)
            .count();
        ImageCaptureSnap {
            window_count: self.windows.len(),
            foreign_live_count,
            active_sessions: self.state.image_copy_session_count(),
            locked: self.state.core.is_locked(),
            output_size: self.output_size,
        }
    }

    fn pump_all(&mut self) -> Result<(), (String, String)> {
        let map = |e| ("pump".to_owned(), e);
        self.app_peer
            .pump(&mut self.display, &mut self.state)
            .map_err(map)?;
        self.cap_peer
            .pump(&mut self.display, &mut self.state)
            .map_err(map)?;
        self.locker_peer
            .pump(&mut self.display, &mut self.state)
            .map_err(map)?;
        self.app_peer
            .pump(&mut self.display, &mut self.state)
            .map_err(map)?;
        self.cap_peer
            .pump(&mut self.display, &mut self.state)
            .map_err(map)
    }

    pub fn step(&mut self, action: ImageCaptureAction) {
        self.err = None;
        if let Err(err) = self.run_action(action) {
            self.err = Some(err);
            return;
        }
        if let Err(err) = self.verify_invariants() {
            self.err = Some(err);
        }
    }

    fn run_action(&mut self, action: ImageCaptureAction) -> Result<(), (String, String)> {
        match action {
            ImageCaptureAction::OpenWindow(slot) => self.open_window(slot),
            ImageCaptureAction::ResizeWindow {
                slot,
                width,
                height,
            } => self.resize_window(slot, (width, height)),
            ImageCaptureAction::RetitleWindow { slot, title_idx } => {
                self.retitle_window(slot, title_idx)
            }
            ImageCaptureAction::CloseWindow(slot) => self.close_window(slot),
            ImageCaptureAction::ResizeOutput { width, height } => {
                self.resize_output((width, height))
            }
            ImageCaptureAction::AddSecondaryOutput => self.add_secondary_output(),
            ImageCaptureAction::RemoveSecondaryOutput => self.remove_secondary_output(),
            ImageCaptureAction::MarkOutputDirty => {
                self.state.image_capture.mark_all_outputs_dirty();
                Ok(())
            }
            ImageCaptureAction::MovePointer { x, y } => self.move_pointer((x, y)),
            ImageCaptureAction::CreateOutputSession {
                paint_cursors,
                secondary,
            } => self.create_output_session(paint_cursors, secondary),
            ImageCaptureAction::CreateToplevelSession {
                window_slot,
                paint_cursors,
            } => self.create_toplevel_session(window_slot, paint_cursors),
            ImageCaptureAction::CreateCursorSession => self.create_cursor_session(),
            ImageCaptureAction::CaptureFrame {
                session_idx,
                buffer_kind,
            } => self.capture_frame(session_idx, buffer_kind),
            ImageCaptureAction::ProcessCaptures => {
                self.state.process_headless_captures();
                self.pump_all()
            }
            ImageCaptureAction::DestroySource(idx) => self.destroy_source(idx),
            ImageCaptureAction::DestroyFrame(idx) => self.destroy_frame(idx),
            ImageCaptureAction::DestroySession(idx) => self.destroy_session(idx),
            ImageCaptureAction::LockSession => self.lock_session(),
            ImageCaptureAction::UnlockSession => self.unlock_session(),
            ImageCaptureAction::Screencopy(spec) => self.run_screencopy(spec),
            ImageCaptureAction::ParkScreencopyThenLock => self.park_screencopy_then_lock(),
            ImageCaptureAction::DisconnectAndReconnectCapturer => self.reconnect_capturer(),
        }
    }

    fn open_window(&mut self, slot: u8) -> Result<(), (String, String)> {
        if self.windows.contains_key(&slot) {
            return Ok(());
        }
        let qh = self.app_peer.queue.handle();
        let comp = self.app_peer.state.compositor.clone().ok_or_else(|| {
            (
                "missing-comp".to_owned(),
                "wl_compositor missing".to_owned(),
            )
        })?;
        let wm = self
            .app_peer
            .state
            .wm_base
            .clone()
            .ok_or_else(|| ("missing-wm".to_owned(), "xdg_wm_base missing".to_owned()))?;
        let shm = self
            .app_peer
            .state
            .shm
            .clone()
            .ok_or_else(|| ("missing-shm".to_owned(), "wl_shm missing".to_owned()))?;

        let title = format!("tear-win-{slot}-v0");
        let surface = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title(title.clone());
        toplevel.set_app_id(format!("org.kylver.tear.win{slot}"));
        surface.commit();
        self.pump_all()?;

        let buf = create_owned_shm_buffer(&shm, &qh, ShmSpec::argb(120, 90, [20, 180, 90, 255]))
            .map_err(|e| ("shm".to_owned(), e))?;
        surface.attach(Some(&buf.buffer), 0, 0);
        surface.damage_buffer(0, 0, 120, 90);
        surface.commit();
        self.pump_all()?;

        if let Some(&win_id) = self.state.windows.keys().max() {
            self.state.dispatch(Action::SetFloatingRect {
                id: win_id,
                rect: Rect::new(10.0 + f32::from(slot) * 20.0, 10.0, 120.0, 90.0),
            });
        }
        self.windows.insert(
            slot,
            MappedWindow {
                title,
                surface,
                xdg,
                toplevel,
                _buf: buf,
            },
        );
        self.pump_all()
    }

    fn resize_window(&mut self, slot: u8, size: (u32, u32)) -> Result<(), (String, String)> {
        let Some(win) = self.windows.get_mut(&slot) else {
            return Ok(());
        };
        let qh = self.app_peer.queue.handle();
        let shm = self
            .app_peer
            .state
            .shm
            .clone()
            .ok_or_else(|| ("missing-shm".to_owned(), "wl_shm missing".to_owned()))?;
        let buf = create_owned_shm_buffer(
            &shm,
            &qh,
            ShmSpec::argb(size.0, size.1, [40, 120, 220, 255]),
        )
        .map_err(|e| ("shm".to_owned(), e))?;
        win.surface.attach(Some(&buf.buffer), 0, 0);
        win.surface
            .damage_buffer(0, 0, size.0 as i32, size.1 as i32);
        win.surface.commit();
        win._buf = buf;
        self.pump_all()
    }

    fn retitle_window(&mut self, slot: u8, title_idx: u8) -> Result<(), (String, String)> {
        let Some(win) = self.windows.get_mut(&slot) else {
            return Ok(());
        };
        let next_title = format!("tear-win-{slot}-v{title_idx}");
        win.title = next_title.clone();
        win.toplevel.set_title(next_title);
        win.surface.commit();
        self.pump_all()
    }

    fn close_window(&mut self, slot: u8) -> Result<(), (String, String)> {
        if self.windows.remove(&slot).is_none() {
            return Ok(());
        }
        self.pump_all()?;
        for sess in &self.sessions {
            let targeting_closed = sess.target_window_slot == Some(slot) && sess.session.is_some();
            if targeting_closed && !self.cap_peer.state.sessions[sess.record_idx].stopped {
                return Err((
                    "toplevel-close-stops-session".to_owned(),
                    format!(
                        "closing window slot {slot} did not stop session {}",
                        sess.record_idx
                    ),
                ));
            }
        }
        Ok(())
    }

    fn resize_output(&mut self, size: (u32, u32)) -> Result<(), (String, String)> {
        self.output_size = size;
        self.state
            .resize_output(Size::new(size.0 as i32, size.1 as i32));
        self.pump_all()
    }

    fn add_secondary_output(&mut self) -> Result<(), (String, String)> {
        if self.secondary_output_id.is_some() {
            return Ok(());
        }
        let id = self.state.add_output(secondary_output_summary(
            "HDMI-A-1",
            (320, 240),
            i32::try_from(self.output_size.0).unwrap_or(320),
        ));
        self.secondary_output_id = Some(id);
        self.pump_all()
    }

    fn remove_secondary_output(&mut self) -> Result<(), (String, String)> {
        let Some(id) = self.secondary_output_id.take() else {
            return Ok(());
        };
        let _ = self.state.remove_output(id);
        self.pump_all()?;
        for sess in &self.sessions {
            let unstopped = sess.target_secondary_output
                && sess.session.is_some()
                && !self.cap_peer.state.sessions[sess.record_idx].stopped;
            if unstopped {
                return Err((
                    "output-remove-stops-session".to_owned(),
                    format!("removing HDMI-A-1 did not stop session {}", sess.record_idx),
                ));
            }
        }
        Ok(())
    }

    fn move_pointer(&mut self, pos: (i32, i32)) -> Result<(), (String, String)> {
        self.pointer_time_ms = self.pointer_time_ms.wrapping_add(16);
        self.state.apply_pointer_motion(
            Point::<f64, Logical>::from((f64::from(pos.0), f64::from(pos.1))),
            self.pointer_time_ms,
        );
        self.pump_all()
    }

    fn create_output_session(
        &mut self,
        paint_cursors: bool,
        secondary: bool,
    ) -> Result<(), (String, String)> {
        if self.sessions.len() >= 4 {
            return Ok(());
        }
        let Some(wl_out) = self.find_output(secondary) else {
            return Ok(());
        };
        let qh = self.cap_peer.queue.handle();
        let out_mgr = self
            .cap_peer
            .state
            .output_source_mgr
            .clone()
            .ok_or_else(|| ("missing-out-src-mgr".to_owned(), "missing".to_owned()))?;
        let copy_mgr = self
            .cap_peer
            .state
            .copy_mgr
            .clone()
            .ok_or_else(|| ("missing-copy-mgr".to_owned(), "missing".to_owned()))?;
        let source = out_mgr.create_source(&wl_out, &qh, ());
        let record_idx = self.cap_peer.state.alloc_session();
        let session =
            copy_mgr.create_session(&source, capture_opts(paint_cursors), &qh, record_idx);
        self.sessions.push(LiveSession {
            source: Some(source),
            cursor_session: None,
            session: Some(session),
            record_idx,
            target_window_slot: None,
            target_secondary_output: secondary,
            frame: None,
        });
        self.pump_all()
    }

    fn find_output(
        &self,
        secondary: bool,
    ) -> Option<wayland_client::protocol::wl_output::WlOutput> {
        if secondary {
            self.cap_peer
                .state
                .outputs
                .iter()
                .find(|(_, name)| name.as_deref() == Some("HDMI-A-1"))
                .map(|(o, _)| o.clone())
        } else {
            self.cap_peer.state.outputs.first().map(|(o, _)| o.clone())
        }
    }

    fn create_toplevel_session(
        &mut self,
        window_slot: u8,
        paint_cursors: bool,
    ) -> Result<(), (String, String)> {
        if self.sessions.len() >= 4 {
            return Ok(());
        }
        let Some(win) = self.windows.get(&window_slot) else {
            return Ok(());
        };
        let handle = self
            .cap_peer
            .state
            .foreign_handles
            .iter()
            .find(|h| !h.closed && h.title == win.title)
            .and_then(|h| h.handle.clone())
            .ok_or_else(|| {
                (
                    "foreign-toplevel-missing".to_owned(),
                    format!("window `{}` has no live foreign handle", win.title),
                )
            })?;
        let qh = self.cap_peer.queue.handle();
        let tl_mgr = self
            .cap_peer
            .state
            .toplevel_source_mgr
            .clone()
            .ok_or_else(|| ("missing-tl-src-mgr".to_owned(), "missing".to_owned()))?;
        let copy_mgr = self
            .cap_peer
            .state
            .copy_mgr
            .clone()
            .ok_or_else(|| ("missing-copy-mgr".to_owned(), "missing".to_owned()))?;
        let source = tl_mgr.create_source(&handle, &qh, ());
        let record_idx = self.cap_peer.state.alloc_session();
        let session =
            copy_mgr.create_session(&source, capture_opts(paint_cursors), &qh, record_idx);
        self.sessions.push(LiveSession {
            source: Some(source),
            cursor_session: None,
            session: Some(session),
            record_idx,
            target_window_slot: Some(window_slot),
            target_secondary_output: false,
            frame: None,
        });
        self.pump_all()
    }

    fn create_cursor_session(&mut self) -> Result<(), (String, String)> {
        if self.sessions.len() >= 4 {
            return Ok(());
        }
        let (Some(pointer), Some(wl_out)) =
            (self.cap_peer.state.pointer.clone(), self.find_output(false))
        else {
            return Ok(());
        };
        let out_mgr = self
            .cap_peer
            .state
            .output_source_mgr
            .clone()
            .ok_or_else(|| ("missing-out-src-mgr".to_owned(), "missing".to_owned()))?;
        let copy_mgr = self
            .cap_peer
            .state
            .copy_mgr
            .clone()
            .ok_or_else(|| ("missing-copy-mgr".to_owned(), "missing".to_owned()))?;
        let qh = self.cap_peer.queue.handle();
        let source = out_mgr.create_source(&wl_out, &qh, ());
        let cursor_idx = self.cap_peer.state.alloc_cursor();
        let cursor_session =
            copy_mgr.create_pointer_cursor_session(&source, &pointer, &qh, cursor_idx);
        let record_idx = self.cap_peer.state.alloc_session();
        let inner = cursor_session.get_capture_session(&qh, record_idx);
        self.sessions.push(LiveSession {
            source: Some(source),
            cursor_session: Some(cursor_session),
            session: Some(inner),
            record_idx,
            target_window_slot: None,
            target_secondary_output: false,
            frame: None,
        });
        self.pump_all()
    }

    fn capture_frame(
        &mut self,
        session_idx: u8,
        buffer_kind: BufferKind,
    ) -> Result<(), (String, String)> {
        let idx = usize::from(session_idx);
        if idx >= self.sessions.len() {
            return Ok(());
        }
        if self.sessions[idx].frame.take().is_some() {
            self.pump_all()?;
        }
        let Some(session) = self.sessions[idx].session.clone() else {
            return Ok(());
        };
        let rec_idx = self.sessions[idx].record_idx;
        let expected_size = self.cap_peer.state.sessions[rec_idx]
            .latest_size()
            .unwrap_or(self.output_size);
        let sub = FrameSubmission {
            was_stopped: self.cap_peer.state.sessions[rec_idx].stopped,
            locked_now: self.state.core.is_locked(),
            buffer_kind,
        };
        let spec = buffer_spec_for(expected_size, buffer_kind);
        let qh = self.cap_peer.queue.handle();
        let shm = self
            .cap_peer
            .state
            .shm
            .clone()
            .ok_or_else(|| ("missing-shm".to_owned(), "wl_shm missing".to_owned()))?;
        let buf = create_owned_shm_buffer(&shm, &qh, spec).map_err(|e| ("shm".to_owned(), e))?;
        let frame_rec_idx = self.cap_peer.state.alloc_frame();
        let proxy = session.create_frame(&qh, frame_rec_idx);
        proxy.attach_buffer(&buf.buffer);
        proxy.damage_buffer(0, 0, spec.width as i32, spec.height as i32);
        proxy.capture();
        self.sessions[idx].frame = Some(LiveFrame {
            proxy,
            record_idx: frame_rec_idx,
            _buf: buf,
            buffer_kind,
            captured_while_locked: sub.locked_now,
        });
        self.pump_all()?;
        verify_frame_submission(&self.cap_peer.state.frames[frame_rec_idx], &sub)
    }

    fn destroy_source(&mut self, idx: u8) -> Result<(), (String, String)> {
        if let Some(sess) = self.sessions.get_mut(usize::from(idx))
            && let Some(src) = sess.source.take()
        {
            src.destroy();
            self.pump_all()?;
        }
        Ok(())
    }

    fn destroy_frame(&mut self, idx: u8) -> Result<(), (String, String)> {
        if let Some(sess) = self.sessions.get_mut(usize::from(idx))
            && sess.frame.take().is_some()
        {
            self.pump_all()?;
        }
        Ok(())
    }

    fn destroy_session(&mut self, idx: u8) -> Result<(), (String, String)> {
        let idx = usize::from(idx);
        if idx >= self.sessions.len() {
            return Ok(());
        }
        if let Some(s) = self.sessions[idx].session.take() {
            s.destroy();
        }
        if self.sessions[idx].frame.is_none() {
            self.sessions.remove(idx);
        }
        self.pump_all()
    }

    fn lock_session(&mut self) -> Result<(), (String, String)> {
        if self.active_lock.is_some() {
            return Ok(());
        }
        let qh = self.locker_peer.queue.handle();
        let lock_mgr = self
            .locker_peer
            .state
            .lock_mgr
            .clone()
            .ok_or_else(|| ("missing-lock-mgr".to_owned(), "lock_mgr missing".to_owned()))?;
        self.locker_peer.state.lock_confirmed = false;
        self.locker_peer.state.lock_finished = false;
        self.active_lock = Some(lock_mgr.lock(&qh, ()));
        self.pump_all()?;
        let _ = self.state.mark_all_outputs_locked_frame_presented();
        self.pump_all()?;
        self.verify_pending_frames_aborted_on_lock()
    }

    fn verify_pending_frames_aborted_on_lock(&self) -> Result<(), (String, String)> {
        for sess in &self.sessions {
            let Some(ref f) = sess.frame else {
                continue;
            };
            let rec = &self.cap_peer.state.frames[f.record_idx];
            if !rec.ready && rec.failed.is_none() {
                return Err((
                    "lock-aborts-pending-capture".to_owned(),
                    format!("pending frame {} was NOT failed on lock", f.record_idx),
                ));
            }
        }
        Ok(())
    }

    fn unlock_session(&mut self) -> Result<(), (String, String)> {
        let Some(lock) = self.active_lock.take() else {
            return Ok(());
        };
        lock.unlock_and_destroy();
        self.pump_all()
    }

    fn run_screencopy(&mut self, spec: ScreencopySpec) -> Result<(), (String, String)> {
        let Some(wl_out) = self.find_output(false) else {
            return Ok(());
        };
        let locked_before = self.state.core.is_locked();
        let (frame_id, log) = if spec.region_oob {
            self.screencopy
                .capture_region_oob(&self.cap_peer, &wl_out, self.output_size)
        } else {
            self.screencopy.capture_output(&self.cap_peer, &wl_out)
        }
        .map_err(|e| ("screencopy-req".to_owned(), e))?;
        self.pump_all()?;

        let advertised = {
            let g = log.lock().unwrap_or_else(|e| e.into_inner());
            check_screencopy_initial(&g, locked_before, spec.region_oob)?;
            (!g.failed).then_some(g.shm_buffer).flatten()
        };
        if let Some((w, h, _)) = advertised {
            self.finish_screencopy_copy((frame_id.clone(), &log), (w, h), spec)?;
        }
        self.screencopy.destroy_frame(&self.cap_peer, frame_id);
        self.pump_all()
    }

    fn finish_screencopy_copy(
        &mut self,
        target: (
            wayland_client::backend::ObjectId,
            &std::sync::Arc<std::sync::Mutex<ScreencopyLog>>,
        ),
        size: (u32, u32),
        spec: ScreencopySpec,
    ) -> Result<(), (String, String)> {
        let (frame_id, log) = target;
        let qh = self.cap_peer.queue.handle();
        let shm = self
            .cap_peer
            .state
            .shm
            .clone()
            .ok_or_else(|| ("missing-shm".to_owned(), "wl_shm missing".to_owned()))?;
        let (bw, bh) = if spec.wrong_size {
            (size.0 + 17, size.1 + 13)
        } else {
            size
        };
        let buf = create_owned_shm_buffer(&shm, &qh, ShmSpec::argb(bw, bh, [0; 4]))
            .map_err(|e| ("shm".to_owned(), e))?;
        self.screencopy
            .send_copy(&self.cap_peer, frame_id, (&buf.buffer, spec.with_damage))
            .map_err(|e| ("screencopy-copy".to_owned(), e))?;
        self.pump_all()?;
        if spec.with_damage {
            self.state.image_capture.mark_all_outputs_dirty();
        }
        self.state.process_headless_captures();
        self.pump_all()?;
        let ready = log.lock().unwrap_or_else(|e| e.into_inner()).ready;
        if spec.wrong_size && ready {
            return Err((
                "screencopy-wrong-size-never-ready".to_owned(),
                "screencopy with wrong buffer size emitted ready()".to_owned(),
            ));
        }
        Ok(())
    }

    fn park_screencopy_then_lock(&mut self) -> Result<(), (String, String)> {
        if self.state.core.is_locked() {
            return Ok(());
        }
        let Some(wl_out) = self.find_output(false) else {
            return Ok(());
        };
        let (frame_id, log) = self
            .screencopy
            .capture_output(&self.cap_peer, &wl_out)
            .map_err(|e| ("sc-park-req".to_owned(), e))?;
        self.pump_all()?;
        let advertised = log.lock().unwrap_or_else(|e| e.into_inner()).shm_buffer;
        if let Some((w, h, _)) = advertised {
            let qh = self.cap_peer.queue.handle();
            let shm = self
                .cap_peer
                .state
                .shm
                .clone()
                .ok_or_else(|| ("missing-shm".to_owned(), "wl_shm missing".to_owned()))?;
            let buf = create_owned_shm_buffer(&shm, &qh, ShmSpec::argb(w, h, [0; 4]))
                .map_err(|e| ("shm".to_owned(), e))?;
            self.screencopy
                .send_copy(&self.cap_peer, frame_id.clone(), (&buf.buffer, true))
                .map_err(|e| ("sc-park-copy".to_owned(), e))?;
            self.pump_all()?;
            self.lock_session()?;
            let g = log.lock().unwrap_or_else(|e| e.into_inner());
            if g.ready || !g.failed {
                return Err((
                    "parked-screencopy-not-aborted-on-lock".to_owned(),
                    format!("parked screencopy ready={} failed={}", g.ready, g.failed),
                ));
            }
        }
        self.screencopy.destroy_frame(&self.cap_peer, frame_id);
        self.pump_all()
    }

    fn reconnect_capturer(&mut self) -> Result<(), (String, String)> {
        self.sessions.clear();
        let fresh = ConnectedPeer::connect(&mut self.display, &mut self.state)
            .map_err(|e| ("reconnect-cap".to_owned(), e))?;
        let old = std::mem::replace(&mut self.cap_peer, fresh);
        drop(old);
        self.screencopy =
            ScreencopyHandle::bind(&self.cap_peer).map_err(|e| ("rebind-sc".to_owned(), e))?;
        self.pump_all()?;
        if self.state.image_copy_session_count() != 0 {
            return Err((
                "disconnect-leaks-sessions".to_owned(),
                format!(
                    "disconnecting capturer left {} leaked image copy sessions",
                    self.state.image_copy_session_count()
                ),
            ));
        }
        Ok(())
    }

    fn verify_invariants(&self) -> Result<(), (String, String)> {
        self.verify_protocol_errors()?;
        self.verify_session_ordering_and_count()?;
        self.verify_frame_records()?;
        self.verify_foreign_toplevel_sync()
    }

    fn verify_protocol_errors(&self) -> Result<(), (String, String)> {
        for (name, conn) in [
            ("app", &self.app_peer.conn),
            ("capturer", &self.cap_peer.conn),
            ("locker", &self.locker_peer.conn),
        ] {
            if let Some(err) = conn.protocol_error() {
                return Err((
                    "unexpected-protocol-error".to_owned(),
                    format!("{name} client hit Wayland protocol error: {err:?}"),
                ));
            }
        }
        Ok(())
    }

    fn verify_session_ordering_and_count(&self) -> Result<(), (String, String)> {
        for (idx, rec) in self.cap_peer.state.sessions.iter().enumerate() {
            if let Some(ref violation) = rec.ordering_violation {
                return Err((
                    "session-protocol-ordering".to_owned(),
                    format!("session {idx}: {violation}"),
                ));
            }
        }
        let expected_active = self
            .sessions
            .iter()
            .filter(|s| s.session.is_some() && !self.cap_peer.state.sessions[s.record_idx].stopped)
            .count();
        let actual_active = self.state.image_copy_session_count();
        if expected_active != actual_active {
            return Err((
                "session-count-mismatch".to_owned(),
                format!("expected {expected_active} active sessions, got {actual_active}"),
            ));
        }
        Ok(())
    }

    fn verify_frame_records(&self) -> Result<(), (String, String)> {
        if let Some(idx) = self
            .cap_peer
            .state
            .frames
            .iter()
            .position(|rec| rec.double_terminal)
        {
            return Err((
                "frame-double-terminal".to_owned(),
                format!("frame {idx} emitted duplicate terminal event"),
            ));
        }
        for f in self.sessions.iter().filter_map(|s| s.frame.as_ref()) {
            verify_live_frame(&self.cap_peer.state.frames[f.record_idx], f)?;
        }
        Ok(())
    }

    fn verify_foreign_toplevel_sync(&self) -> Result<(), (String, String)> {
        let mut live_titles: Vec<&str> = self
            .cap_peer
            .state
            .foreign_handles
            .iter()
            .filter(|h| !h.closed)
            .map(|h| h.title.as_str())
            .collect();
        live_titles.sort_unstable();
        let mut mapped_titles: Vec<&str> =
            self.windows.values().map(|w| w.title.as_str()).collect();
        mapped_titles.sort_unstable();
        if live_titles != mapped_titles {
            return Err((
                "foreign-toplevel-sync".to_owned(),
                format!("client sees {live_titles:?}, mapped windows are {mapped_titles:?}"),
            ));
        }
        if self.state.foreign_toplevels.len() != self.windows.len() {
            return Err((
                "foreign-registry-len".to_owned(),
                format!(
                    "foreign_toplevels.len()={} != mapped windows {}",
                    self.state.foreign_toplevels.len(),
                    self.windows.len()
                ),
            ));
        }
        Ok(())
    }
}

fn capture_opts(paint_cursors: bool) -> CaptureOptions {
    if paint_cursors {
        CaptureOptions::PaintCursors
    } else {
        CaptureOptions::empty()
    }
}

fn buffer_spec_for(expected_size: (u32, u32), kind: BufferKind) -> ShmSpec {
    match kind {
        BufferKind::MatchingValid => ShmSpec::argb(expected_size.0, expected_size.1, [0; 4]),
        BufferKind::WrongSize => ShmSpec::argb(
            expected_size.0.saturating_add(37),
            expected_size.1.saturating_add(19),
            [0; 4],
        ),
        BufferKind::WrongFormat => ShmSpec {
            width: expected_size.0,
            height: expected_size.1,
            format: wl_shm::Format::Xbgr8888,
            pixel: [0; 4],
        },
    }
}

fn verify_frame_submission(
    rec: &FrameRecord,
    sub: &FrameSubmission,
) -> Result<(), (String, String)> {
    if sub.was_stopped {
        return check_stopped_frame(rec);
    }
    if sub.locked_now {
        return check_locked_frame(rec);
    }
    if sub.buffer_kind != BufferKind::MatchingValid {
        return check_invalid_buffer_frame(rec, sub.buffer_kind);
    }
    Ok(())
}

fn check_stopped_frame(rec: &FrameRecord) -> Result<(), (String, String)> {
    if rec.failed == Some(FailureReason::Stopped) {
        return Ok(());
    }
    Err((
        "stopped-session-frame-must-fail".to_owned(),
        format!("frame on stopped session got {:?}", rec.failed),
    ))
}

fn check_locked_frame(rec: &FrameRecord) -> Result<(), (String, String)> {
    if !rec.ready {
        return Ok(());
    }
    Err((
        "locked-capture-never-ready".to_owned(),
        "frame submitted while session locked emitted ready()".to_owned(),
    ))
}

fn check_invalid_buffer_frame(rec: &FrameRecord, kind: BufferKind) -> Result<(), (String, String)> {
    let failed_constraints = !rec.ready && rec.failed == Some(FailureReason::BufferConstraints);
    if failed_constraints {
        return Ok(());
    }
    Err((
        "invalid-buffer-fails-constraints".to_owned(),
        format!(
            "frame {kind:?} expected BufferConstraints, got ready={} failed={:?}",
            rec.ready, rec.failed
        ),
    ))
}

fn verify_live_frame(rec: &FrameRecord, f: &LiveFrame) -> Result<(), (String, String)> {
    if f.buffer_kind != BufferKind::MatchingValid && rec.ready {
        return Err((
            "invalid-buffer-ready".to_owned(),
            format!(
                "frame {} with {:?} became ready",
                f.record_idx, f.buffer_kind
            ),
        ));
    }
    if f.captured_while_locked && rec.ready {
        return Err((
            "locked-frame-ready".to_owned(),
            format!("frame {} submitted while locked became ready", f.record_idx),
        ));
    }
    Ok(())
}

fn check_screencopy_initial(
    log: &ScreencopyLog,
    locked: bool,
    region_oob: bool,
) -> Result<(), (String, String)> {
    if locked {
        let cleanly_failed = log.failed && log.non_failed_events == 0;
        if !cleanly_failed {
            return Err((
                "locked-screencopy-must-fail".to_owned(),
                format!(
                    "screencopy while locked: failed={}, non_failed_events={}",
                    log.failed, log.non_failed_events
                ),
            ));
        }
        return Ok(());
    }
    if region_oob && !log.failed {
        return Err((
            "screencopy-oob-must-fail".to_owned(),
            "out-of-bounds screencopy region did not emit failed()".to_owned(),
        ));
    }
    Ok(())
}
