// SPDX-License-Identifier: MIT

use kylver_core::WindowId;
use kylver_protocol::automation::command::Modifier;
use kylver_protocol::ipc::{CompositorSnapshot, SceneTarget};
use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{FilterResult, ModifiersState},
    reexports::wayland_server::{Client, Resource},
    utils::SERIAL_COUNTER,
};

use super::{HeadlessControl, HeadlessHandle, LoopData, RecordingFrame, WindowSample, click};
use crate::{
    backend::scene::{HeadlessFrame, headless_frame},
    focus::FocusTarget,
    state::{ClientState, KylverState},
};

impl HeadlessHandle {
    pub fn application_slot(&self, window: WindowId) -> anyhow::Result<Option<u8>> {
        self.query_slot(window, None)
    }

    pub fn dialog_owner(&self, dialog: WindowId, parent: WindowId) -> anyhow::Result<Option<u8>> {
        self.query_slot(dialog, Some(parent))
    }

    fn query_slot(&self, window: WindowId, parent: Option<WindowId>) -> anyhow::Result<Option<u8>> {
        self.request(
            |reply| HeadlessControl::ApplicationSlot {
                window,
                parent,
                reply,
            },
            "headless compositor exited during application lookup",
        )
    }

    pub fn recording_frame(&self, roots: &[u64]) -> anyhow::Result<RecordingFrame> {
        let (reply, rx) = std::sync::mpsc::channel();
        self.send_control(HeadlessControl::Record {
            roots: roots.to_vec(),
            reply,
        })?;
        Ok(rx.recv_timeout(std::time::Duration::from_secs(1))?)
    }

    pub fn capture_window(
        &self,
        window: WindowId,
        revision: u64,
    ) -> anyhow::Result<Option<(u64, image::RgbaImage)>> {
        self.request(
            |reply| HeadlessControl::CaptureWindow {
                window,
                revision,
                reply,
            },
            "headless compositor exited during window capture",
        )
    }

    pub fn send_window_keys(
        &self,
        window: WindowId,
        revision: u64,
        dry_run: bool,
        keys: Vec<(u32, Option<Modifier>)>,
    ) -> anyhow::Result<bool> {
        if !valid_keys(&keys) {
            return Ok(false);
        }
        self.request(
            |reply| HeadlessControl::TargetKeys {
                window,
                revision,
                dry_run,
                keys,
                reply,
            },
            "headless compositor exited during targeted input",
        )
    }
}

fn valid_keys(keys: &[(u32, Option<Modifier>)]) -> bool {
    (1..=256).contains(&keys.len())
        && keys.iter().all(|&(key, modifier)| match modifier {
            Some(Modifier::Ctrl) => matches!(key, 30 | 33 | 38),
            Some(Modifier::Alt | Modifier::Super) => false,
            None | Some(Modifier::Shift) => match key {
                2..=13 | 15..=27 | 30..=41 | 43..=53 => true,
                1 | 14 | 28 | 57 | 60 | 102..=109 | 111 => modifier.is_none(),
                _ => false,
            },
        })
}

fn scene_ready(scene: &CompositorSnapshot, window_id: u64, revision: u64) -> bool {
    let keyboard = &scene.input.keyboard;
    let layout = keyboard.layouts.get(keyboard.active_index as usize);
    !scene.locked
        && scene.dpms_on
        && !scene.settling
        && scene.structural_revision == revision
        && scene.focused_window_id == Some(window_id)
        && scene.keyboard_owner == Some(SceneTarget::Window { window_id })
        && scene
            .blocking_modal
            .as_ref()
            .is_none_or(|m| *m == SceneTarget::Window { window_id })
        && scene.overview.as_ref().is_none_or(|o| !o.active)
        && keyboard.options.is_empty()
        && layout.is_some_and(|entry| entry.code == "us" && entry.variant.is_empty())
        && scene
            .windows
            .iter()
            .any(|w| w.id == window_id && w.focused && !w.is_hidden() && !w.settling)
}

fn keyboard_ready(state: &KylverState, window: WindowId) -> bool {
    let Some(toplevel) = state.windows.get(&window).and_then(|w| w.as_wayland()) else {
        return false;
    };
    let surface = toplevel.wl_surface();
    let keyboard = &state.keyboard;
    surface.is_alive()
        && state
            .core
            .window(window)
            .is_some_and(|w| w.committed_size.width > 0 && w.committed_size.height > 0)
        && state.is_window_visible(window)
        && keyboard.current_focus() == Some(FocusTarget::Wayland(surface.clone()))
        && !keyboard.is_grabbed()
        && keyboard.pressed_keys().is_empty()
        && keyboard.modifier_state() == ModifiersState::default()
}

fn bound_roots(
    roots: &[u64],
    scene: &CompositorSnapshot,
    slot: impl Fn(WindowId) -> Option<u8>,
) -> bool {
    (1..=3).contains(&roots.len())
        && roots.len() == scene.windows.len()
        && roots.iter().enumerate().all(|(i, &id)| {
            !roots[..i].contains(&id)
                && scene
                    .windows
                    .iter()
                    .any(|w| w.id == id && w.modal_parent.is_none())
                && (roots.len() == 1 || slot(WindowId(id)) == Some(i as u8 + 1))
        })
}

impl LoopData {
    pub(super) fn recording_frame(&self, roots: &[u64]) -> RecordingFrame {
        let scene = self.state.compositor_snapshot();
        if !bound_roots(roots, &scene, |window| self.application_slot(window, None)) {
            return RecordingFrame::Unbound;
        }
        let Some(id) = scene.focused_window_id else {
            return RecordingFrame::Blocked;
        };
        if !roots.contains(&id)
            || scene.blocking_modal.is_some()
            || scene.pointer_target == Some(SceneTarget::Protected)
            || click::pointer_blocked(&self.state)
        {
            return RecordingFrame::Blocked;
        }
        match self.capture_window(WindowId(id), scene.structural_revision) {
            Some((_, pixels)) => RecordingFrame::Pixels(pixels),
            None => RecordingFrame::Blocked,
        }
    }

    pub(super) fn window_client(&self, window: WindowId) -> Option<Client> {
        self.state.core.window(window)?;
        let toplevel = self.state.windows.get(&window)?.as_wayland()?;
        toplevel.alive().then_some(())?;
        toplevel.wl_surface().client()
    }

    pub(super) fn application_slot(
        &self,
        window: WindowId,
        parent: Option<WindowId>,
    ) -> Option<u8> {
        let client = self.window_client(window)?;
        if let Some(parent) = parent
            && (parent == window
                || !self.state.modal_windows.contains(&window)
                || self.state.modal_parent_window(window) != Some(parent)
                || self.window_client(parent)?.id() != client.id())
        {
            return None;
        }
        let context = client
            .get_data::<ClientState>()?
            .security_context
            .as_ref()?;
        if context.sandbox_engine.as_deref() != Some("kylver-dev-driver")
            || context.app_id.as_deref() != Some("org.kylver.DevelopmentApplication")
        {
            return None;
        }
        match context.instance_id.as_deref()? {
            "1" => Some(1),
            "2" => Some(2),
            "3" => Some(3),
            _ => None,
        }
    }

    pub(super) fn sample_window(&self, window: WindowId) -> Option<WindowSample> {
        let state = &self.state;
        let managed = state.core.window(window)?;
        if state.capture_blocked()
            || !state.core.is_dpms_on()
            || !state.is_window_visible(window)
            || state.core.is_overview_active()
            || managed.is_hidden()
            || managed.desired_pose.hidden
        {
            return None;
        }
        let surface = state.windows.get(&window)?.as_wayland()?.wl_surface();
        if !surface.is_alive() {
            return None;
        }
        let size = managed.committed_size;
        if size.width <= 0 || size.height <= 0 {
            return (size.width == 0
                && size.height == 0
                && crate::state::awaiting_first_buffer(surface))
            .then_some(WindowSample::Pending);
        }
        Some(WindowSample::Frame(headless_frame(surface)?.id))
    }

    pub(super) fn capture_window(
        &self,
        window: WindowId,
        revision: u64,
    ) -> Option<(HeadlessFrame, image::RgbaImage)> {
        if self.state.capture_blocked()
            || self.state.track_renderer_buffers
            || !scene_ready(&self.state.compositor_snapshot(), window.0, revision)
            || !keyboard_ready(&self.state, window)
        {
            return None;
        }
        let surface = self.state.windows.get(&window)?.as_wayland()?.wl_surface();
        let pixels = crate::backend::scene::headless_surface_pixels(surface)?;
        Some((headless_frame(surface)?, pixels))
    }

    pub(super) fn target_keys(
        &mut self,
        window: WindowId,
        revision: u64,
        dry_run: bool,
        keys: &[(u32, Option<Modifier>)],
    ) -> bool {
        if !scene_ready(&self.state.compositor_snapshot(), window.0, revision)
            || !keyboard_ready(&self.state, window)
        {
            return false;
        }
        if !dry_run {
            // One calloop turn keeps focus fixed through every release. Skip global bindings.
            for &(key, modifier) in keys {
                self.tap(key, modifier);
            }
        }
        true
    }

    fn tap(&mut self, key: u32, modifier: Option<Modifier>) {
        let keyboard = self.state.keyboard.clone();
        let time = self.input_time_ms();
        let mut send = |code: u32, state| {
            keyboard.input::<(), _>(
                &mut self.state,
                Keycode::new(code + 8),
                state,
                SERIAL_COUNTER.next_serial(),
                time,
                |_, _, _| FilterResult::Forward,
            );
        };
        let modifier = match modifier {
            Some(Modifier::Shift) => Some(42),
            Some(Modifier::Ctrl) => Some(29),
            Some(Modifier::Alt | Modifier::Super) => return,
            None => None,
        };
        if let Some(code) = modifier {
            send(code, KeyState::Pressed);
        }
        send(key, KeyState::Pressed);
        send(key, KeyState::Released);
        if let Some(code) = modifier {
            send(code, KeyState::Released);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::ipc::{WindowSummary, XkbLayoutEntry};

    #[test]
    fn recording_requires_the_exact_root_set_and_original_slots() {
        let mut scene = CompositorSnapshot::default();
        let slot = |WindowId(id)| match id {
            7 => Some(1),
            9 => Some(2),
            _ => None,
        };
        assert!(!bound_roots(&[], &scene, slot));
        scene.windows.push(WindowSummary {
            id: 9,
            ..WindowSummary::default()
        });
        assert!(bound_roots(&[9], &scene, |_| None));
        scene.windows.push(WindowSummary {
            id: 7,
            ..WindowSummary::default()
        });
        assert!(bound_roots(&[7, 9], &scene, slot));
        assert!(!bound_roots(&[7, 9], &scene, |_| None));
        for invalid in [&[7][..], &[7, 7], &[7, 10], &[9, 7], &[7, 9, 10, 11]] {
            assert!(!bound_roots(invalid, &scene, slot));
        }
        scene.windows[0].modal_parent = Some(7);
        assert!(!bound_roots(&[7, 9], &scene, slot));
    }

    #[test]
    fn targeted_input_accepts_the_focused_dialog_but_no_other_blocker() {
        let target = SceneTarget::Window { window_id: 5 };
        let mut scene = CompositorSnapshot {
            structural_revision: 9,
            focused_window_id: Some(5),
            keyboard_owner: Some(target.clone()),
            blocking_modal: Some(target),
            windows: vec![WindowSummary {
                id: 5,
                focused: true,
                ..WindowSummary::default()
            }],
            ..CompositorSnapshot::default()
        };
        scene.input.keyboard.layouts.push(XkbLayoutEntry {
            code: "us".into(),
            ..XkbLayoutEntry::default()
        });
        assert!(scene_ready(&scene, 5, 9));
        for blocker in [SceneTarget::Window { window_id: 6 }, SceneTarget::Protected] {
            scene.blocking_modal = Some(blocker);
            assert!(!scene_ready(&scene, 5, 9));
        }
        scene.blocking_modal = None;
        scene.locked = true;
        assert!(!scene_ready(&scene, 5, 9));
        scene.locked = false;
        scene.input.keyboard.layouts[0].variant = "dvorak".into();
        assert!(!scene_ready(&scene, 5, 9));
    }

    #[test]
    fn targeted_input_requires_complete_bounded_us_taps() {
        let shift = Some(Modifier::Shift);
        let ctrl = Some(Modifier::Ctrl);
        assert!(!valid_keys(&[]));
        assert!(valid_keys(&[(2, shift); 256]));
        assert!(!valid_keys(&[(30, None); 257]));
        assert!(valid_keys(&[(1, None), (14, None), (28, None), (57, None)]));
        assert!(valid_keys(&[
            (15, shift),
            (60, None),
            (30, ctrl),
            (33, ctrl),
            (38, ctrl)
        ]));
        for disallowed in [
            1,
            14,
            28,
            29,
            42,
            54,
            56,
            57,
            58,
            60,
            102,
            111,
            125,
            u32::MAX,
        ] {
            assert!(!valid_keys(&[(30, None), (disallowed, shift)]));
        }
        for modifier in [ctrl, Some(Modifier::Alt), Some(Modifier::Super)] {
            assert!(!valid_keys(&[(30, None), (17, modifier)]));
        }
        assert!(!valid_keys(&[(30, Some(Modifier::Super))]));
    }
}
