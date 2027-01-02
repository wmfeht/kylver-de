// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::os::fd::{AsFd, OwnedFd};
use std::thread;
use std::time::{Duration, Instant};

use kylver_compositor::data_control::{MAX_PERSISTED_MIMES, PASSWORD_MANAGER_HINT_MIME};
use kylver_compositor::focus::FocusTarget;
use kylver_compositor::xwayland::ManagedWindow;
use kylver_core::{Action, Size, WindowId};
use rustix::io::{Errno, read as rustix_read};
use smithay::backend::input::{KeyState, Keycode};
use smithay::reexports::rustix::pipe::{PipeFlags, pipe_with};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use tear_host::Failure;
use wayland_client::backend::ObjectId;

use super::app_peer::NormalAppPeer;
use super::checks::{check_bounded_io_direct, check_step_invariants};
use super::ext_peer::ExtControlPeer;
use super::wlr_peer::WlrControlPeer;
use super::{ActorKind, DataControlAction, DataControlSnap, PayloadKind, ReaderKind};
use kylver_tear_support::wire::IsolatedCompositor;

#[derive(Clone, Debug)]
pub struct LiveSourceRef {
    pub actor: ActorKind,
    pub id: ObjectId,
}

#[derive(Clone, Debug)]
pub struct ExpectedSelection {
    pub owner: Option<LiveSourceRef>,
    pub text_payload: Option<Vec<u8>>,
    pub sensitive: bool,
    pub persisted: bool,
}

impl ExpectedSelection {
    fn empty() -> Self {
        Self {
            owner: None,
            text_payload: None,
            sensitive: false,
            persisted: false,
        }
    }
}

struct SelectionUpdate {
    primary: bool,
    actor: ActorKind,
    prev: Option<LiveSourceRef>,
    new_src: Option<(ObjectId, Option<Vec<u8>>, bool)>,
}

pub struct DataControlApp {
    pub comp: IsolatedCompositor,
    apps: [Option<NormalAppPeer>; 2],
    app_surfaces: [Option<WlSurface>; 2],
    ext: Option<ExtControlPeer>,
    wlr: Option<WlrControlPeer>,
    pub monitor: ExtControlPeer,
    focused_app: Option<usize>,
    pub expected_clip: ExpectedSelection,
    pub expected_primary: ExpectedSelection,
    time_ms: u32,
    pub err: Option<Failure>,
}

impl DataControlApp {
    pub fn open() -> Result<Self, Failure> {
        let mut comp =
            IsolatedCompositor::new("kylver-tear-data-control", Size::new(1280, 720), None)?;
        let (app0, surf0) = connect_app_window(&mut comp)?;
        let (app1, surf1) = connect_app_window(&mut comp)?;
        let ext = ExtControlPeer::connect(&mut comp);
        let wlr = WlrControlPeer::connect(&mut comp);
        let monitor = ExtControlPeer::connect(&mut comp);
        let mut app = Self {
            comp,
            apps: [Some(app0), Some(app1)],
            app_surfaces: [Some(surf0), Some(surf1)],
            ext: Some(ext),
            wlr: Some(wlr),
            monitor,
            focused_app: None,
            expected_clip: ExpectedSelection::empty(),
            expected_primary: ExpectedSelection::empty(),
            time_ms: 100,
            err: None,
        };
        app.focus_app(Some(0));
        Ok(app)
    }

    pub fn step(&mut self, action: DataControlAction) {
        self.err = None;
        self.time_ms = self.time_ms.wrapping_add(16);
        self.dispatch_action(action);
        self.pump_all();
        if self.err.is_none() {
            self.err = check_step_invariants(self);
        }
    }

    fn dispatch_action(&mut self, action: DataControlAction) {
        match action {
            DataControlAction::FocusApp(target) => self.focus_app(target.map(usize::from)),
            DataControlAction::AppSetClipboard { app, kind } => {
                self.app_set_selection(usize::from(app), false, kind);
            }
            DataControlAction::AppSetPrimary { app, kind } => {
                self.app_set_selection(usize::from(app), true, kind);
            }
            DataControlAction::ExtSetClipboard { kind } => self.ext_set_selection(false, kind),
            DataControlAction::ExtSetPrimary { kind } => self.ext_set_selection(true, kind),
            DataControlAction::WlrSetClipboard { kind } => self.wlr_set_selection(false, kind),
            DataControlAction::WlrSetPrimary { kind } => self.wlr_set_selection(true, kind),
            DataControlAction::CompositorPublishClipboard { kind } => self.compositor_publish(kind),
            DataControlAction::ReceiveClipboard { reader } => self.receive_selection(false, reader),
            DataControlAction::ReceivePrimary { reader } => self.receive_selection(true, reader),
            DataControlAction::DestroyOwnerSource { primary } => self.destroy_owner_source(primary),
            DataControlAction::DisconnectAndReconnect { actor } => {
                self.disconnect_and_reconnect(actor);
            }
            DataControlAction::RapidReplaceBurst => self.rapid_replace_burst(),
            DataControlAction::CheckBoundedIoDirect => self.err = check_bounded_io_direct(),
            DataControlAction::ToggleSessionLock => self.toggle_session_lock(),
        }
    }

    pub fn snapshot(&self) -> DataControlSnap {
        DataControlSnap {
            focused_app: self.focused_app.map(|i| i as u8),
            locked: self.comp.state.core.is_locked(),
            cached_bytes: self.comp.state.clipboard_persistence.cached_bytes(),
            sensitive: self
                .comp
                .state
                .clipboard_persistence
                .is_active_source_sensitive(),
            monitor_has_clip: self.monitor.state.clip_offers.current.is_some(),
            monitor_has_primary: self.monitor.state.primary_offers.current.is_some(),
        }
    }

    fn pump_all(&mut self) {
        for _ in 0..3 {
            self.comp.dispatch();
            for app in self.apps.iter_mut().flatten() {
                app.pump(&mut self.comp);
            }
            if let Some(ext) = self.ext.as_mut() {
                ext.pump(&mut self.comp);
            }
            if let Some(wlr) = self.wlr.as_mut() {
                wlr.pump(&mut self.comp);
            }
            self.monitor.pump(&mut self.comp);
        }
    }

    fn wait_for_snapshot_cache(&mut self) {
        let deadline = Instant::now() + Duration::from_millis(250);
        while self
            .comp
            .state
            .clipboard_persistence
            .has_pending_async_work()
            && Instant::now() < deadline
        {
            self.pump_all();
            if self
                .comp
                .state
                .clipboard_persistence
                .has_pending_async_work()
            {
                thread::sleep(Duration::from_millis(2));
            }
        }
        self.pump_all();
    }

    fn focus_app(&mut self, target: Option<usize>) {
        self.focused_app = target.filter(|&i| i < 2 && self.app_surfaces[i].is_some());
        let focus = self
            .focused_app
            .and_then(|i| self.app_surfaces[i].clone())
            .map(FocusTarget::Wayland);
        let kbd = self.comp.state.keyboard.clone();
        kbd.set_focus(&mut self.comp.state, focus, SERIAL_COUNTER.next_serial());
        if self.focused_app.is_some() && !self.comp.state.core.is_locked() {
            self.comp
                .state
                .handle_key_event(Keycode::new(38), KeyState::Pressed, self.time_ms);
            self.comp.state.handle_key_event(
                Keycode::new(38),
                KeyState::Released,
                self.time_ms + 1,
            );
        }
        self.pump_all();
    }

    fn app_set_selection(&mut self, app_idx: usize, primary: bool, kind: PayloadKind) {
        if app_idx >= 2 {
            return;
        }
        let is_focused = self.focused_app == Some(app_idx) && !self.comp.state.core.is_locked();
        let prev = self.current_owner(primary);
        let Some(app) = self.apps[app_idx].as_mut() else {
            return;
        };
        let new_src = match payload_spec(kind) {
            None => {
                app.clear_selection(primary);
                None
            }
            Some((payloads, text, sensitive)) => {
                let id = app.set_selection(primary, payloads);
                Some((id, text, sensitive))
            }
        };
        self.pump_all();
        if is_focused {
            let actor = if app_idx == 0 {
                ActorKind::App0
            } else {
                ActorKind::App1
            };
            self.finish_selection_update(SelectionUpdate {
                primary,
                actor,
                prev,
                new_src,
            });
        }
    }

    fn ext_set_selection(&mut self, primary: bool, kind: PayloadKind) {
        let locked = self.comp.state.core.is_locked();
        let prev = self.current_owner(primary);
        let Some(ext) = self.ext.as_mut() else {
            return;
        };
        let new_src = match payload_spec(kind) {
            None => {
                ext.clear_selection(primary);
                None
            }
            Some((payloads, text, sensitive)) => {
                let id = ext.set_selection(primary, payloads);
                Some((id, text, sensitive))
            }
        };
        self.pump_all();
        if locked {
            self.verify_locked_cancel(ActorKind::Ext, new_src.as_ref().map(|(id, _, _)| id));
            return;
        }
        self.finish_selection_update(SelectionUpdate {
            primary,
            actor: ActorKind::Ext,
            prev,
            new_src,
        });
    }

    fn wlr_set_selection(&mut self, primary: bool, kind: PayloadKind) {
        let locked = self.comp.state.core.is_locked();
        let prev = self.current_owner(primary);
        let Some(wlr) = self.wlr.as_mut() else {
            return;
        };
        let new_src = match payload_spec(kind) {
            None => {
                wlr.clear_selection(primary);
                None
            }
            Some((payloads, text, sensitive)) => {
                let id = wlr.set_selection(primary, payloads);
                Some((id, text, sensitive))
            }
        };
        self.pump_all();
        if locked {
            self.verify_locked_cancel(ActorKind::Wlr, new_src.as_ref().map(|(id, _, _)| id));
            return;
        }
        self.finish_selection_update(SelectionUpdate {
            primary,
            actor: ActorKind::Wlr,
            prev,
            new_src,
        });
    }

    fn verify_locked_cancel(&mut self, actor: ActorKind, id: Option<&ObjectId>) {
        let Some(id) = id else {
            return;
        };
        if !self.is_actor_source_cancelled(actor, id) {
            self.err = Some(Failure::assert(
                "locked-control-selection-cancelled",
                format!("{actor:?} source set while session locked did not receive cancelled"),
            ));
        }
    }

    fn compositor_publish(&mut self, kind: PayloadKind) {
        let prev = self.current_owner(false);
        let locked = self.comp.state.core.is_locked();
        let (payloads, text, sensitive) = payload_spec(kind).unwrap_or_default();
        let valid_pub = is_valid_compositor_publish(&payloads, sensitive, locked);
        let accepted = self.comp.state.publish_compositor_clipboard(payloads);
        self.pump_all();
        if accepted != valid_pub {
            self.err = Some(Failure::assert(
                "compositor-publish-acceptance",
                format!("publish returned {accepted}, expected {valid_pub} (kind={kind:?})"),
            ));
            return;
        }
        if accepted {
            self.assert_source_cancelled(prev);
            self.expected_clip = ExpectedSelection {
                owner: None,
                text_payload: text,
                sensitive: false,
                persisted: true,
            };
        }
    }

    fn finish_selection_update(&mut self, update: SelectionUpdate) {
        self.assert_source_cancelled(update.prev);
        let next = match update.new_src {
            None => ExpectedSelection::empty(),
            Some((id, text, sensitive)) => ExpectedSelection {
                owner: Some(LiveSourceRef {
                    actor: update.actor,
                    id,
                }),
                text_payload: text,
                sensitive,
                persisted: false,
            },
        };
        if update.primary {
            self.expected_primary = next;
        } else {
            self.expected_clip = next;
            if !self.expected_clip.sensitive && self.expected_clip.text_payload.is_some() {
                self.wait_for_snapshot_cache();
            }
        }
    }

    fn current_owner(&self, primary: bool) -> Option<LiveSourceRef> {
        if primary {
            self.expected_primary.owner.clone()
        } else {
            self.expected_clip.owner.clone()
        }
    }

    fn is_actor_source_cancelled(&self, actor: ActorKind, id: &ObjectId) -> bool {
        match actor {
            ActorKind::App0 => self.apps[0]
                .as_ref()
                .is_none_or(|a| a.state.cancelled_sources.contains(id)),
            ActorKind::App1 => self.apps[1]
                .as_ref()
                .is_none_or(|a| a.state.cancelled_sources.contains(id)),
            ActorKind::Ext => self
                .ext
                .as_ref()
                .is_none_or(|e| e.state.cancelled_sources.contains(id)),
            ActorKind::Wlr => self.wlr.as_ref().is_none_or(|w| w.is_source_cancelled(id)),
        }
    }

    fn assert_source_cancelled(&mut self, prev: Option<LiveSourceRef>) {
        if let Some(prev) = prev
            && !self.is_actor_source_cancelled(prev.actor, &prev.id)
        {
            self.err = Some(Failure::assert(
                "previous-source-cancelled",
                format!("superseded selection source {prev:?} did not receive cancelled"),
            ));
        }
    }

    fn receive_selection(&mut self, primary: bool, reader: ReaderKind) {
        if self.comp.state.core.is_locked() {
            return;
        }
        let expected_opt = if primary {
            self.expected_primary.text_payload.clone()
        } else {
            self.expected_clip.text_payload.clone()
        };
        let Some(expected) = expected_opt else {
            return;
        };
        let Some(read_fd) = self.initiate_receive(primary, reader, "text/plain;charset=utf-8")
        else {
            return;
        };
        match self.drain_pipe_bounded(read_fd, Duration::from_millis(500)) {
            Ok(bytes) if bytes != expected => {
                self.err = Some(Failure::assert(
                    "receive-payload-mismatch",
                    format!(
                        "receive({reader:?}, primary={primary}) got {} bytes, expected {}",
                        bytes.len(),
                        expected.len()
                    ),
                ));
            }
            Ok(_) => {}
            Err(msg) => self.err = Some(Failure::assert("receive-pipe-failed", msg)),
        }
    }

    fn initiate_receive(
        &mut self,
        primary: bool,
        reader: ReaderKind,
        mime: &str,
    ) -> Option<OwnedFd> {
        match reader {
            ReaderKind::FocusedApp => self.receive_from_focused_app(primary, mime),
            ReaderKind::ExtMonitor => self.receive_from_monitor(primary, mime),
            ReaderKind::WlrClient => {
                let wlr = self.wlr.as_ref()?;
                let offer_id = wlr.current_selection_id(primary)?;
                Some(wlr.start_receive(&offer_id, mime))
            }
        }
    }

    fn receive_from_focused_app(&self, primary: bool, mime: &str) -> Option<OwnedFd> {
        let idx = self.focused_app?;
        let app = self.apps[idx].as_ref()?;
        let (r_fd, w_fd) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK).expect("pipe");
        if primary {
            app.state
                .primary_offers
                .current
                .as_ref()?
                .receive(mime.to_owned(), w_fd.as_fd());
        } else {
            app.state
                .clip_offers
                .current
                .as_ref()?
                .receive(mime.to_owned(), w_fd.as_fd());
        }
        drop(w_fd);
        Some(r_fd)
    }

    fn receive_from_monitor(&self, primary: bool, mime: &str) -> Option<OwnedFd> {
        let (r_fd, w_fd) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK).expect("pipe");
        let offer = if primary {
            self.monitor.state.primary_offers.current.as_ref()?
        } else {
            self.monitor.state.clip_offers.current.as_ref()?
        };
        offer.receive(mime.to_owned(), w_fd.as_fd());
        drop(w_fd);
        Some(r_fd)
    }

    fn drain_pipe_bounded(&mut self, fd: OwnedFd, timeout: Duration) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        let mut buf = [0_u8; 4096];
        loop {
            self.pump_all();
            match rustix_read(&fd, &mut buf) {
                Ok(0) => return Ok(out),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(Errno::AGAIN | Errno::INTR) => {
                    if Instant::now() >= deadline {
                        return Err(format!("timed out reading pipe ({} bytes)", out.len()));
                    }
                    thread::sleep(Duration::from_millis(2));
                }
                Err(err) => return Err(format!("read clipboard pipe error: {err}")),
            }
        }
    }

    fn destroy_owner_source(&mut self, primary: bool) {
        let Some(owner) = self.current_owner(primary) else {
            return;
        };
        self.destroy_actor_source(owner.actor, &owner.id, primary);
        self.pump_all();
        if primary {
            self.expected_primary = ExpectedSelection::empty();
        } else {
            self.expected_clip = ExpectedSelection::empty();
        }
    }

    fn destroy_actor_source(&mut self, actor: ActorKind, id: &ObjectId, primary: bool) {
        match actor {
            ActorKind::App0 => {
                if let Some(app) = self.apps[0].as_mut() {
                    app.destroy_source(primary);
                }
            }
            ActorKind::App1 => {
                if let Some(app) = self.apps[1].as_mut() {
                    app.destroy_source(primary);
                }
            }
            ActorKind::Ext => {
                if let Some(ext) = self.ext.as_mut() {
                    ext.destroy_source(primary);
                }
            }
            ActorKind::Wlr => {
                if let Some(wlr) = self.wlr.as_ref() {
                    wlr.destroy_source(id);
                }
            }
        }
    }

    fn disconnect_and_reconnect(&mut self, actor: ActorKind) {
        let owned_clip = self.actor_owns_selection(actor, false);
        let owned_primary = self.actor_owns_selection(actor, true);
        if self.should_wait_snapshot(owned_clip) {
            self.wait_for_snapshot_cache();
        }
        let had_cached_clip = self.comp.state.clipboard_persistence.cached_bytes() > 0;
        self.drop_actor(actor);
        for _ in 0..8 {
            self.pump_all();
        }
        self.update_expected_after_disconnect(owned_clip, owned_primary, had_cached_clip);
        self.reconnect_actor(actor);
        self.pump_all();
    }

    fn should_wait_snapshot(&self, owned_clip: bool) -> bool {
        owned_clip && !self.expected_clip.sensitive && self.expected_clip.text_payload.is_some()
    }

    fn actor_owns_selection(&self, actor: ActorKind, primary: bool) -> bool {
        let slot = if primary {
            &self.expected_primary
        } else {
            &self.expected_clip
        };
        slot.owner.as_ref().is_some_and(|o| o.actor == actor)
    }

    fn drop_actor(&mut self, actor: ActorKind) {
        match actor {
            ActorKind::App0 => self.drop_app_slot(0),
            ActorKind::App1 => self.drop_app_slot(1),
            ActorKind::Ext => self.ext = None,
            ActorKind::Wlr => self.wlr = None,
        }
    }

    fn drop_app_slot(&mut self, idx: usize) {
        self.apps[idx] = None;
        self.app_surfaces[idx] = None;
        if self.focused_app == Some(idx) {
            self.focused_app = None;
        }
    }

    fn update_expected_after_disconnect(
        &mut self,
        owned_clip: bool,
        owned_primary: bool,
        had_cached_clip: bool,
    ) {
        if owned_clip {
            let can_promote = !self.expected_clip.sensitive
                && had_cached_clip
                && !self.comp.state.core.is_locked();
            if can_promote {
                self.expected_clip.owner = None;
                self.expected_clip.persisted = true;
            } else {
                self.expected_clip = ExpectedSelection::empty();
            }
        }
        if owned_primary {
            self.expected_primary = ExpectedSelection::empty();
        }
    }

    fn reconnect_actor(&mut self, actor: ActorKind) {
        match actor {
            ActorKind::App0 => self.reconnect_app_slot(0),
            ActorKind::App1 => self.reconnect_app_slot(1),
            ActorKind::Ext => self.ext = Some(ExtControlPeer::connect(&mut self.comp)),
            ActorKind::Wlr => self.wlr = Some(WlrControlPeer::connect(&mut self.comp)),
        }
    }

    fn reconnect_app_slot(&mut self, idx: usize) {
        if let Ok((peer, surf)) = connect_app_window(&mut self.comp) {
            self.apps[idx] = Some(peer);
            self.app_surfaces[idx] = Some(surf);
            if !self.comp.state.core.is_locked() {
                self.focus_app(self.focused_app);
            }
        }
    }

    fn rapid_replace_burst(&mut self) {
        if self.comp.state.core.is_locked() {
            return;
        }
        self.focus_app(Some(0));
        self.app_set_selection(0, false, PayloadKind::TextAlpha);
        if self.err.is_none() {
            self.ext_set_selection(false, PayloadKind::TextBeta);
        }
        if self.err.is_none() {
            self.wlr_set_selection(false, PayloadKind::MultiMime);
        }
        if self.err.is_none() {
            self.focus_app(Some(1));
            self.app_set_selection(1, false, PayloadKind::TextAlpha);
        }
    }

    fn toggle_session_lock(&mut self) {
        if self.comp.state.core.is_locked() {
            self.unlock_session();
        } else {
            if !self.expected_clip.sensitive && self.expected_clip.text_payload.is_some() {
                self.wait_for_snapshot_cache();
            }
            self.comp.state.dispatch(Action::LockSession);
            self.pump_all();
        }
    }

    fn unlock_session(&mut self) {
        self.comp.state.dispatch(Action::SessionUnlocked);
        self.focus_app(self.focused_app);
        self.pump_all();
        let store = &self.comp.state.clipboard_persistence;
        let restored = store.cached_bytes() > 0 && !store.is_active_source_sensitive();
        if restored {
            self.expected_clip.owner = None;
            self.expected_clip.persisted = true;
        } else {
            self.expected_clip = ExpectedSelection::empty();
        }
        self.expected_primary = ExpectedSelection::empty();
    }
}

fn is_valid_compositor_publish(
    payloads: &[(String, Vec<u8>)],
    sensitive: bool,
    locked: bool,
) -> bool {
    !locked
        && !payloads.is_empty()
        && payloads.len() <= MAX_PERSISTED_MIMES
        && !sensitive
        && payloads
            .iter()
            .all(|(m, b)| !m.trim().is_empty() && !b.is_empty())
}

type PayloadSpec = (Vec<(String, Vec<u8>)>, Option<Vec<u8>>, bool);

fn payload_spec(kind: PayloadKind) -> Option<PayloadSpec> {
    match kind {
        PayloadKind::Clear => None,
        PayloadKind::TextAlpha => {
            let text = b"alpha-clipboard-payload".to_vec();
            Some((
                vec![
                    ("text/plain;charset=utf-8".to_owned(), text.clone()),
                    ("text/plain".to_owned(), text.clone()),
                ],
                Some(text),
                false,
            ))
        }
        PayloadKind::TextBeta => {
            let text = b"beta-second-payload-1234".to_vec();
            Some((
                vec![
                    ("text/plain;charset=utf-8".to_owned(), text.clone()),
                    ("text/html".to_owned(), b"<b>beta</b>".to_vec()),
                ],
                Some(text),
                false,
            ))
        }
        PayloadKind::MultiMime => {
            let text = b"multi-mime-bounded-payload".to_vec();
            let mut list = vec![("text/plain;charset=utf-8".to_owned(), text.clone())];
            for idx in 0..10 {
                list.push((
                    format!("application/x-kylver-custom-{idx}"),
                    format!("val-{idx}").into_bytes(),
                ));
            }
            Some((list, Some(text), false))
        }
        PayloadKind::EmptyMimeList => Some((Vec::new(), None, false)),
        PayloadKind::SensitiveSecret => {
            let secret = b"hunter2-secret-pass".to_vec();
            Some((
                vec![
                    ("text/plain;charset=utf-8".to_owned(), secret.clone()),
                    (PASSWORD_MANAGER_HINT_MIME.to_owned(), b"secret".to_vec()),
                ],
                Some(secret),
                true,
            ))
        }
    }
}

fn connect_app_window(
    comp: &mut IsolatedCompositor,
) -> Result<(NormalAppPeer, WlSurface), Failure> {
    let existing: BTreeSet<WindowId> = comp.state.windows.keys().copied().collect();
    let app = NormalAppPeer::connect_and_map(comp);
    let win_id = comp
        .state
        .windows
        .keys()
        .copied()
        .find(|id| !existing.contains(id))
        .ok_or_else(|| Failure::assert("dc-window-map", "mapped data-control window missing"))?;
    let surface = comp
        .state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .ok_or_else(|| Failure::assert("dc-window-surface", "window missing wl_surface"))?;
    Ok((app, surface))
}
