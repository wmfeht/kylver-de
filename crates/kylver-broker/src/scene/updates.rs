// SPDX-License-Identifier: MIT

use super::*;

#[derive(Default)]
pub(super) struct Updates {
    // A shorter ui.wait timeout may interrupt either half of a refresh.
    bytes: Vec<u8>,
    refreshing: bool,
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

    async fn receive<T: DeserializeOwned>(
        &mut self,
        peer: &mut UnixStream,
        limit: usize,
    ) -> Option<T> {
        let mut scanned = 0;
        while !self.bytes[scanned..].contains(&b'\n') {
            scanned = self.bytes.len();
            self.fill(peer, limit).await?;
        }
        let mut input = self.bytes.as_slice();
        let value = read_frame(&mut input, limit).ok()??;
        self.bytes.drain(..self.bytes.len() - input.len());
        Some(value)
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

    async fn advance(
        &mut self,
        peer: &mut UnixStream,
        before: PanelScene,
    ) -> Option<ObservedPanel> {
        if !self.refreshing {
            let Event::Refreshing = self.receive(peer, FRAME_BYTES).await? else {
                return None;
            };
            self.refreshing = true;
        }
        let observation: ObservedPanel = self.receive(peer, OBSERVATION_BYTES).await?;
        let after = observation.scene;
        let delta = after.last_frame_seq?.wrapping_sub(before.last_frame_seq?);
        let expected = PanelScene {
            last_frame_seq: after.last_frame_seq,
            ..before
        };
        if expected != after || !(1..=i32::MAX as u32).contains(&delta) {
            return None;
        }
        observation.tree.validate(&after).ok()?;
        self.refreshing = false;
        self.until = None;
        Some(observation)
    }
}

impl SceneWatch {
    pub(crate) async fn consent_bar(
        socket: &Path,
        compositor: TrustedExecutable,
        client: &std::os::unix::net::UnixStream,
        deadline: Instant,
    ) -> Option<(Self, PanelTree)> {
        use kylver_protocol::ipc::broker::scene::{ConsentBar, send_consent};
        use std::hash::{BuildHasher, RandomState};
        use std::os::fd::AsFd;

        let mut peer = UnixStream::connect(socket).await.ok()?;
        if !compositor.authenticates(&peer) || Instant::now() >= deadline {
            return None;
        }
        let request = ConsentBar {
            version: VERSION,
            status_bar: NonZeroU64::new(RandomState::new().hash_one(0u8))?,
        };
        send_consent(&peer, request, client.as_fd()).ok()?;
        let mut updates = Updates::default();
        let ObservedPanel { scene, mut tree } =
            updates.receive(&mut peer, OBSERVATION_BYTES).await?;
        let channel = Channel {
            peer,
            compositor,
            deadline,
        };
        if scene.scope.version != VERSION
            || scene.scope.grant != request.status_bar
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

    pub(crate) fn follows_bar(&self) -> bool {
        self.updates.is_some()
    }

    pub(crate) fn can_report_timeout(&self) -> bool {
        self.channel.current()
            && self
                .updates
                .as_ref()
                .and_then(|updates| updates.until)
                .is_none_or(|until| Instant::now() < until)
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
        let until = *updates
            .until
            .get_or_insert_with(|| channel.deadline.min(Instant::now() + HANDSHAKE));
        if Instant::now() >= until || !channel.compositor.authenticates(&channel.peer) {
            return Err(ErrorCode::Revoked);
        }
        if Instant::now() >= deadline {
            return Err(ErrorCode::Timeout);
        }
        let read = updates.advance(&mut channel.peer, self.scene);
        let update = match timeout_at(deadline.min(until).into(), read).await {
            Ok(Some(update)) if Instant::now() < until => update,
            Err(_) if Instant::now() < until => return Err(ErrorCode::Timeout),
            _ => return Err(ErrorCode::Revoked),
        };
        self.scene = update.scene;
        Ok(Some(update))
    }
}
