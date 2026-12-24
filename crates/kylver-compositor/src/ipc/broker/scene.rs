// SPDX-License-Identifier: MIT

#[cfg(debug_assertions)]
mod activity;
#[cfg(debug_assertions)]
mod consent;
mod observation;
mod output;
mod window;

use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Instant;

use kylver_gpu::PanelId;
use kylver_protocol::automation::{read_frame, write_frame};
use kylver_protocol::ipc::broker::{
    TrustedExecutable,
    panel::ObservePanel,
    scene::{Event, FRAME_BYTES, HANDSHAKE, InspectPanel, PanelScene, VERSION},
};
use smithay::reexports::wayland_server::Resource;

use crate::{shell_protocol::ShellPanelRecord, state::KylverState};

const MAX_CLIENTS: usize = 4;

fn inspectable_panel(state: &KylverState, id: PanelId) -> Option<&ShellPanelRecord> {
    let panel = state.shell.panel(id)?;
    if !panel.visible
        || panel.protection.blocked()
        || !panel.surface.is_alive()
        || !panel.resource.is_alive()
        || state
            .shell
            .panels()
            .any(|other| other.id != id && other.surface == panel.surface)
    {
        return None;
    }
    let client = panel.surface.client()?;
    (panel.client_id == client.id() && state.shell.is_shell_client(&client)).then_some(panel)
}

fn panel_output_id(state: &KylverState, panel: &ShellPanelRecord) -> Option<u64> {
    let id = panel
        .effective_output_id()
        .unwrap_or_else(|| state.core.focused_output());
    let output = state.outputs.get(id)?;
    if !output.is_independent()
        || output.pending_change.is_some()
        || output.info.scale_120 != panel.scale_120
        || panel
            .output_name
            .as_ref()
            .is_some_and(|name| *name != output.info.name)
    {
        return None;
    }
    Some(u64::from(id.0))
}

struct Lease {
    scope: InspectPanel,
    revision: u64,
    generation: u64,
    deadline: Instant,
}

impl Lease {
    fn observe(&self, state: &KylverState) -> Option<PanelScene> {
        let (scene, panel) = self.snapshot(state)?;
        panel.pending_commit.is_none().then_some(scene)
    }

    fn snapshot<'a>(&self, state: &'a KylverState) -> Option<(PanelScene, &'a ShellPanelRecord)> {
        if !state.shell.supports_protection()
            || state.shell.manager_connect_seq() != self.generation
            || state.structural_revision != self.revision
            || Instant::now() >= self.deadline
        {
            return None;
        }
        let panel = inspectable_panel(state, PanelId(self.scope.panel.get()))?;
        let geometry = panel.geometry;
        let scene = PanelScene {
            scope: self.scope,
            structural_revision: self.revision,
            shell_generation: self.generation,
            wl_surface_id: panel.surface.id().protocol_id(),
            output_id: panel_output_id(state, panel)?,
            output_epoch: u64::from(state.output_management.serial()),
            origin_logical: [geometry.x, geometry.y],
            size_logical: [geometry.width, geometry.height],
            scale_120: panel.scale_120,
            last_frame_seq: panel.last_frame_seq,
            routing: state.panel_routing(panel)?,
        };
        Some((scene, panel))
    }
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Request {
    Panel(InspectPanel),
    Window(kylver_protocol::ipc::broker::scene::InspectWindow),
    Output(kylver_protocol::ipc::broker::scene::InspectOutput),
    Observe(ObservePanel),
    #[cfg(debug_assertions)]
    Activity(kylver_protocol::ipc::broker::scene::ShowActivity),
    #[cfg(debug_assertions)]
    Consent(consent::Prompt),
}

impl Request {
    fn version(&self) -> u32 {
        match self {
            Self::Panel(request) => request.version,
            Self::Window(request) => request.version,
            Self::Output(request) => request.version,
            Self::Observe(request) => request.observe.version,
            #[cfg(debug_assertions)]
            Self::Activity(request) => request.version,
            #[cfg(debug_assertions)]
            Self::Consent(request) => request.version(),
        }
    }
}

struct Pending {
    #[cfg(debug_assertions)]
    client: Option<std::os::fd::OwnedFd>,
    #[cfg(debug_assertions)]
    eligible: Option<activity::Context>,
    peer: UnixStream,
    deadline: Instant,
    bytes: [u8; FRAME_BYTES],
    len: usize,
}

impl Pending {
    #[cfg(debug_assertions)]
    fn chunk(&mut self) -> io::Result<usize> {
        use kylver_protocol::ipc::broker::scene::receive_request;

        // A stream recvmsg can coalesce a descriptor-bearing write with earlier plain bytes.
        if self.len == 0 {
            let (first, client) = receive_request(&self.peer, &mut self.bytes[..1])?;
            if first == 0 {
                return Ok(0);
            }
            self.client = client;
            self.len = first;
        }
        let (size, extra) = receive_request(&self.peer, &mut self.bytes[self.len..])?;
        if extra.is_some() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(size)
    }

    fn read(&mut self) -> Result<Option<Request>, ()> {
        if Instant::now() >= self.deadline {
            return Err(());
        }
        #[cfg(debug_assertions)]
        let chunk = self.chunk();
        #[cfg(not(debug_assertions))]
        let chunk = self.peer.read(&mut self.bytes[self.len..]);
        match chunk {
            Ok(0) => return Err(()),
            Ok(n) => self.len += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(_) => return Err(()),
        }
        let bytes = &self.bytes[..self.len];
        if !bytes.contains(&b'\n') && bytes.len() < FRAME_BYTES {
            return Ok(None);
        }
        let mut input = bytes;
        let request = read_frame::<Request>(&mut input, FRAME_BYTES)
            .map_err(|_| ())?
            .ok_or(())?;
        if !input.is_empty() || request.version() != VERSION {
            return Err(());
        }
        #[cfg(debug_assertions)]
        if self.client.is_some() != matches!(request, Request::Consent(_)) {
            return Err(());
        }
        Ok(Some(request))
    }
}

fn send(peer: &mut UnixStream, event: Event) -> bool {
    // Never queue a scene for a later poll after its authorization could have changed.
    let mut frame = Vec::new();
    write_frame(&mut frame, &event, FRAME_BYTES).is_ok()
        && peer.write(&frame).is_ok_and(|n| n == frame.len())
}

fn quiet(peer: &mut UnixStream, executable: &TrustedExecutable) -> bool {
    matches!(peer.read(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
        && executable.authenticates(peer)
}

struct Watch {
    #[cfg(debug_assertions)]
    receipt: Option<consent::Receipt>,
    peer: UnixStream,
    lease: Lease,
    scene: PanelScene,
    observation: Option<observation::Reply>,
}

impl Watch {
    fn current(&mut self, state: &KylverState, executable: &TrustedExecutable) -> bool {
        let current =
            quiet(&mut self.peer, executable) && self.poll_frame(state, executable).is_some();
        if !current {
            send(&mut self.peer, Event::Revoked);
        }
        current
    }

    fn poll_frame(&mut self, state: &KylverState, executable: &TrustedExecutable) -> Option<()> {
        #[cfg(debug_assertions)]
        if let Some(receipt) = &self.receipt {
            if !receipt.current(state) {
                return None;
            }
            // Removing a window result advances the desktop revision independently of the launcher.
            if receipt.launcher() && state.structural_revision >= self.lease.revision {
                self.lease.revision = state.structural_revision;
            }
        }
        if self.observation.is_some() {
            return self.poll_observation(state, executable);
        }
        #[cfg(debug_assertions)]
        if self.receipt.is_some() {
            return self.refresh(state);
        }
        (self.lease.observe(state) == Some(self.scene)).then_some(())
    }

    fn snapshot<'a>(&self, state: &'a KylverState) -> Option<(PanelScene, &'a ShellPanelRecord)> {
        let (scene, panel) = self.lease.snapshot(state)?;
        let mut baseline = self.scene;
        baseline.last_frame_seq = scene.last_frame_seq;
        #[cfg(debug_assertions)]
        if let Some(receipt) = &self.receipt {
            baseline.routing = scene.routing;
            if receipt.launcher() {
                baseline.structural_revision = scene.structural_revision;
            }
        }
        if baseline != scene {
            return None;
        }
        if let Some(previous) = self.scene.last_frame_seq {
            let seq = scene.last_frame_seq?;
            if seq != previous && !advances(previous, seq) {
                return None;
            }
        }
        Some((scene, panel))
    }
}

fn advances(previous: u32, seq: u32) -> bool {
    seq != 0 && (1..=i32::MAX as u32).contains(&seq.wrapping_sub(previous))
}

#[derive(Default)]
pub(super) struct Channel {
    pending: Vec<Pending>,
    lease: Option<Lease>,
    watch: Option<Watch>,
    window: Option<window::Lease>,
    stop_hover: Option<window::StopHover>,
    output: Option<output::Lease>,
    #[cfg(debug_assertions)]
    drill_deadline: Option<Instant>,
    #[cfg(debug_assertions)]
    activity: Option<activity::Activity>,
    #[cfg(debug_assertions)]
    pub(super) audio_demo: bool,
    #[cfg(debug_assertions)]
    block_queued_activity: bool,
    #[cfg(debug_assertions)]
    pub(super) allow_consent: bool,
    #[cfg(debug_assertions)]
    pub(super) window_consent: Option<crate::state::window_scene::WindowKind>,
    #[cfg(debug_assertions)]
    pub(super) allow_launcher_consent: bool,
    #[cfg(debug_assertions)]
    consent: Option<consent::Consent>,
}

impl Channel {
    #[cfg(debug_assertions)]
    pub(super) fn with_drill(requested: bool) -> Self {
        Self {
            audio_demo: !cfg!(test) && crate::ipc::audio_demo_requested(),
            allow_consent: !cfg!(test) && crate::ipc::panel_inspection_requested(),
            window_consent: if cfg!(test) {
                None
            } else {
                crate::ipc::window_inspection_kind()
            },
            allow_launcher_consent: !cfg!(test) && crate::ipc::launcher_inspection_requested(),
            drill_deadline: requested.then(|| Instant::now() + std::time::Duration::from_secs(30)),
            ..Self::default()
        }
    }

    #[cfg(debug_assertions)]
    pub(super) fn demo_active(&self, state: &KylverState) -> bool {
        self.consent_badge()
            || self.window.is_some()
            || self.activity.as_ref().is_some_and(|a| a.active(state))
            || (self.drill_deadline.is_some_and(|end| Instant::now() < end)
                && state.broker_badge_epoch().is_some())
    }

    pub(super) fn stop(
        &mut self,
        state: &KylverState,
        _executable: &TrustedExecutable,
        _trigger: &'static str,
    ) -> bool {
        #[cfg(debug_assertions)]
        if self.drill_deadline.is_some() {
            tracing::info!(trigger = _trigger, "STOP badge drill stopped by user");
        }
        #[cfg(debug_assertions)]
        if self
            .activity
            .as_mut()
            .is_some_and(|a| a.presented(state, _executable))
            || (self.consent_badge() && state.broker_badge_presented())
        {
            tracing::info!(trigger = _trigger, "STOP badge stopped by user");
            if _trigger == "click" {
                state.record_drm_badge_click();
            }
        }
        self.cancel(state)
    }

    fn cancel_scene_targets(&mut self) -> bool {
        let mut cancelled = self.stop_hover.take().is_some();
        if let Some(mut window) = self.window.take() {
            window.revoke();
            cancelled = true;
        }
        if let Some(mut output) = self.output.take() {
            output.revoke();
            cancelled = true;
        }
        cancelled
    }

    #[cfg(debug_assertions)]
    fn cancel_demos(&mut self) -> bool {
        let mut cancelled = false;
        if let Some(mut consent) = self.consent.take() {
            consent.revoke();
            cancelled = true;
        }
        if let Some(mut activity) = self.activity.take() {
            activity.revoke();
            cancelled = true;
        }
        if self.drill_deadline.take().is_some() {
            tracing::info!("STOP badge drill cancelled");
            cancelled = true;
        }
        cancelled
    }

    pub(super) fn cancel(&mut self, state: &KylverState) -> bool {
        self.pending.clear();
        #[cfg(debug_assertions)]
        {
            self.block_queued_activity = true;
        }
        let mut cancelled = false;
        let mut lease = self.lease.take();
        if let Some(mut watch) = self.watch.take() {
            send(&mut watch.peer, Event::Revoked);
            #[cfg(debug_assertions)]
            if watch
                .receipt
                .as_ref()
                .is_some_and(consent::Receipt::launcher)
            {
                // Consume Escape even if a result disappeared before the next poll.
                cancelled = true;
            }
            lease = Some(watch.lease);
        }
        cancelled |= self.cancel_scene_targets();
        #[cfg(debug_assertions)]
        {
            cancelled |= self.cancel_demos();
        }
        cancelled || lease.is_some_and(|lease| lease.snapshot(state).is_some())
    }

    // No production issuer until consent and a compositor-owned indicator are both available.
    #[cfg(test)]
    pub(super) fn grant(&mut self, state: &KylverState, scope: InspectPanel, deadline: Instant) {
        self.cancel(state);
        let lease = Lease {
            scope,
            revision: state.structural_revision,
            generation: state.shell.manager_connect_seq(),
            deadline,
        };
        self.lease = lease.observe(state).map(|_| lease);
    }

    pub(super) fn shows_badge(&self) -> bool {
        #[cfg(debug_assertions)]
        if self.drill_deadline.is_some() || self.activity.is_some() || self.consent_badge() {
            return true;
        }
        self.lease.is_some()
            || self.watch.is_some()
            || self.window.is_some()
            || self.output.is_some()
            || self.stop_hover.is_some()
    }

    pub(super) fn needs_poll(&self) -> bool {
        #[cfg(debug_assertions)]
        if self.block_queued_activity {
            return true;
        }
        self.shows_badge()
    }

    pub(super) fn active(&self) -> bool {
        #[cfg(debug_assertions)]
        if self.activity.is_some() || self.consent.is_some() {
            return true;
        }
        !self.pending.is_empty()
            || self.watch.is_some()
            || self.window.as_ref().is_some_and(window::Lease::watching)
            || self.output.as_ref().is_some_and(output::Lease::watching)
    }

    pub(super) fn poll(
        &mut self,
        listener: &UnixListener,
        executable: &TrustedExecutable,
        state: &mut KylverState,
    ) {
        #[cfg(debug_assertions)]
        self.activity.take_if(|a| !a.poll(state, executable));
        self.poll_window(state, executable);
        self.poll_output(state, executable);
        #[cfg(debug_assertions)]
        self.drill_deadline
            .take_if(|deadline| Instant::now() >= *deadline || state.capture_blocked());
        self.watch
            .take_if(|watch| !watch.current(state, executable));
        self.lease.take_if(|lease| lease.observe(state).is_none());
        #[cfg(debug_assertions)]
        if state.broker_activity
            || self.shows_badge()
            || self.consent.is_some()
            || state.capture_blocked()
        {
            self.block_queued_activity = true;
            for pending in &mut self.pending {
                pending.eligible = None;
            }
        }
        #[cfg(debug_assertions)]
        self.poll_consent(state, executable);
        self.accept(listener, executable, state);
        for index in (0..self.pending.len()).rev() {
            let result = self.pending[index].read();
            if matches!(result, Ok(None)) {
                continue;
            }
            let pending = self.pending.swap_remove(index);
            let Ok(Some(request)) = result else { continue };
            if !executable.authenticates(&pending.peer) {
                continue;
            }
            match request {
                Request::Panel(scope) => self.inspect(state, pending.peer, scope, None),
                Request::Window(scope) => {
                    self.inspect_window(state, pending.peer, scope, executable)
                }
                Request::Output(scope) => self.inspect_output(
                    state,
                    output::OutputPeer {
                        stream: pending.peer,
                        scope,
                    },
                    executable,
                ),
                Request::Observe(request) => {
                    self.inspect(state, pending.peer, request.observe, Some(pending.deadline))
                }
                #[cfg(debug_assertions)]
                Request::Activity(request) => self.show(state, pending, request),
                #[cfg(debug_assertions)]
                Request::Consent(request) => self.prompt(state, pending, request, executable),
            }
        }
    }

    fn accept(
        &mut self,
        listener: &UnixListener,
        executable: &TrustedExecutable,
        _state: &KylverState,
    ) {
        for _ in 0..MAX_CLIENTS {
            let peer = match listener.accept() {
                Ok((peer, _)) => peer,
                #[cfg(debug_assertions)]
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    // A stop also covers requests already queued in the kernel.
                    self.block_queued_activity = false;
                    break;
                }
                Err(_) => break,
            };
            if self.pending.len() < MAX_CLIENTS
                && peer.set_nonblocking(true).is_ok()
                && executable.authenticates(&peer)
            {
                self.pending.push(Pending {
                    #[cfg(debug_assertions)]
                    client: None,
                    #[cfg(debug_assertions)]
                    eligible: activity::Context::current(_state)
                        .filter(|_| !self.block_queued_activity),
                    peer,
                    deadline: Instant::now() + HANDSHAKE,
                    bytes: [0; FRAME_BYTES],
                    len: 0,
                });
            }
        }
    }

    fn inspect(
        &mut self,
        state: &KylverState,
        mut peer: UnixStream,
        scope: InspectPanel,
        observation_deadline: Option<Instant>,
    ) {
        let Some(lease) = self.lease.take_if(|lease| lease.scope == scope) else {
            send(&mut peer, Event::Revoked);
            return;
        };
        let Some(scene) = lease.observe(state) else {
            send(&mut peer, Event::Revoked);
            return;
        };
        let observation = if let Some(deadline) = observation_deadline {
            let Some(reply) = observation::Reply::request(state, scope, deadline) else {
                send(&mut peer, Event::Revoked);
                return;
            };
            Some(reply)
        } else {
            if !send(&mut peer, Event::Panel(scene)) {
                return;
            }
            None
        };
        self.watch = Some(Watch {
            #[cfg(debug_assertions)]
            receipt: None,
            peer,
            lease,
            scene,
            observation,
        });
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use kylver_core::{Action, Size};
    use smithay::reexports::wayland_server::Display;

    fn state_with_display(name: &str) -> (Display<KylverState>, KylverState) {
        let display: Display<KylverState> = Display::new().expect("display");
        let state = KylverState::new(
            display.handle(),
            name.into(),
            Size::new(800, 600),
            false,
            None,
            None,
            None,
        )
        .expect("state");
        (display, state)
    }

    #[test]
    fn broker_scene_window_needs_a_live_shell_and_managed_target() {
        use crate::ipc::IpcServer;
        use kylver_protocol::ipc::broker::scene::{InspectWindow, path};

        let (_display, mut state) = state_with_display("missing-window");
        let dir = tempfile::tempdir().expect("directory");
        let exe = std::env::current_exe().expect("binary");
        let mut server =
            IpcServer::bind_with_broker(dir.path().join("control"), Some(&exe)).expect("bind");
        let scope = InspectWindow {
            version: VERSION,
            grant: 1.try_into().expect("grant"),
            window: 1,
        };
        server.grant_window_for_test(&state, scope, Instant::now() + HANDSHAKE);
        let mut peer = UnixStream::connect(path(server.socket_path())).expect("channel");
        peer.set_read_timeout(Some(HANDSHAKE)).expect("timeout");
        write_frame(&mut peer, &scope, FRAME_BYTES).expect("send");
        server.poll(&mut state);
        assert!(!state.broker_activity);
        assert!(matches!(
            read_frame::<Event>(&mut io::BufReader::new(peer), FRAME_BYTES),
            Ok(Some(Event::Revoked))
        ));
    }

    fn require_caller_and_target<T: serde::Serialize>(
        request: T,
        enable: fn(&mut crate::ipc::IpcServer),
        send_request: impl FnOnce(&UnixStream, T, std::os::fd::BorrowedFd<'_>) -> io::Result<()>,
    ) {
        use crate::ipc::IpcServer;
        use kylver_protocol::ipc::broker::scene::path;
        use std::os::fd::AsFd;

        let (_display, mut state) = state_with_display("missing-target");
        let dir = tempfile::tempdir().expect("directory");
        let exe = std::env::current_exe().expect("binary");
        let mut server =
            IpcServer::bind_with_broker(dir.path().join("control"), Some(&exe)).expect("bind");
        enable(&mut server);
        let socket = path(server.socket_path());
        let open = || {
            let peer = UnixStream::connect(&socket).expect("channel");
            peer.set_read_timeout(Some(HANDSHAKE)).expect("timeout");
            peer
        };
        let mut missing = open();
        write_frame(&mut missing, &request, FRAME_BYTES).expect("send");
        server.poll(&mut state);
        assert_eq!(missing.read(&mut [0]).expect("closed"), 0);

        let caller_path = dir.path().join("caller");
        let listener = UnixListener::bind(&caller_path).expect("bind");
        let _caller = UnixStream::connect(caller_path).expect("connect");
        let client = listener.accept().expect("accepted").0;
        let peer = open();
        send_request(&peer, request, client.as_fd()).expect("send");
        server.poll(&mut state);
        assert!(!state.broker_activity);
        assert!(matches!(
            read_frame::<Event>(&mut io::BufReader::new(peer), FRAME_BYTES),
            Ok(Some(Event::Revoked))
        ));
    }

    #[test]
    fn broker_scene_window_consent_requires_caller_and_target() {
        use crate::ipc::IpcServer;
        use kylver_protocol::ipc::broker::scene::{ConsentWindow, send_window_consent};

        for enable in [
            IpcServer::enable_window_consent_for_test,
            IpcServer::enable_xwayland_window_consent_for_test,
        ] {
            require_caller_and_target(
                ConsentWindow {
                    version: VERSION,
                    focused_window: 5.try_into().expect("grant"),
                },
                enable,
                |peer, request, client| send_window_consent(peer, request, client),
            );
        }
    }

    #[test]
    fn broker_scene_launcher_consent_requires_caller_and_target() {
        use crate::ipc::IpcServer;
        use kylver_protocol::ipc::broker::scene::{ConsentLauncher, send_launcher_consent};

        require_caller_and_target(
            ConsentLauncher {
                version: VERSION,
                launcher: 5.try_into().expect("grant"),
            },
            IpcServer::enable_launcher_consent_for_test,
            |peer, request, client| send_launcher_consent(peer, request, client),
        );
    }

    #[test]
    fn broker_scene_stop_drill_is_one_shot_and_never_grants_a_lease() {
        let (_display, mut state) = state_with_display("stop-drill");
        let temp = tempfile::tempdir().expect("directory");
        let listener = UnixListener::bind(temp.path().join("listener")).expect("listener");
        listener.set_nonblocking(true).expect("nonblocking");
        let exe = std::env::current_exe().expect("binary");
        let executable = TrustedExecutable::sibling("kylver-broker", Some(&exe)).expect("peer");
        assert!(!Channel::with_drill(false).shows_badge());
        let mut channel = Channel::with_drill(true);
        channel.poll(&listener, &executable, &mut state);
        assert!(channel.shows_badge());
        assert!(!channel.demo_active(&state));
        state.set_broker_activity(true);
        assert!(channel.demo_active(&state));
        let (client, server) = UnixStream::pair().expect("pair");
        let scope = InspectPanel {
            version: VERSION,
            grant: 1.try_into().expect("grant"),
            panel: 1.try_into().expect("panel"),
        };
        channel.inspect(&state, server, scope, None);
        assert!(matches!(
            read_frame::<Event>(&mut io::BufReader::new(client), FRAME_BYTES),
            Ok(Some(Event::Revoked))
        ));
        assert!(channel.stop(&state, &executable, "Escape"));
        assert!(!channel.demo_active(&state));
        state.set_broker_activity(false);
        channel.poll(&listener, &executable, &mut state);
        assert!(!channel.shows_badge());
        assert!(!channel.cancel(&state));

        let mut expired = Channel::with_drill(true);
        expired.drill_deadline = Some(Instant::now());
        expired.poll(&listener, &executable, &mut state);
        assert!(!expired.shows_badge());

        let mut locked = Channel::with_drill(true);
        state.dispatch(Action::LockSession);
        locked.poll(&listener, &executable, &mut state);
        assert!(!locked.shows_badge());
    }

    #[test]
    fn broker_scene_stop_revokes_all_active_targets_without_short_circuiting() {
        use kylver_protocol::ipc::broker::scene::{InspectOutput, InspectWindow};

        let (_display, state) = state_with_display("stop-all-targets");
        let exe = std::env::current_exe().expect("binary");
        let executable = TrustedExecutable::sibling("kylver-broker", Some(&exe)).expect("peer");
        let deadline = Instant::now() + HANDSHAKE;

        let (win_client, win_server) = UnixStream::pair().expect("window pair");
        win_client
            .set_read_timeout(Some(HANDSHAKE))
            .expect("win timeout");
        let (out_client, out_server) = UnixStream::pair().expect("output pair");
        out_client
            .set_read_timeout(Some(HANDSHAKE))
            .expect("out timeout");

        let mut channel = Channel {
            stop_hover: Some(window::StopHover::dummy_for_test(deadline)),
            window: Some(window::Lease::dummy_for_test(
                InspectWindow {
                    version: VERSION,
                    grant: 1.try_into().expect("grant"),
                    window: 1,
                },
                win_server,
                deadline,
            )),
            output: Some(output::Lease::dummy_for_test(
                InspectOutput {
                    version: VERSION,
                    grant: 2.try_into().expect("grant"),
                    output: 1.try_into().expect("output"),
                },
                out_server,
                deadline,
            )),
            ..Channel::default()
        };
        #[cfg(debug_assertions)]
        {
            channel.drill_deadline = Some(deadline);
        }

        assert!(channel.stop(&state, &executable, "Escape"));
        assert!(channel.stop_hover.is_none());
        assert!(channel.window.is_none());
        assert!(channel.output.is_none());
        #[cfg(debug_assertions)]
        assert!(channel.drill_deadline.is_none());
        assert!(!channel.shows_badge());
        assert!(matches!(
            read_frame::<Event>(&mut io::BufReader::new(win_client), FRAME_BYTES),
            Ok(Some(Event::Revoked))
        ));
        assert!(matches!(
            read_frame::<Event>(&mut io::BufReader::new(out_client), FRAME_BYTES),
            Ok(Some(Event::Revoked))
        ));
    }
}
