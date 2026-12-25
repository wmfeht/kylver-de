// SPDX-License-Identifier: MIT

mod actions;
mod live;
mod scene;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::{fs::MetadataExt, net::UnixListener};
use std::path::{Path, PathBuf};

use kylver_protocol::ipc::{
    bind_listener,
    broker::{READY, TrustedExecutable, live::path as live_path, readiness_path, scene::path},
};
use smithay::backend::input::{ButtonState, KeyState, Keycode};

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

#[cfg(test)]
pub(crate) enum BadgeSceneGrant {
    Window(kylver_protocol::ipc::broker::scene::InspectWindow),
    Output(kylver_protocol::ipc::broker::scene::InspectOutput),
}

#[derive(Default)]
enum Escape {
    #[default]
    Up,
    Consumed,
    Interrupted,
}

#[derive(Default)]
struct Keyboard {
    super_keys: [bool; 2],
    escape: Escape,
}

pub(crate) struct BrokerProbe {
    ready: Endpoint,
    scene: Option<Endpoint>,
    live_endpoint: Option<Endpoint>,
    executable: TrustedExecutable,
    channel: scene::Channel,
    live: live::LiveChannel,
    actions: actions::ActionChannel,
    #[cfg(debug_assertions)]
    pub(super) nested_stop_escape: bool,
    keyboards: HashMap<String, Keyboard>,
    stopped_pointers: HashSet<String>,
}

impl BrokerProbe {
    #[cfg(debug_assertions)]
    fn requires_broker_binary() -> bool {
        !cfg!(test)
            && (crate::ipc::audio_demo_requested()
                || crate::ipc::window_inspection_requested()
                || crate::ipc::launcher_inspection_requested())
    }

    pub(super) fn bind(control: &Path, binary: Option<&Path>) -> Option<Self> {
        #[cfg(debug_assertions)]
        if Self::requires_broker_binary() && binary.is_none() {
            return None;
        }
        let executable = TrustedExecutable::sibling("kylver-broker", binary)?;
        let ready = Endpoint::bind(readiness_path(control))?;
        let scene = Endpoint::bind(path(control));
        let live_endpoint = Endpoint::bind(live_path(control));
        Some(Self {
            executable,
            ready,
            #[cfg(debug_assertions)]
            channel: scene::Channel::with_drill(
                scene.is_some() && crate::ipc::stop_drill_requested(),
            ),
            #[cfg(not(debug_assertions))]
            channel: scene::Channel::default(),
            live: live::LiveChannel::default(),
            actions: actions::ActionChannel::default(),
            #[cfg(debug_assertions)]
            nested_stop_escape: false,
            scene,
            live_endpoint,
            keyboards: HashMap::new(),
            stopped_pointers: HashSet::new(),
        })
    }

    pub(super) fn poll_fds(&self, fds: &mut Vec<OwnedFd>) -> std::io::Result<()> {
        fds.push(self.ready.listener.as_fd().try_clone_to_owned()?);
        if let Some(scene) = &self.scene {
            fds.push(scene.listener.as_fd().try_clone_to_owned()?);
        }
        if let Some(live_endpoint) = &self.live_endpoint {
            fds.push(live_endpoint.listener.as_fd().try_clone_to_owned()?);
        }
        Ok(())
    }

    pub(super) fn suspend(&mut self, state: &KylverState) {
        for keyboard in self.keyboards.values_mut() {
            keyboard.super_keys = [false; 2];
            // Focus loss may produce a synthetic release, or no release at all.
            if matches!(keyboard.escape, Escape::Consumed) {
                keyboard.escape = Escape::Interrupted;
            }
        }
        self.actions.revoke();
        self.live.revoke("suspended");
        self.channel.cancel(state);
    }

    pub(super) fn remove_device(&mut self, state: &KylverState, id: &str) {
        self.keyboards.remove(id);
        self.stopped_pointers.remove(id);
        self.actions.revoke();
        self.live.revoke("device_removed");
        self.channel.cancel(state);
    }

    pub(super) fn primary_button(
        &mut self,
        state: &KylverState,
        transition: ButtonState,
        device: impl FnOnce() -> String,
    ) -> bool {
        if !state.broker_activity && self.stopped_pointers.is_empty() {
            return false;
        }
        let id = device();
        // A missing release after focus loss must not suppress the next ordinary click.
        let consumed = self.stopped_pointers.remove(&id);
        if transition == ButtonState::Released {
            return consumed;
        }
        if !state.broker_badge_contains(state.pointer_location) {
            return false;
        }
        // The badge can stay visible until the next poll after revocation.
        self.actions.revoke();
        self.live.revoke("click");
        self.channel.stop(state, &self.executable, "click");
        self.stopped_pointers.insert(id);
        true
    }

    pub(super) fn physical_key(
        &mut self,
        state: &KylverState,
        (key, transition): (Keycode, KeyState),
        keyboard: impl FnOnce() -> String,
    ) -> bool {
        // Use physical evdev keys, independent of the client keymap and virtual modifiers.
        const ESC: u32 = 1;
        const LEFT_META: u32 = 125;
        const RIGHT_META: u32 = 126;
        let code = key.raw().saturating_sub(8);
        match code {
            LEFT_META | RIGHT_META => {
                let held = &mut self.keyboards.entry(keyboard()).or_default().super_keys;
                held[usize::from(code == RIGHT_META)] = transition == KeyState::Pressed;
                false
            }
            ESC => self.escape(state, keyboard(), transition),
            _ => false,
        }
    }

    fn escape_trigger(&self, state: &KylverState) -> Option<&'static str> {
        if self
            .keyboards
            .values()
            .any(|k| k.super_keys.contains(&true))
        {
            return Some("Super+Escape");
        }
        #[cfg(debug_assertions)]
        if self.nested_stop_escape && self.channel.demo_active(state) {
            return Some("Escape");
        }
        let _ = state;
        None
    }

    fn fire_stop_trigger(&mut self, state: &KylverState, key: &'static str) -> bool {
        let stopped_actions = self.actions.revoke();
        let stopped_live = self.live.revoke(key);
        self.channel.stop(state, &self.executable, key) || stopped_actions || stopped_live
    }

    fn escape(&mut self, state: &KylverState, id: String, transition: KeyState) -> bool {
        if transition == KeyState::Released {
            let escape = &mut self.keyboards.entry(id).or_default().escape;
            return !matches!(std::mem::take(escape), Escape::Up);
        }
        let trigger = self.escape_trigger(state);
        let stopped = trigger.is_some_and(|key| self.fire_stop_trigger(state, key));
        let escape = &mut self.keyboards.entry(id).or_default().escape;
        if stopped || matches!(escape, Escape::Consumed) {
            *escape = Escape::Consumed;
            return true;
        }
        *escape = Escape::Up;
        false
    }

    #[cfg(test)]
    pub(crate) fn held_counts_for_test(&self) -> (usize, usize) {
        self.actions.held_counts()
    }

    #[cfg(test)]
    pub(crate) fn shows_badge_for_test(&self) -> bool {
        self.shows_badge()
    }

    pub(super) fn shows_badge(&self) -> bool {
        self.channel.shows_badge() || self.live.shows_badge() || self.actions.shows_badge()
    }

    pub(super) fn needs_poll(&self) -> bool {
        (self.scene.is_some() && self.channel.needs_poll())
            || (self.live_endpoint.is_some() && self.live.needs_poll())
            || self.actions.needs_poll()
    }

    pub(super) fn has_active_io(&self) -> bool {
        self.channel.active() || self.live.active() || self.actions.active()
    }

    pub(super) fn flush_pending_release(&mut self, state: &mut KylverState) {
        self.actions.flush_pending_release(state);
    }

    #[cfg(all(test, debug_assertions))]
    pub(super) fn enable_audio_demo(&mut self) {
        self.channel.audio_demo = true;
    }

    #[cfg(all(test, debug_assertions))]
    pub(super) fn enable_panel_consent(&mut self) {
        self.channel.allow_consent = true;
    }

    #[cfg(all(test, debug_assertions))]
    pub(super) fn enable_window_consent(&mut self, kind: crate::state::window_scene::WindowKind) {
        self.channel.window_consent = Some(kind);
    }

    #[cfg(all(test, debug_assertions))]
    pub(super) fn enable_launcher_consent(&mut self) {
        self.channel.allow_launcher_consent = true;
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

    #[cfg(test)]
    pub(super) fn grant_window(
        &mut self,
        state: &KylverState,
        scope: kylver_protocol::ipc::broker::scene::InspectWindow,
        deadline: std::time::Instant,
    ) {
        self.channel.grant_window(state, scope, deadline);
    }

    #[cfg(test)]
    pub(crate) fn grant_badge_scene(
        &mut self,
        state: &KylverState,
        grant: BadgeSceneGrant,
        deadline: std::time::Instant,
    ) -> bool {
        match grant {
            BadgeSceneGrant::Window(scope) => {
                self.channel.grant_window_with_badge(state, scope, deadline)
            }
            BadgeSceneGrant::Output(scope) => {
                self.channel.grant_output_with_badge(state, scope, deadline)
            }
        }
    }

    fn ready(&self, state: &KylverState) -> bool {
        #[cfg(debug_assertions)]
        if !self.channel.consent_ready(state) {
            return false;
        }
        state.shell.supports_protection() && !state.capture_blocked()
    }

    pub(super) fn poll(&mut self, state: &mut KylverState) -> bool {
        self.accept_ready(state);
        self.actions.poll(state);
        let changed = self.poll_live(state);
        if let Some(scene) = &self.scene {
            self.channel.poll(&scene.listener, &self.executable, state);
        }
        changed
    }

    fn accept_ready(&self, state: &KylverState) {
        for _ in 0..4 {
            let Ok((mut peer, _)) = self.ready.listener.accept() else {
                break;
            };
            if self.ready_peer_allowed(&peer, state) {
                let _ = peer.write_all(READY);
            }
        }
    }

    fn ready_peer_allowed(
        &self,
        peer: &std::os::unix::net::UnixStream,
        state: &KylverState,
    ) -> bool {
        peer.set_nonblocking(true).is_ok()
            && self.executable.authenticates(peer)
            && self.ready(state)
    }

    fn poll_live(&mut self, state: &mut KylverState) -> bool {
        let Some(live_endpoint) = &self.live_endpoint else {
            return false;
        };
        let other_badge = self.channel.shows_badge() || self.actions.shows_badge();
        self.live.poll(live::LivePollCtx {
            listener: &live_endpoint.listener,
            executable: &self.executable,
            actions: &mut self.actions,
            state,
            other_badge_active: other_badge,
        })
    }
}
