// SPDX-License-Identifier: MIT

//! Route seat input to panel drivers and coordinate keyboard, hover and IME focus.

use std::time::{Duration, Instant};

use wayland_client::backend::ObjectId;

use crate::surface::{PanelDriver, PanelImeState, ShellDispatcher, TOOLTIP_SURFACE_ID};

use super::panels::guard_panel_call;
use super::transport::{HostTransport, SurfaceKey};
use super::{HeldRepeatKey, HostRuntime, KeyInput, PointerClick};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn clear_held_repeat_for_surface(&mut self, surface_key: &SurfaceKey) {
        if self
            .held_repeat
            .as_ref()
            .is_some_and(|held| &held.surface_key == surface_key)
        {
            self.held_repeat = None;
        }
    }

    pub(super) fn clear_panel_focus(&mut self, panel_id: &str) {
        if self.focused_keyboard_panel.as_deref() == Some(panel_id) {
            self.focused_keyboard_panel = None;
        }
        if self.focused_ime_panel.as_deref() == Some(panel_id) {
            self.focused_ime_panel = None;
        }
    }

    pub(super) fn clear_hover(&mut self, panel_id: &str) -> bool {
        let cleared_hover = self.hovered_panel_id.as_deref() == Some(panel_id);
        if cleared_hover {
            self.hovered_panel_id = None;
            self.hovered_panel_surface = None;
        }
        cleared_hover
    }

    pub(super) fn dispatch_input(
        &mut self,
        key: SurfaceKey,
        op: &str,
        call: impl FnOnce(&mut dyn PanelDriver, &ShellDispatcher),
    ) {
        if let Some(id) = self.wayland.panel_id_for_surface(&key).map(str::to_owned) {
            self.panel_input(&id, op, call);
        }
    }

    pub(super) fn panel_input(
        &mut self,
        id: &str,
        op: &str,
        call: impl FnOnce(&mut dyn PanelDriver, &ShellDispatcher),
    ) {
        if let Some(panel) = self.panels.get_mut(id)
            && guard_panel_call(id, op, || call(&mut *panel.driver, &self.dispatcher)).is_none()
        {
            self.recover_from_panel_panic(id);
        }
    }

    pub(super) fn handle_pointer_move_at(
        &mut self,
        key: SurfaceKey,
        (x, y): (f32, f32),
        now: Instant,
    ) {
        let Some(panel_id) = self.wayland.panel_id_for_surface(&key).map(str::to_owned) else {
            return;
        };
        if panel_id != TOOLTIP_SURFACE_ID {
            self.hovered_panel_id = Some(panel_id.clone());
            self.hovered_panel_surface = Some(key);
            self.refresh_hover(&panel_id, now);
        }
        self.panel_input(&panel_id, "on_pointer_move", |driver, _| {
            driver.on_pointer_move(x, y)
        });
    }

    fn refresh_hover(&mut self, panel_id: &str, now: Instant) {
        if let Some(req) = self.tooltips.pending_or_visible_request() {
            if self.tooltip_source_panel_id.as_deref() == Some(panel_id) {
                self.tooltips.hover_heartbeat(&req.owner_id, now);
            } else {
                self.dismiss_tooltip_at(now, true);
            }
        }
    }

    pub(super) fn handle_pointer_leave_at(&mut self, key: SurfaceKey, now: Instant) {
        let matched_panel_id = self.wayland.panel_id_for_surface(&key).map(str::to_owned);
        let is_tooltip_surface = matched_panel_id.as_deref() == Some(TOOLTIP_SURFACE_ID);

        if !is_tooltip_surface {
            self.leave_hover(&key, matched_panel_id.as_deref(), now);
        }
        if let Some(id) = matched_panel_id {
            self.panel_input(&id, "on_pointer_leave", |driver, _| {
                driver.on_pointer_leave()
            });
        }
    }

    fn leave_hover(&mut self, key: &SurfaceKey, id: Option<&str>, now: Instant) {
        let matches_hovered = self.hovered_panel_surface.as_ref() == Some(key)
            || id.is_some_and(|id| self.hovered_panel_id.as_deref() == Some(id));
        let matches_source =
            id.is_some_and(|id| self.tooltip_source_panel_id.as_deref() == Some(id));
        if matches_hovered {
            self.hovered_panel_id = None;
            self.hovered_panel_surface = None;
        }
        if matches_hovered || matches_source {
            self.dismiss_tooltip_at(now, true);
        }
    }

    pub(super) fn handle_pointer_button_at(
        &mut self,
        key: SurfaceKey,
        click: PointerClick,
        now: Instant,
    ) {
        let PointerClick {
            x,
            y,
            button,
            pressed,
        } = click;
        if pressed {
            self.dismiss_tooltip_at(now, false);
        }
        self.dispatch_input(key, "on_pointer_button", |driver, _| {
            driver.on_pointer_button(x, y, button, pressed)
        });
    }

    pub(super) fn handle_keyboard_key(&mut self, surface_key: SurfaceKey, input: KeyInput) {
        let KeyInput {
            raw_keycode,
            event,
            pressed,
            repeats,
        } = input;
        if pressed {
            let repeat_info = self.wayland.repeat_info();
            if repeats && repeat_info.rate_hz > 0 {
                let delay = Duration::from_millis(repeat_info.delay_ms.max(1) as u64);
                self.held_repeat = Some(HeldRepeatKey {
                    surface_key: surface_key.clone(),
                    raw_keycode,
                    event: event.clone(),
                    next_fire: Instant::now() + delay,
                });
            } else {
                self.held_repeat = None;
            }
        } else if self
            .held_repeat
            .as_ref()
            .is_some_and(|held| held.raw_keycode == raw_keycode)
        {
            self.held_repeat = None;
        }
        self.dispatch_input(surface_key, "on_key", |driver, dispatcher| {
            let _ = driver.on_key(event, pressed, false, dispatcher);
        });
    }

    pub(super) fn keyboard_focus(&mut self, key: SurfaceKey, entered: bool) {
        if !entered {
            self.clear_held_repeat_for_surface(&key);
        }
        let Some(id) = self.wayland.panel_id_for_surface(&key).map(str::to_owned) else {
            return;
        };
        if entered {
            self.focused_keyboard_panel = Some(id.clone());
            self.panel_input(&id, "on_keyboard_enter", |driver, _| {
                driver.on_keyboard_enter()
            });
        } else {
            if self.focused_keyboard_panel.as_deref() == Some(&id) {
                self.focused_keyboard_panel = None;
            }
            self.panel_input(&id, "on_keyboard_leave", |driver, _| {
                driver.on_keyboard_leave()
            });
        }
    }

    pub(super) fn ime_focus(&mut self, surface_id: ObjectId, entered: bool) {
        let key = SurfaceKey::Wayland(surface_id);
        if let Some(panel_id) = self.wayland.panel_id_for_surface(&key).map(str::to_owned) {
            if entered {
                self.focused_ime_panel = Some(panel_id.clone());
            } else if self.focused_ime_panel.as_deref() == Some(panel_id.as_str()) {
                self.focused_ime_panel = None;
            }
            if let Some(panel) = self.panels.get_mut(&panel_id)
                && guard_panel_call(&panel_id, "on_ime_focus", || {
                    panel.driver.on_ime_focus(entered);
                })
                .is_none()
            {
                self.recover_from_panel_panic(&panel_id);
            } else if entered {
                self.sync_focused_panel_text_input();
            }
        }
    }

    pub(super) fn sync_focused_panel_text_input(&mut self) {
        let Some(panel_id) = self
            .focused_ime_panel
            .as_deref()
            .or(self.focused_keyboard_panel.as_deref())
            .map(str::to_owned)
        else {
            return;
        };

        let ime_state = match self.panels.get(&panel_id) {
            Some(panel) => {
                let visible =
                    guard_panel_call(&panel_id, "is_visible", || panel.driver.is_visible())
                        .unwrap_or(false);
                if visible {
                    guard_panel_call(&panel_id, "ime_state", || panel.driver.ime_state())
                        .unwrap_or_default()
                } else {
                    PanelImeState::default()
                }
            }
            None => PanelImeState::default(),
        };

        let _ = self.wayland.sync_text_input(
            ime_state.enabled,
            ime_state.secure,
            ime_state.cursor_rect,
        );
    }
}
