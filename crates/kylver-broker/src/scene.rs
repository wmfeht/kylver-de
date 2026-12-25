// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kylver_protocol::automation::{ErrorCode, Limits, read_frame, write_frame};
use kylver_protocol::ipc::{
    broker::{
        TrustedExecutable,
        panel::{OBSERVATION_BYTES, ObservePanel, ObservedPanel, PanelTree},
        scene::{
            Event, FRAME_BYTES, HANDSHAKE, InspectOutput, InspectPanel, InspectWindow, OutputScene,
            PanelScene, ShowActivity, VERSION, WindowScene, path,
        },
    },
    default_socket_path,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::timeout_at;

use crate::grants::Cancellation;

pub mod output;
pub use output::OutputWatch;

#[cfg(debug_assertions)]
mod updates;
#[cfg(debug_assertions)]
mod window;

pub async fn readiness(
    socket: &Path,
    executable: &TrustedExecutable,
) -> Option<(rustix::process::Pid, bool)> {
    use kylver_protocol::ipc::broker::READY;

    let peer = UnixStream::connect(socket).await.ok()?;
    if !executable.authenticates(&peer) {
        return None;
    }
    let credentials = rustix::net::sockopt::socket_peercred(&peer).ok()?;
    let mut response = Vec::new();
    peer.take((READY.len() + 1) as u64)
        .read_to_end(&mut response)
        .await
        .ok()?;
    match response.as_slice() {
        READY => Some((credentials.pid, true)),
        [] => Some((credentials.pid, false)),
        _ => None,
    }
}

pub(crate) struct Channel {
    peer: UnixStream,
    compositor: TrustedExecutable,
    deadline: Instant,
}

impl Channel {
    pub(crate) async fn open<T: DeserializeOwned>(
        socket: &Path,
        compositor: TrustedExecutable,
        request: &impl serde::Serialize,
        deadline: Instant,
        reply_limit: usize,
    ) -> Option<(Self, T)> {
        if Instant::now() >= deadline {
            return None;
        }
        let handshake = deadline.min(Instant::now() + HANDSHAKE);
        let connect = async {
            let mut peer = UnixStream::connect(socket).await.ok()?;
            if !compositor.authenticates(&peer) || Instant::now() >= handshake {
                return None;
            }
            let mut frame = Vec::new();
            write_frame(&mut frame, request, FRAME_BYTES).ok()?;
            peer.write_all(&frame).await.ok()?;
            let reply = receive(&mut peer, reply_limit).await?;
            let channel = Self {
                peer,
                compositor,
                deadline,
            };
            (channel.current() && Instant::now() < handshake).then_some((channel, reply))
        };
        timeout_at(handshake.into(), connect).await.ok()?
    }

    pub(crate) fn current(&self) -> bool {
        let mut fds = [PollFd::new(&self.peer, PollFlags::IN | PollFlags::RDHUP)];
        self.compositor.authenticates(&self.peer)
            && matches!(poll(&mut fds, Some(&Timespec::default())), Ok(0))
            && Instant::now() < self.deadline
    }

    async fn revoked(&mut self) {
        // Any further bytes, EOF or transport error revoke the watch.
        while self.current() {
            let check = self
                .deadline
                .min(Instant::now() + Duration::from_millis(50));
            if timeout_at(check.into(), self.peer.read_u8()).await.is_ok() {
                break;
            }
        }
        // A consumed revocation byte must not leave a quiet, reusable watch.
        self.deadline = Instant::now();
    }
}

pub struct SceneWatch {
    scene: PanelScene,
    channel: Channel,
    #[cfg(debug_assertions)]
    updates: Option<updates::Updates>,
}

impl SceneWatch {
    fn fixed(scene: PanelScene, channel: Channel) -> Self {
        Self {
            scene,
            channel,
            #[cfg(debug_assertions)]
            updates: None,
        }
    }

    pub async fn inspect(scope: InspectPanel, deadline: Instant) -> Option<Self> {
        let compositor = TrustedExecutable::sibling("kylver", None)?;
        Self::open(&path(&default_socket_path()), compositor, scope, deadline).await
    }

    pub async fn open(
        socket: &Path,
        compositor: TrustedExecutable,
        scope: InspectPanel,
        deadline: Instant,
    ) -> Option<Self> {
        if scope.version != VERSION {
            return None;
        }
        let (channel, Event::Panel(scene)) =
            Channel::open(socket, compositor, &scope, deadline, FRAME_BYTES).await?
        else {
            return None;
        };
        (scene.scope == scope).then_some(Self::fixed(scene, channel))
    }

    pub(crate) async fn observe(
        socket: &Path,
        compositor: TrustedExecutable,
        scope: InspectPanel,
        deadline: Instant,
    ) -> Option<(Self, PanelTree)> {
        if scope.version != VERSION {
            return None;
        }
        let request = ObservePanel { observe: scope };
        let (channel, ObservedPanel { scene, tree }) =
            Channel::open(socket, compositor, &request, deadline, OBSERVATION_BYTES).await?;
        (scene.scope == scope).then_some((Self::fixed(scene, channel), tree))
    }

    pub fn current(&self) -> Option<&PanelScene> {
        #[cfg(debug_assertions)]
        if self.updates.as_ref().is_some_and(updates::Updates::pending) {
            return None;
        }
        self.channel.current().then_some(&self.scene)
    }

    fn check_live(&self, cancellation: &Cancellation) -> Result<(), ErrorCode> {
        if self.current().is_none() || cancellation.cancelled(Instant::now()) {
            return Err(ErrorCode::Revoked);
        }
        Ok(())
    }

    pub async fn wait_stable(
        &mut self,
        stable: Duration,
        timeout: Duration,
        cancellation: &Cancellation,
    ) -> Result<(), ErrorCode> {
        if stable.is_zero()
            || stable > timeout
            || timeout > Duration::from_millis(Limits::default().max_wait_ms)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        let start = Instant::now();
        self.check_live(cancellation)?;
        if matches!(self.scene.last_frame_seq, None | Some(0)) {
            return Err(ErrorCode::StaleFrame);
        }
        tokio::select! {
            biased;
            () = cancellation.wait() => return Err(ErrorCode::Revoked),
            () = self.channel.revoked() => return Err(ErrorCode::Revoked),
            () = tokio::time::sleep_until((start + stable).into()) => {}
        }
        self.check_live(cancellation)?;
        // A shared timer deadline counts as stable if the watch is still live.
        if stable < timeout && start.elapsed() >= timeout {
            return Err(ErrorCode::Timeout);
        }
        Ok(())
    }

    pub async fn revoked(mut self) {
        self.channel.revoked().await;
    }
}

pub fn valid_window_scene(scene: &WindowScene) -> bool {
    let [_, _, width, height] = scene.bounds_logical;
    scene.structural_revision != 0
        && scene.output_id != 0
        && scene.output_epoch != 0
        && scene.scale_120 != 0
        && width > 0
        && height > 0
}

pub struct WindowWatch {
    scene: WindowScene,
    channel: Channel,
}

impl WindowWatch {
    pub async fn inspect(scope: InspectWindow, deadline: Instant) -> Option<Self> {
        let compositor = TrustedExecutable::sibling("kylver", None)?;
        Self::open(&path(&default_socket_path()), compositor, scope, deadline).await
    }

    pub async fn open(
        socket: &Path,
        compositor: TrustedExecutable,
        scope: InspectWindow,
        deadline: Instant,
    ) -> Option<Self> {
        if scope.version != VERSION {
            return None;
        }
        let (channel, Event::Window(scene)) =
            Channel::open(socket, compositor, &scope, deadline, FRAME_BYTES).await?
        else {
            return None;
        };
        (scene.scope == scope && valid_window_scene(&scene)).then_some(Self { scene, channel })
    }

    pub fn current(&self) -> Option<&WindowScene> {
        self.channel.current().then_some(&self.scene)
    }

    pub async fn revoked(mut self) {
        self.channel.revoked().await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneKind {
    Panel,
    Window,
    Output,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneSnapshot {
    Panel(PanelScene),
    Window(WindowScene),
    Output(OutputScene),
}

impl SceneSnapshot {
    pub fn kind(self) -> SceneKind {
        match self {
            Self::Panel(_) => SceneKind::Panel,
            Self::Window(_) => SceneKind::Window,
            Self::Output(_) => SceneKind::Output,
        }
    }

    pub fn output_id(self) -> u64 {
        match self {
            Self::Panel(s) => s.output_id,
            Self::Window(s) => s.output_id,
            Self::Output(s) => s.output_id,
        }
    }

    pub fn output_epoch(self) -> u64 {
        match self {
            Self::Panel(s) => s.output_epoch,
            Self::Window(s) => s.output_epoch,
            Self::Output(s) => s.output_epoch,
        }
    }

    pub fn structural_revision(self) -> u64 {
        match self {
            Self::Panel(s) => s.structural_revision,
            Self::Window(s) => s.structural_revision,
            Self::Output(s) => s.structural_revision,
        }
    }

    pub fn grant_id(self) -> u64 {
        match self {
            Self::Panel(s) => s.scope.grant.get(),
            Self::Window(s) => s.scope.grant.get(),
            Self::Output(s) => s.scope.grant.get(),
        }
    }

    pub fn blocking_modal(self) -> bool {
        match self {
            Self::Panel(s) => s.routing.blocking_modal,
            Self::Window(s) => s.blocking_modal,
            Self::Output(_) => false,
        }
    }
}

pub enum SceneScope {
    Panel(InspectPanel),
    Window(InspectWindow),
    Output(InspectOutput),
}

pub enum WatchedScene {
    Panel(SceneWatch),
    Window(WindowWatch),
    Output(OutputWatch),
}

impl WatchedScene {
    pub async fn open(
        socket: &Path,
        compositor: TrustedExecutable,
        scope: SceneScope,
        deadline: Instant,
    ) -> Option<Self> {
        match scope {
            SceneScope::Panel(scope) => SceneWatch::open(socket, compositor, scope, deadline)
                .await
                .map(Self::Panel),
            SceneScope::Window(scope) => WindowWatch::open(socket, compositor, scope, deadline)
                .await
                .map(Self::Window),
            SceneScope::Output(scope) => OutputWatch::open(socket, compositor, scope, deadline)
                .await
                .map(Self::Output),
        }
    }

    pub fn current(&self) -> Option<SceneSnapshot> {
        match self {
            Self::Panel(watch) => watch.current().copied().map(SceneSnapshot::Panel),
            Self::Window(watch) => watch.current().copied().map(SceneSnapshot::Window),
            Self::Output(watch) => watch.current().copied().map(SceneSnapshot::Output),
        }
    }

    pub fn is_live(&self) -> bool {
        self.current().is_some()
    }

    pub async fn revoked(self) {
        match self {
            Self::Panel(watch) => watch.revoked().await,
            Self::Window(watch) => watch.revoked().await,
            Self::Output(watch) => watch.revoked().await,
        }
    }
}

pub struct ActivityWatch(Option<Channel>);

impl ActivityWatch {
    pub async fn start(deadline: Instant) -> Option<Self> {
        let compositor = TrustedExecutable::sibling("kylver", None)?;
        Self::open(&path(&default_socket_path()), compositor, deadline).await
    }

    #[cfg(debug_assertions)]
    pub(crate) fn compositor_pid(&self) -> Option<rustix::process::Pid> {
        Some(
            rustix::net::sockopt::socket_peercred(&self.0.as_ref()?.peer)
                .ok()?
                .pid,
        )
    }

    pub(crate) async fn open(
        socket: &Path,
        compositor: TrustedExecutable,
        deadline: Instant,
    ) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let request = ShowActivity {
            version: VERSION,
            activity: NonZeroU64::new(NEXT.fetch_add(1, Ordering::Relaxed))?,
        };
        let (channel, Event::Presented { activity }) =
            Channel::open(socket, compositor, &request, deadline, FRAME_BYTES).await?
        else {
            return None;
        };
        (activity == request.activity).then_some(Self(Some(channel)))
    }

    pub fn current(&self) -> bool {
        self.0.as_ref().is_some_and(Channel::current)
    }

    pub async fn revoked(&mut self) {
        if let Some(channel) = &mut self.0 {
            channel.revoked().await;
            self.0 = None;
        }
    }
}

async fn receive<T: DeserializeOwned>(peer: &mut UnixStream, limit: usize) -> Option<T> {
    let mut bytes = vec![0; limit];
    let mut len = 0;
    while len < bytes.len() {
        let count = peer.read(&mut bytes[len..]).await.ok()?;
        if count == 0 {
            return None;
        }
        let start = len;
        len += count;
        if bytes[start..len].contains(&b'\n') {
            let mut input = &bytes[..len];
            let reply = read_frame(&mut input, limit).ok()??;
            return input.is_empty().then_some(reply);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    pub(super) fn scene() -> PanelScene {
        PanelScene {
            scope: InspectPanel {
                version: VERSION,
                grant: 11.try_into().expect("lease"),
                panel: 2.try_into().expect("panel"),
            },
            structural_revision: 3,
            shell_generation: 4,
            wl_surface_id: 7,
            output_id: 1,
            output_epoch: 2,
            origin_logical: [10, 20],
            size_logical: [50, 60],
            scale_120: 120,
            last_frame_seq: Some(9),
            routing: Default::default(),
        }
    }

    pub(super) async fn sample(expected: &Path, event: Event) -> (Option<SceneWatch>, UnixStream) {
        let dir = tempfile::tempdir().expect("directory");
        let path = dir.path().join("scene");
        let socket = UnixListener::bind(&path).expect("listener");
        let trusted = TrustedExecutable::sibling("kylver", Some(expected)).expect("binary");
        let deadline = Instant::now() + HANDSHAKE;
        let client = SceneWatch::open(&path, trusted, scene().scope, deadline);
        let response = async {
            let (mut peer, _) = socket.accept().await.expect("peer");
            let mut bytes = Vec::new();
            write_frame(&mut bytes, &event, FRAME_BYTES).expect("event");
            let _ = peer.write_all(&bytes).await;
            peer
        };
        tokio::join!(client, response)
    }

    #[tokio::test]
    async fn broker_scene_verifies_compositor_scope_and_revocation() {
        let expected = std::env::current_exe().expect("binary");
        let (watch, mut peer) = sample(&expected, Event::Panel(scene())).await;
        let watch = watch.expect("trusted scene");
        assert_eq!(watch.current(), Some(&scene()));
        peer.write_all(b"{\"event\":\"revoked\"}\n")
            .await
            .expect("revocation");
        assert!(watch.current().is_none());
        watch.revoked().await;
        let mut wrong = scene();
        wrong.scope.grant = 3.try_into().expect("grant");
        assert!(sample(&expected, Event::Panel(wrong)).await.0.is_none());
        assert!(sample(&expected, Event::Revoked).await.0.is_none());
        let (watch, mut other) = sample(Path::new("/usr/bin/false"), Event::Panel(scene())).await;
        assert!(watch.is_none());
        let mut bytes = Vec::new();
        let _ = other.read_to_end(&mut bytes).await;
        assert!(bytes.is_empty());
    }
}

#[cfg(test)]
mod activity_tests;

#[cfg(test)]
mod stability_tests;
