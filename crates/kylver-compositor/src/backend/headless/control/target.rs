// SPDX-License-Identifier: MIT

use kylver_core::WindowId;
use kylver_protocol::ipc::{CompositorSnapshot, SceneTarget};
use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{FilterResult, ModifiersState},
    reexports::wayland_server::Resource,
    utils::SERIAL_COUNTER,
};

use super::{HeadlessControl, HeadlessHandle, LoopData};
use crate::{focus::FocusTarget, state::KylverState};

impl HeadlessHandle {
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
        keys: Vec<(u32, bool)>,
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

fn valid_keys(keys: &[(u32, bool)]) -> bool {
    (1..=256).contains(&keys.len())
        && keys.iter().all(|&(key, shift)| match key {
            2..=13 | 16..=27 | 30..=41 | 43..=53 => true,
            1 | 14 | 28 | 57 => !shift,
            _ => false,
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
            .any(|w| w.id == window_id && w.focused && !w.stashed && !w.settling)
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

impl LoopData {
    pub(super) fn sample_window(&self, window: WindowId) -> Option<u64> {
        let state = &self.state;
        let managed = state.core.window(window)?;
        if state.capture_blocked()
            || !state.core.is_dpms_on()
            || !state.is_window_visible(window)
            || state.core.is_overview_active()
            || managed.committed_size.width <= 0
            || managed.committed_size.height <= 0
            || managed.stashed
            || managed.desired_pose.hidden
        {
            return None;
        }
        let surface = state.windows.get(&window)?.as_wayland()?.wl_surface();
        if !surface.is_alive() {
            return None;
        }
        crate::backend::scene::headless_frame_id(surface)
    }

    pub(super) fn capture_window(
        &self,
        window: WindowId,
        revision: u64,
    ) -> Option<(u64, image::RgbaImage)> {
        if self.state.capture_blocked()
            || self.state.track_renderer_buffers
            || !scene_ready(&self.state.compositor_snapshot(), window.0, revision)
            || !keyboard_ready(&self.state, window)
        {
            return None;
        }
        let surface = self.state.windows.get(&window)?.as_wayland()?.wl_surface();
        let pixels = crate::backend::scene::headless_surface_pixels(surface)?;
        Some((crate::backend::scene::headless_frame_id(surface)?, pixels))
    }

    pub(super) fn target_keys(
        &mut self,
        window: WindowId,
        revision: u64,
        dry_run: bool,
        keys: &[(u32, bool)],
    ) -> bool {
        if !scene_ready(&self.state.compositor_snapshot(), window.0, revision)
            || !keyboard_ready(&self.state, window)
        {
            return false;
        }
        if !dry_run {
            // One calloop turn keeps focus fixed through every release. Skip global bindings.
            for &(key, shift) in keys {
                self.tap(key, shift);
            }
        }
        true
    }

    fn tap(&mut self, key: u32, shift: bool) {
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
        const LEFT_SHIFT: u32 = 42;
        if shift {
            send(LEFT_SHIFT, KeyState::Pressed);
        }
        send(key, KeyState::Pressed);
        send(key, KeyState::Released);
        if shift {
            send(LEFT_SHIFT, KeyState::Released);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::ipc::{WindowSummary, XkbLayoutEntry};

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
        assert!(!valid_keys(&[]));
        assert!(valid_keys(&[(2, true); 256]));
        assert!(!valid_keys(&[(30, false); 257]));
        assert!(valid_keys(&[
            (1, false),
            (14, false),
            (28, false),
            (57, false)
        ]));
        for disallowed in [1, 14, 15, 28, 29, 42, 54, 56, 57, 58, 125, u32::MAX] {
            assert!(!valid_keys(&[(30, false), (disallowed, true)]));
        }
    }
}
