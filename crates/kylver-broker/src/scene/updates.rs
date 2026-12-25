// SPDX-License-Identifier: MIT

use super::*;
use crate::consent::panel::PanelMode;
use kylver_protocol::automation::{ControlState, NameStatus};
use kylver_protocol::ipc::broker::panel::ObservedLauncher;

#[derive(Default)]
pub(super) struct Updates {
    mode: PanelMode,
    // A shorter ui.wait timeout may interrupt either half of a refresh.
    bytes: Vec<u8>,
    refreshing: bool,
    scanned: usize,
    until: Option<Instant>,
}

impl Updates {
    pub(super) fn pending(&self) -> bool {
        self.until.is_some() || !self.bytes.is_empty()
    }

    async fn fill(&mut self, peer: &mut UnixStream, limit: usize) -> Option<()> {
        let available = limit.checked_sub(self.bytes.len())?;
        let count = peer
            .take(available as u64)
            .read_buf(&mut self.bytes)
            .await
            .ok()?;
        (count > 0).then_some(())
    }

    fn decode<T: DeserializeOwned>(&mut self, limit: usize) -> Result<Option<T>, ErrorCode> {
        if !self.bytes[self.scanned..].contains(&b'\n') {
            self.scanned = self.bytes.len();
            return (self.scanned < limit)
                .then_some(None)
                .ok_or(ErrorCode::Revoked);
        }
        let mut input = self.bytes.as_slice();
        let value = read_frame(&mut input, limit).map_err(|_| ErrorCode::Revoked)?;
        self.bytes.drain(..self.bytes.len() - input.len());
        self.scanned = 0;
        Ok(value)
    }

    fn decode_panel(&mut self) -> Result<Option<ObservedPanel>, ErrorCode> {
        if self.mode == PanelMode::Bar {
            return self.decode(OBSERVATION_BYTES);
        }
        let Some(ObservedLauncher { launcher }) = self.decode(OBSERVATION_BYTES)? else {
            return Ok(None);
        };
        let restricted = launcher.tree.nodes.iter().all(|node| {
            matches!(node.role.as_str(), "option" | "gridcell")
                && node.depth == 1
                && node.name.is_none()
                && node.name_status == NameStatus::Missing
                && node.actions.is_empty()
                && matches!(node.states.as_slice(), [] | [ControlState::Selected])
        });
        restricted
            .then_some(Some(launcher))
            .ok_or(ErrorCode::Revoked)
    }

    async fn initial(&mut self, peer: &mut UnixStream) -> Option<ObservedPanel> {
        loop {
            if let Some(value) = self.decode_panel().ok()? {
                return Some(value);
            }
            self.fill(peer, OBSERVATION_BYTES).await?;
        }
    }

    async fn wait_for_input(
        &mut self,
        channel: &mut Channel,
        stable_at: Instant,
        deadline: Instant,
    ) -> Result<bool, ErrorCode> {
        while !self.pending() && channel.current() {
            let now = Instant::now();
            if now >= deadline && stable_at != deadline {
                return Err(ErrorCode::Timeout);
            }
            if now >= stable_at {
                return Ok(false);
            }
            let check = (now + Duration::from_millis(50))
                .min(stable_at)
                .min(deadline);
            if let Ok(read) =
                timeout_at(check.into(), self.fill(&mut channel.peer, FRAME_BYTES)).await
            {
                read.ok_or(ErrorCode::Revoked)?;
            }
        }
        Ok(true)
    }

    fn limit(&self) -> usize {
        if self.refreshing {
            OBSERVATION_BYTES
        } else {
            FRAME_BYTES
        }
    }

    fn advance(&mut self, before: PanelScene) -> Result<Option<ObservedPanel>, ErrorCode> {
        if !self.refreshing {
            match self.decode(FRAME_BYTES)? {
                Some(Event::Refreshing) => self.refreshing = true,
                None => return Ok(None),
                _ => return Err(ErrorCode::Revoked),
            }
        }
        let Some(observation) = self.decode_panel()? else {
            return Ok(None);
        };
        let after = observation.scene;
        let current = after.last_frame_seq.ok_or(ErrorCode::Revoked)?;
        let previous = before.last_frame_seq.ok_or(ErrorCode::Revoked)?;
        let mut expected = PanelScene {
            last_frame_seq: after.last_frame_seq,
            routing: after.routing,
            ..before
        };
        if self.mode == PanelMode::Launcher
            && after.structural_revision >= before.structural_revision
        {
            expected.structural_revision = after.structural_revision;
        }
        if expected != after || !(1..=i32::MAX as u32).contains(&current.wrapping_sub(previous)) {
            return Err(ErrorCode::Revoked);
        }
        observation
            .tree
            .validate(&after)
            .map_err(|_| ErrorCode::Revoked)?;
        self.refreshing = false;
        self.until = None;
        Ok(Some(observation))
    }

    fn start(&mut self, channel: &Channel) -> Result<Instant, ErrorCode> {
        let until = *self
            .until
            .get_or_insert_with(|| channel.deadline.min(Instant::now() + HANDSHAKE));
        if Instant::now() >= channel.deadline || !channel.compositor.authenticates(&channel.peer) {
            return Err(ErrorCode::Revoked);
        }
        Ok(until)
    }

    fn read_available(&mut self, peer: &UnixStream) -> Result<bool, ErrorCode> {
        use rustix::net::{RecvFlags, recv};
        let mut chunk = [0; 4096];
        let size = chunk.len().min(self.limit() - self.bytes.len());
        match recv(peer, &mut chunk[..size], RecvFlags::DONTWAIT) {
            Err(rustix::io::Errno::AGAIN) => Ok(false),
            Ok((_, n)) if n > 0 => {
                self.bytes.extend_from_slice(&chunk[..n]);
                Ok(true)
            }
            _ => Err(ErrorCode::Revoked),
        }
    }
}

impl SceneWatch {
    pub(crate) async fn consent_panel(
        socket: &Path,
        compositor: TrustedExecutable,
        client: &std::os::unix::net::UnixStream,
        mode: PanelMode,
        deadline: Instant,
    ) -> Option<(Self, PanelTree)> {
        use kylver_protocol::ipc::broker::scene::{
            ConsentBar, ConsentLauncher, send_consent, send_launcher_consent,
        };
        use std::hash::{BuildHasher, RandomState};
        use std::os::fd::AsFd;

        let mut peer = UnixStream::connect(socket).await.ok()?;
        if !compositor.authenticates(&peer) || Instant::now() >= deadline {
            return None;
        }
        let grant = NonZeroU64::new(RandomState::new().hash_one(0u8))?;
        match mode {
            PanelMode::Bar => send_consent(
                &peer,
                ConsentBar {
                    version: VERSION,
                    status_bar: grant,
                },
                client.as_fd(),
            ),
            PanelMode::Launcher => send_launcher_consent(
                &peer,
                ConsentLauncher {
                    version: VERSION,
                    launcher: grant,
                },
                client.as_fd(),
            ),
        }
        .ok()?;
        let mut updates = Updates {
            mode,
            ..Updates::default()
        };
        let ObservedPanel { scene, mut tree } = updates.initial(&mut peer).await?;
        let channel = Channel {
            peer,
            compositor,
            deadline,
        };
        if scene.scope.version != VERSION
            || scene.scope.grant != grant
            || scene.shell_generation == 0
        {
            return None;
        }
        tree.validate(&scene).ok()?;
        let mut watch = Self {
            scene,
            channel,
            updates: Some(updates),
        };
        let now = Instant::now();
        while let Some(update) = watch.next_update(now, now + HANDSHAKE).await.ok()? {
            tree = update.tree;
        }
        Some((watch, tree))
    }

    pub(crate) fn follows_panel(&self) -> bool {
        self.updates.is_some()
    }

    pub(crate) fn is_launcher(&self) -> bool {
        self.updates
            .as_ref()
            .is_some_and(|updates| updates.mode == PanelMode::Launcher)
    }

    pub(crate) fn queued_update(&mut self) -> Result<Option<ObservedPanel>, ErrorCode> {
        if self.current().is_some() {
            return Ok(None);
        }
        let updates = self.updates.as_mut().ok_or(ErrorCode::Revoked)?;
        let until = updates.start(&self.channel)?;
        loop {
            if let Some(update) = updates.advance(self.scene)? {
                if Instant::now() >= self.channel.deadline {
                    return Err(ErrorCode::Revoked);
                }
                self.scene = update.scene;
                return Ok(Some(update));
            }
            if !updates.read_available(&self.channel.peer)? {
                return (Instant::now() < until)
                    .then_some(None)
                    .ok_or(ErrorCode::Revoked);
            }
        }
    }

    pub(crate) async fn next_update(
        &mut self,
        stable_at: Instant,
        deadline: Instant,
    ) -> Result<Option<ObservedPanel>, ErrorCode> {
        let updates = self.updates.as_mut().ok_or(ErrorCode::Revoked)?;
        let channel = &mut self.channel;
        if !updates.wait_for_input(channel, stable_at, deadline).await? {
            return Ok(None);
        }
        let until = updates.start(channel)?;
        // The broker can be idle between queries while the compositor finishes its timed refresh.
        if Instant::now() >= until {
            return self.queued_update();
        }
        loop {
            if Instant::now() >= deadline {
                return Err(ErrorCode::Timeout);
            }
            if let Some(update) = updates.advance(self.scene)? {
                if Instant::now() >= until {
                    return Err(ErrorCode::Revoked);
                }
                self.scene = update.scene;
                return Ok(Some(update));
            }
            let read = updates.fill(&mut channel.peer, updates.limit());
            match timeout_at(deadline.min(until).into(), read).await {
                Ok(Some(())) if Instant::now() < until => {}
                Err(_) if Instant::now() < until => return Err(ErrorCode::Timeout),
                _ => return Err(ErrorCode::Revoked),
            }
        }
    }
}
