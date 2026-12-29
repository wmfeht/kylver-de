// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_shell_core::wayland::{KeyRepeatInfo, TextInputEvent};
use rune::{KeyEvent, KeyModifierState, Mods, PointerButton, TouchPhase, WheelEvent};

use super::{
    HeldKey, LoopData, MAX_SURFACE_DIMENSION, dispatch_pointer_button,
    reconcile_post_frame_recording,
};
use crate::instance::PendingFocusRequest;
use crate::state::SettingsState;
use crate::watcher::ConfigChange;

#[derive(Debug)]
pub(super) struct KeyboardKey {
    pub(super) raw_keycode: u32,
    pub(super) event: KeyEvent,
    pub(super) pressed: bool,
    pub(super) repeats: bool,
}

#[derive(Debug)]
pub(super) enum WindowEvent {
    Configure {
        width: u32,
        height: u32,
        activated: bool,
    },
    ScaleChanged(f32),
    CloseRequested,
    FrameDone {
        slot_idx: u32,
        frame_seq: u32,
    },
    GpuReset,
    PointerMove {
        x: f32,
        y: f32,
    },
    PointerLeave,
    PointerButton {
        x: f32,
        y: f32,
        button: PointerButton,
        pressed: bool,
    },
    PointerScroll(WheelEvent),
    KeyboardEnter,
    KeyboardLeave,
    KeyboardKey(KeyboardKey),
    KeyboardModifiers {
        mods: Mods,
        mod_state: KeyModifierState,
    },
    KeyboardRepeatInfo(KeyRepeatInfo),
    ImeFocus {
        entered: bool,
    },
    ImePreedit {
        text: Option<String>,
        cursor_begin: i32,
        cursor_end: i32,
    },
    ImeCommit {
        text: String,
    },
    ImeDeleteSurrounding {
        before_length: u32,
        after_length: u32,
    },
    Touch {
        id: i32,
        phase: TouchPhase,
        x: f32,
        y: f32,
        time_ms: u32,
    },
}

impl From<TextInputEvent> for WindowEvent {
    fn from(event: TextInputEvent) -> Self {
        match event {
            TextInputEvent::Focus { entered, .. } => Self::ImeFocus { entered },
            TextInputEvent::DeleteSurrounding {
                before_length,
                after_length,
                ..
            } => Self::ImeDeleteSurrounding {
                before_length,
                after_length,
            },
            TextInputEvent::Commit { text, .. } => Self::ImeCommit { text },
            TextInputEvent::Preedit {
                text,
                cursor_begin,
                cursor_end,
                ..
            } => Self::ImePreedit {
                text,
                cursor_begin,
                cursor_end,
            },
        }
    }
}

impl LoopData {
    pub(super) fn dispatch_and_render(&mut self) {
        for event in self.wayland.drain_events() {
            self.apply_event(event);
        }
        self.flush_pending_clipboard_copy();
        // Flush pending protocol replies (such as `xdg_wm_base.pong`,
        // `xdg_surface.ack_configure`, and `zwp_text_input_v3` syncs) promptly even when no frame
        // is committed this tick.
        let _ = self.conn.flush();
        self.poll_and_render();
        self.sync_hardware_poll_timer();
    }

    fn flush_pending_clipboard_copy(&mut self) {
        let mut pending = None;
        let _ = self.runtime.update_state(|state, _| {
            pending = state.take_pending_clipboard_copy();
            false
        });
        let Some(text) = pending else {
            return;
        };
        if !self
            .wayland
            .write_clipboard_utf8(&self.conn, &self.qh, text)
        {
            tracing::warn!("failed to write text to Wayland clipboard");
            let _ = self.runtime.update_state(|state, _| {
                state.report_clipboard_copy_failed();
                true
            });
        }
    }

    fn apply_event(&mut self, event: WindowEvent) {
        use WindowEvent::*;
        match event {
            Configure {
                width,
                height,
                activated,
            } => self.configure(width, height, activated),
            ScaleChanged(scale) => self.change_scale(scale),
            CloseRequested => self.handle_close_requested(),
            FrameDone {
                slot_idx,
                frame_seq,
            } => self.runtime.on_frame_done(slot_idx, frame_seq),
            GpuReset => {
                // Clear any in-flight frame wait so a dropped `frame_done` during compositor
                // GPU recovery cannot permanently stall rendering.
                self.runtime.on_frame_done(0, self.runtime.frame_seq());
                self.runtime.force_full_atlas_resync();
            }
            PointerMove { x, y } => self.runtime.pointer_move(x, y),
            PointerLeave => self.runtime.pointer_leave(),
            PointerButton {
                x,
                y,
                button,
                pressed,
            } => dispatch_pointer_button(&mut self.runtime, x, y, button, pressed),
            PointerScroll(event) => self.runtime.pointer_wheel(event),
            KeyboardEnter => self.runtime.set_keyboard_focus(true),
            KeyboardLeave => {
                self.held_key = None;
                self.runtime.set_keyboard_focus(false);
            }
            KeyboardKey(key) => self.handle_key(key),
            KeyboardModifiers { mods, mod_state } => self.runtime.set_modifiers(mods, mod_state),
            KeyboardRepeatInfo(info) => self.repeat_info = info,
            ImeFocus { entered } => {
                self.runtime.ime_focus(entered);
                if entered {
                    let _ = self.wayland.sync_text_input(self.runtime.ime_state());
                }
            }
            ImePreedit {
                text,
                cursor_begin,
                cursor_end,
            } => self.runtime.ime_preedit(text, cursor_begin, cursor_end),
            ImeCommit { text } => self.runtime.ime_commit(text),
            ImeDeleteSurrounding {
                before_length,
                after_length,
            } => self
                .runtime
                .ime_delete_surrounding(before_length, after_length),
            Touch {
                id,
                phase,
                x,
                y,
                time_ms,
            } => self.runtime.touch(id, phase, x, y, time_ms),
        }
    }

    fn handle_close_requested(&mut self) {
        let _ = self.runtime.update_state(|state, tx| {
            state.flush_pending_slider_commits(tx);
            state.notify_calibration_window_closed();
            state.clear_display_identify();
            state.stop_audio_mic_monitor();
            false
        });
        self.loop_signal.stop();
    }

    fn configure(&mut self, width: u32, height: u32, activated: bool) {
        if width > 0 && height > 0 {
            self.logical_width = width.clamp(1, MAX_SURFACE_DIMENSION);
            self.logical_height = height.clamp(1, MAX_SURFACE_DIMENSION);
            self.update_viewport();
        }
        let _ = self.runtime.update_state(|state, _| {
            let prev = state.window_active;
            state.set_window_active(activated);
            prev != activated
        });
    }

    fn change_scale(&mut self, scale: f32) {
        if (self.scale - scale).abs() > 0.001 {
            self.scale = scale;
            self.update_viewport();
        }
    }

    fn update_viewport(&mut self) {
        self.runtime.set_viewport(
            (self.logical_width as f32, self.logical_height as f32),
            self.scale,
        );
    }

    fn handle_key(&mut self, key: KeyboardKey) {
        let is_recording = self
            .runtime
            .inspect_state(|s| s.is_recording_shortcut() && !s.has_focused_text_input());
        if is_recording {
            if key.pressed {
                let _ = self
                    .runtime
                    .update_state(|state, tx| state.handle_key(&key.event, tx));
            }
            self.held_key = None;
            return;
        }
        if key.pressed && self.try_paste(&key.event) {
            return;
        }
        let _ = self
            .runtime
            .key_event(key.event.clone(), key.pressed, false);
        self.update_repeat(key);
    }

    fn try_paste(&mut self, event: &KeyEvent) -> bool {
        if !matches!(event.key, rune::Key::Command('v')) {
            return false;
        }
        let Some(pasted) = self
            .wayland
            .read_clipboard_utf8(&self.conn)
            .filter(|text| !text.is_empty())
        else {
            return false;
        };
        self.runtime.key_event(
            KeyEvent {
                key: rune::Key::Text(pasted),
                mods: Mods::default(),
            },
            true,
            false,
        );
        true
    }

    fn update_repeat(&mut self, key: KeyboardKey) {
        let KeyboardKey {
            raw_keycode,
            event,
            pressed,
            repeats,
        } = key;
        if pressed {
            if !repeats || self.repeat_info.rate_hz <= 0 {
                return;
            }
            let delay = Duration::from_millis(self.repeat_info.delay_ms.max(100) as u64);
            self.held_key = Some(HeldKey {
                raw_keycode,
                event,
                next_repeat: Instant::now() + delay,
            });
        } else if self
            .held_key
            .as_ref()
            .is_some_and(|h| h.raw_keycode == raw_keycode)
        {
            self.held_key = None;
        }
    }

    pub(super) fn tick_key_repeat(&mut self) {
        let now = Instant::now();
        let Some(held) = self.held_key.as_mut() else {
            return;
        };
        if now < held.next_repeat || self.repeat_info.rate_hz <= 0 {
            return;
        }
        let interval =
            Duration::from_millis((1000 / self.repeat_info.rate_hz.max(1)).max(15) as u64);
        let ev = held.event.clone();
        held.next_repeat = now + interval;
        let _ = self.runtime.key_event(ev, true, true);
    }

    fn prepare_a11y_frame(&mut self) {
        let _ = self.a11y.dispatch_pending(&mut self.runtime);
        self.flush_pending_clipboard_copy();
        if self.a11y.needs_update() {
            self.runtime.mark_dirty();
        }
        #[cfg(all(feature = "private-qa", debug_assertions))]
        if self
            .wayland
            .pixels
            .as_ref()
            .is_some_and(super::pixels::Frames::needs_inspection)
        {
            self.runtime.mark_dirty();
        }
    }

    pub(super) fn poll_and_render(&mut self) {
        let _ = self.runtime.update_state(SettingsState::poll);

        let should_close = self.runtime.inspect_state(|s| s.should_close);
        if should_close {
            self.loop_signal.stop();
            return;
        }

        if !self.wayland.configured {
            return;
        }

        self.prepare_a11y_frame();

        if self.runtime.has_frame_in_flight() || !self.runtime.needs_frame() {
            return;
        }

        #[cfg(all(feature = "private-qa", debug_assertions))]
        if self
            .wayland
            .pixels
            .as_ref()
            .is_some_and(|frames| !frames.ready())
        {
            return;
        }

        let now = Instant::now();
        let dt = now.duration_since(self.last_frame_at).as_secs_f64();
        self.last_frame_at = now;

        let glass = self.runtime.inspect_state(|s| s.glass_spec());
        match self.runtime.step_frame(dt, glass) {
            Ok(Some(meta)) => {
                let _ = reconcile_post_frame_recording(&mut self.runtime);
                let _ = self.wayland.sync_text_input(self.runtime.ime_state());
                if self.runtime.take_ring_reattach() {
                    self.rune_surface
                        .attach_ring(self.runtime.ring_fd(), self.runtime.ring_byte_size());
                }
                let w = self.logical_width.max(1);
                let h = self.logical_height.max(1);
                #[cfg(all(feature = "private-qa", debug_assertions))]
                if let Some(frames) = &mut self.wayland.pixels
                    && !frames.attach(&self.wl_surface, self.runtime.runtime(), w, h, self.scale)
                {
                    self.loop_signal.stop();
                    return;
                }
                if wayland_client::Proxy::version(&self.rune_surface) >= 2 {
                    self.rune_surface
                        .set_render_scale((self.scale * 120.0).round().max(1.0) as u32);
                }
                self.rune_surface.commit_frame(
                    meta.slot_idx,
                    meta.frame_seq,
                    meta.instance_count,
                    meta.atlas_dirty_y_start,
                    meta.atlas_dirty_y_end,
                    meta.atlas_width,
                    meta.atlas_height,
                    w,
                    h,
                    meta.glass.blur_px,
                    u32::from(meta.glass.opacity_u8),
                    u32::from(meta.wants_next_frame),
                );
                self.xdg_surface
                    .set_window_geometry(0, 0, w as i32, h as i32);
                self.wl_surface.commit();
                let _ = self.conn.flush();
                self.a11y.update(self.runtime.runtime(), w, h);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::error!(error = %err, "failed to step kylver-settings frame");
            }
        }
    }

    pub(super) fn handle_focus_request(&mut self, pending: PendingFocusRequest) {
        let target = pending.target();
        let mut focus_result = Ok(());
        let _ = self.runtime.update_state(|state, _| {
            if let Some(target) = target.as_ref() {
                state.apply_page_target(target);
            }
            focus_result = state.host.focus_settings_window();
            true
        });
        if let Err(ref err) = focus_result {
            tracing::warn!(error = %err, "failed to activate kylver-settings window");
        }
        pending.acknowledge(focus_result);
        let _ = self.runtime.update_state(|state, tx| {
            state.refresh_from_host();
            if let Some(target) = target.as_ref() {
                state.apply_page_target(target);
            }
            state.flush_pending_page_scroll(tx);
            if state.pending_font_sync {
                state.pending_font_sync = false;
                state.sync_font_families(tx);
            }
            true
        });
        self.poll_and_render();
        self.sync_hardware_poll_timer();
    }

    pub(super) fn handle_config_change(&mut self, change: ConfigChange) {
        let _ = self.runtime.update_state(|state, tx| {
            state.reload_for_change(change);
            if state.pending_font_sync {
                state.pending_font_sync = false;
                state.sync_font_families(tx);
            }
            true
        });
        self.poll_and_render();
        self.sync_hardware_poll_timer();
    }
}
