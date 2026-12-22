// SPDX-License-Identifier: MIT

mod scene;

use std::fs;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::{fs::MetadataExt, net::UnixListener};
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::{
    bind_listener,
    broker::{READY, TrustedExecutable, readiness_path, scene::path},
};
use smithay::backend::input::{KeyState, Keycode};

use crate::state::KylverState;

struct Endpoint {
    listener: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
}

impl Endpoint {
    fn bind(path: PathBuf) -> Option<Self> {
        let listener = bind_listener(&path).ok()?;
        let metadata = path.symlink_metadata().ok()?;
        let socket = Self {
            listener,
            path,
            identity: (metadata.dev(), metadata.ino()),
        };
        socket.listener.set_nonblocking(true).ok()?;
        Some(socket)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|m| (m.dev(), m.ino()) == self.identity)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[derive(Default)]
enum Escape {
    #[default]
    Up,
    Consumed,
    Interrupted,
}

pub(super) struct BrokerProbe {
    ready: Endpoint,
    scene: Option<Endpoint>,
    executable: TrustedExecutable,
    channel: scene::Channel,
    super_keys: [bool; 2],
    escape: Escape,
}

impl BrokerProbe {
    pub(super) fn bind(control: &Path, binary: Option<&Path>) -> Option<Self> {
        Some(Self {
            executable: TrustedExecutable::sibling("kylver-broker", binary)?,
            ready: Endpoint::bind(readiness_path(control))?,
            scene: Endpoint::bind(path(control)),
            channel: scene::Channel::default(),
            super_keys: [false; 2],
            escape: Escape::Up,
        })
    }

    pub(super) fn poll_fds(&self, fds: &mut Vec<OwnedFd>) -> std::io::Result<()> {
        fds.push(self.ready.listener.as_fd().try_clone_to_owned()?);
        if let Some(scene) = &self.scene {
            fds.push(scene.listener.as_fd().try_clone_to_owned()?);
        }
        Ok(())
    }

    pub(super) fn suspend(&mut self, state: &KylverState) {
        self.super_keys = [false; 2];
        // Focus loss may produce a synthetic release, or no release at all.
        if matches!(self.escape, Escape::Consumed) {
            self.escape = Escape::Interrupted;
        }
        self.channel.cancel(state);
    }

    pub(super) fn physical_key(
        &mut self,
        state: &KylverState,
        key: Keycode,
        transition: KeyState,
    ) -> bool {
        // Use physical evdev keys, independent of the client keymap and virtual modifiers.
        const ESC: u32 = 1;
        const LEFT_META: u32 = 125;
        const RIGHT_META: u32 = 126;
        let pressed = transition == KeyState::Pressed;
        match key.raw().saturating_sub(8) {
            LEFT_META => self.super_keys[0] = pressed,
            RIGHT_META => self.super_keys[1] = pressed,
            ESC if !pressed => return !matches!(std::mem::take(&mut self.escape), Escape::Up),
            ESC if matches!(self.escape, Escape::Consumed) => return true,
            ESC if self.super_keys.contains(&true) && self.channel.cancel(state) => {
                self.escape = Escape::Consumed;
                return true;
            }
            ESC => self.escape = Escape::Up,
            _ => {}
        }
        false
    }

    pub(super) fn has_active_io(&self) -> bool {
        self.channel.active()
    }

    #[cfg(test)]
    pub(super) fn grant(
        &mut self,
        state: &KylverState,
        scope: kylver_protocol::ipc::broker::scene::InspectPanel,
        deadline: std::time::Instant,
    ) {
        self.channel.grant(state, scope, deadline);
    }

    pub(super) fn poll(&mut self, state: &KylverState) {
        for _ in 0..4 {
            let Ok((mut peer, _)) = self.ready.listener.accept() else {
                break;
            };
            if peer.set_nonblocking(true).is_ok()
                && self.executable.authenticates(&peer)
                && state.shell.supports_protection()
                && !state.capture_blocked()
            {
                let _ = peer.write_all(READY);
            }
        }
        if let Some(scene) = &self.scene {
            self.channel.poll(&scene.listener, &self.executable, state);
        }
    }
}
