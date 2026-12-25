// SPDX-License-Identifier: MIT

#[cfg(not(test))]
use std::process::Stdio;
#[cfg(test)]
use std::sync::Arc;
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use kylver_core::{Action, WindowId};
use kylver_tokens::SystemBellMode;
use smithay::{
    reexports::wayland_server::{Resource, backend::ClientId, protocol::wl_surface::WlSurface},
    wayland::compositor::get_parent,
};

use super::{
    BELL_MIN_INTERVAL, KylverState, MAX_BELL_RATE_LIMIT_CLIENTS, MAX_MODAL_CHAIN_DEPTH,
    VISUAL_BELL_DURATION,
};

pub(super) const SYSTEM_BELL_SOUND_NAME: &str = "bell";
#[cfg(not(test))]
const SYSTEM_BELL_SOUND_DIRS: &[&str] = &[
    "/usr/share/sounds/freedesktop/stereo",
    "/usr/local/share/sounds/freedesktop/stereo",
];
const SYSTEM_BELL_SOUND_EXTS: &[&str] = &["oga", "ogg", "wav"];
const SYSTEM_BELL_FILE_PLAYERS: &[&str] = &["pw-play", "paplay"];

#[cfg(test)]
type SystemBellHook = Arc<dyn Fn(Option<WindowId>) + Send + Sync>;

#[derive(Clone)]
pub(super) enum SystemBellPlayer {
    #[cfg(not(test))]
    System,
    #[cfg(test)]
    Disabled,
    #[cfg(test)]
    Hook(SystemBellHook),
}

impl SystemBellPlayer {
    #[cfg(not(test))]
    pub(super) const fn system() -> Self {
        Self::System
    }

    #[cfg(test)]
    pub(super) const fn disabled() -> Self {
        Self::Disabled
    }

    #[cfg(test)]
    pub(super) fn hook(hook: impl Fn(Option<WindowId>) + Send + Sync + 'static) -> Self {
        Self::Hook(Arc::new(hook))
    }

    fn play(&self, target_window: Option<WindowId>) {
        match self {
            #[cfg(test)]
            Self::Disabled => {
                let _ = target_window;
            }
            #[cfg(not(test))]
            Self::System => {
                let _ = target_window;
                spawn_audible_system_bell();
            }
            #[cfg(test)]
            Self::Hook(hook) => hook(target_window),
        }
    }
}

pub(super) fn resolve_system_bell_file_in(dirs: &[&Path]) -> Option<PathBuf> {
    dirs.iter().find_map(|dir| {
        SYSTEM_BELL_SOUND_EXTS
            .iter()
            .map(|ext| dir.join(format!("{SYSTEM_BELL_SOUND_NAME}.{ext}")))
            .find(|candidate| candidate.is_file())
    })
}

pub(super) fn bell_player_candidates(
    sound_file: Option<&Path>,
) -> Vec<(&'static str, Vec<String>)> {
    let mut candidates = vec![(
        "canberra-gtk-play",
        vec!["-i".to_owned(), SYSTEM_BELL_SOUND_NAME.to_owned()],
    )];
    if let Some(path) = sound_file.and_then(Path::to_str) {
        for &player in SYSTEM_BELL_FILE_PLAYERS {
            candidates.push((player, vec![path.to_owned()]));
        }
    }
    candidates
}

#[cfg(not(test))]
fn try_run_bell_player(program: &str, args: &[String]) -> bool {
    match crate::rlimit::command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        Err(err) => {
            tracing::debug!(program, error = %err, "system bell audio player unavailable");
            false
        }
    }
}

#[cfg(not(test))]
fn spawn_audible_system_bell() {
    let _ = std::thread::Builder::new()
        .name("kylver-system-bell".to_owned())
        .spawn(|| {
            let dirs: Vec<&Path> = SYSTEM_BELL_SOUND_DIRS.iter().map(Path::new).collect();
            let sound_file = resolve_system_bell_file_in(&dirs);
            for (program, args) in bell_player_candidates(sound_file.as_deref()) {
                if try_run_bell_player(program, &args) {
                    return;
                }
            }
        });
}

impl KylverState {
    #[must_use]
    pub const fn system_bell_mode(&self) -> SystemBellMode {
        self.system_bell_mode
    }

    pub fn set_system_bell_mode(&mut self, mode: SystemBellMode) {
        self.system_bell_mode = mode;
        if !mode.shows_visual() && self.last_visual_bell.take().is_some() {
            self.needs_redraw = true;
        }
        if !mode.plays_sound() {
            self.pending_bell_event = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_system_bell_player_hook(
        &mut self,
        hook: impl Fn(Option<WindowId>) + Send + Sync + 'static,
    ) {
        self.system_bell_player = SystemBellPlayer::hook(hook);
    }

    #[must_use]
    pub const fn last_visual_bell(&self) -> Option<Instant> {
        self.last_visual_bell
    }

    #[must_use]
    pub const fn last_audible_bell(&self) -> Option<Instant> {
        self.last_audible_bell
    }

    #[must_use]
    pub const fn system_bell_count(&self) -> u64 {
        self.system_bell_count
    }

    #[must_use]
    pub const fn system_bell_sound_count(&self) -> u64 {
        self.system_bell_sound_count
    }

    pub fn take_pending_bell_event(&mut self) -> Option<Option<WindowId>> {
        self.pending_bell_event.take()
    }

    #[must_use]
    pub fn visual_bell_alpha(&self, now: Instant) -> f32 {
        if self.core.is_locked() || !self.system_bell_mode.shows_visual() {
            return 0.0;
        }
        let Some(started) = self.last_visual_bell else {
            return 0.0;
        };
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= VISUAL_BELL_DURATION {
            return 0.0;
        }
        let t = elapsed.as_secs_f32() / VISUAL_BELL_DURATION.as_secs_f32();
        (1.0 - t).clamp(0.0, 1.0)
    }

    pub(super) fn record_visual_bell_pulse(&mut self, now: Instant) {
        if self.core.is_locked() || !self.system_bell_mode.shows_visual() {
            return;
        }
        if self
            .last_visual_bell
            .is_some_and(|prev| now.saturating_duration_since(prev) < BELL_MIN_INTERVAL)
        {
            return;
        }
        self.last_visual_bell = Some(now);
        self.needs_redraw = true;
    }

    fn record_audible_bell(&mut self, target_window: Option<WindowId>, now: Instant) {
        if self.core.is_locked() || !self.system_bell_mode.plays_sound() {
            return;
        }
        if self
            .last_audible_bell
            .is_some_and(|prev| now.saturating_duration_since(prev) < BELL_MIN_INTERVAL)
        {
            return;
        }
        self.last_audible_bell = Some(now);
        self.system_bell_sound_count = self.system_bell_sound_count.saturating_add(1);
        self.pending_bell_event = Some(target_window);
        if !self.headless_mode {
            self.system_bell_player.play(target_window);
        }
    }

    fn resolve_surface_window_id(&self, surface: &WlSurface) -> Option<WindowId> {
        let mut current = surface.clone();
        for _ in 0..MAX_MODAL_CHAIN_DEPTH {
            if let Some(&id) = self.surface_to_window.get(&current.id()) {
                return Some(id);
            }
            let Some(parent) = get_parent(&current) else {
                break;
            };
            if parent.id() == current.id() {
                break;
            }
            current = parent;
        }
        None
    }

    fn record_client_bell_rate_limit(&mut self, cid: ClientId, now: Instant) -> bool {
        if self
            .bell_last_ring_by_client
            .get(&cid)
            .is_some_and(|prev| now.saturating_duration_since(*prev) < BELL_MIN_INTERVAL)
        {
            return false;
        }
        if self.bell_last_ring_by_client.len() >= MAX_BELL_RATE_LIMIT_CLIENTS
            && let Some(oldest_key) = self
                .bell_last_ring_by_client
                .iter()
                .min_by_key(|(_, ts)| **ts)
                .map(|(k, _)| k.clone())
        {
            self.bell_last_ring_by_client.remove(&oldest_key);
        }
        self.bell_last_ring_by_client.insert(cid, now);
        true
    }

    fn accept_bell_rate_limit(&mut self, client_id: Option<ClientId>, now: Instant) -> bool {
        if let Some(cid) = client_id {
            return self.record_client_bell_rate_limit(cid, now);
        }
        if self
            .bell_last_unattributed_ring
            .is_some_and(|prev| now.saturating_duration_since(prev) < BELL_MIN_INTERVAL)
        {
            return false;
        }
        self.bell_last_unattributed_ring = Some(now);
        true
    }

    pub(crate) fn ring_system_bell_at(
        &mut self,
        surface: Option<&WlSurface>,
        now: Instant,
    ) -> bool {
        if self.core.is_locked() {
            return false;
        }
        self.bell_last_ring_by_client
            .retain(|_, ts| now.saturating_duration_since(*ts) < BELL_MIN_INTERVAL);

        let client_id = surface.and_then(|wl| {
            wl.client()
                .or_else(|| self.display_handle.get_client(wl.id()).ok())
                .map(|c| c.id())
        });
        if !self.accept_bell_rate_limit(client_id, now) {
            return false;
        }

        let target_window = surface.and_then(|wl| self.resolve_surface_window_id(wl));
        if let Some(id) = target_window {
            let is_focused_visible = self.core.focused_window() == Some(id)
                && self
                    .core
                    .window(id)
                    .is_some_and(|w| self.core.is_workspace_key_visible(w.workspace_key()));
            if !is_focused_visible {
                self.dispatch(Action::SetUrgent { id, urgent: true });
            }
        }

        self.system_bell_count = self.system_bell_count.saturating_add(1);
        self.record_audible_bell(target_window, now);
        self.record_visual_bell_pulse(now);
        true
    }
}
