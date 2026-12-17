// SPDX-License-Identifier: MIT

//! XKB interpretation, repeat pacing and lock surface focus.

use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use kylver_services::zeroize_bytes;
use wayland_client::WEnum;
use wayland_client::protocol::wl_keyboard::{self, KeyState, KeymapFormat};

use super::*;
use crate::wayland::translate_linux_button;

impl WaylandLockState {
    pub(super) fn ensure_default_keymap(&mut self) {
        if self.xkb_state.is_some() {
            return;
        }
        if let Some(keymap) = xkb::Keymap::new_from_names(
            &self.xkb_context,
            "",
            "",
            "",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        ) {
            self.install_keymap(keymap);
        }
    }

    fn install_keymap(&mut self, keymap: xkb::Keymap) {
        let xkb_state = xkb::State::new(&keymap);
        self.xkb_layout_name = extract_xkb_layout_badge(&keymap, 0);
        self.xkb_keymap = Some(keymap);
        self.xkb_state = Some(xkb_state);
    }

    fn read_keymap(&mut self, fd: OwnedFd, size: usize) {
        if !(1..=MAX_KEYMAP_BYTES).contains(&size) {
            return;
        }
        let file = File::from(fd);
        let mut buf = vec![0u8; size];
        if file.read_exact_at(&mut buf, 0).is_err() {
            return;
        }
        if let Some(nul) = buf.iter().position(|&b| b == 0) {
            buf.truncate(nul);
        }
        if let Ok(keymap_str) = String::from_utf8(buf)
            && let Some(keymap) = xkb::Keymap::new_from_string(
                &self.xkb_context,
                keymap_str,
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
        {
            self.install_keymap(keymap);
        }
    }

    pub(super) fn cancel_key_repeat(&mut self) {
        self.repeat_key = None;
        if let Some(token) = self.repeat_timer_token.take() {
            self.loop_handle.remove(token);
        }
    }

    fn key_repeats(&self, key: u32) -> bool {
        let keycode = xkb::Keycode::new(key.saturating_add(8));
        let Some(keymap) = &self.xkb_keymap else {
            return false;
        };
        if !keymap.key_repeats(keycode) {
            return false;
        }
        if let Some(xkb_state) = &self.xkb_state {
            let sym = xkb_state.key_get_one_sym(keycode);
            if matches!(
                sym,
                xkb::Keysym::Return | xkb::Keysym::KP_Enter | xkb::Keysym::Escape
            ) {
                return false;
            }
        }
        true
    }

    fn arm_key_repeat(&mut self, key: u32, qh: &QueueHandle<Self>) {
        self.cancel_key_repeat();
        if self.compositor_sends_repeat || self.repeat_rate <= 0 {
            return;
        }
        if !self.key_repeats(key) {
            return;
        }
        let delay = Duration::from_millis(self.repeat_delay_ms.max(0) as u64);
        let period_ns = (1_000_000_000u64 / (self.repeat_rate as u64)).max(1_000_000);
        let period = Duration::from_nanos(period_ns);
        let qh_rep = qh.clone();

        if let Ok(token) = self
            .loop_handle
            .insert_source(Timer::from_duration(delay), move |_, _, st| {
                st.repeat_tick(key, period, &qh_rep)
            })
        {
            self.repeat_key = Some(key);
            self.repeat_timer_token = Some(token);
        }
    }

    fn repeat_tick(&mut self, key: u32, period: Duration, qh: &QueueHandle<Self>) -> TimeoutAction {
        if self.repeat_key == Some(key) && !self.should_exit {
            self.handle_key_press(key, true, qh);
            if self.repeat_key == Some(key) && !self.should_exit {
                return TimeoutAction::ToDuration(period);
            }
        }
        self.repeat_timer_token = None;
        TimeoutAction::Drop
    }

    fn handle_key_press(&mut self, key: u32, is_repeat: bool, qh: &QueueHandle<Self>) {
        self.ensure_default_keymap();
        let Some(xkb_state) = &self.xkb_state else {
            return;
        };
        // Wayland delivers Linux evdev keycodes; XKB keycodes are `evdev + 8`.
        let keycode = xkb::Keycode::new(key.saturating_add(8));
        let keysym = xkb_state.key_get_one_sym(keycode);
        let modifiers = KeyModifiers::read(xkb_state);
        let changed = match keysym {
            xkb::Keysym::Return | xkb::Keysym::KP_Enter if !is_repeat => {
                self.submit_password(qh);
                return;
            }
            xkb::Keysym::BackSpace => self.erase_password(modifiers.ctrl),
            xkb::Keysym::Escape if !is_repeat => self.cancel_entry(),
            xkb::Keysym::u | xkb::Keysym::U | xkb::Keysym::w | xkb::Keysym::W if modifiers.ctrl => {
                self.machine().on_clear()
            }
            _ if modifiers.accepts_text() => self.enter_text(xkb_state.key_get_utf8(keycode)),
            _ => false,
        };
        if changed {
            self.repaint_primary_surface(qh);
        }
    }

    fn erase_password(&self, clear: bool) -> bool {
        if clear {
            self.machine().on_clear()
        } else {
            self.machine().on_backspace()
        }
    }

    fn cancel_entry(&mut self) -> bool {
        self.cancel_key_repeat();
        let confirm_cancelled = self.power_confirm.cancel();
        let changed = self.machine().on_clear();
        changed || confirm_cancelled
    }

    fn enter_text(&self, text: String) -> bool {
        let mut changed = false;
        {
            let mut sm = self.machine();
            for ch in text.chars() {
                if sm.on_char(ch) {
                    changed = true;
                }
            }
        }
        let mut text_bytes = text.into_bytes();
        zeroize_bytes(&mut text_bytes);
        changed
    }

    pub(super) fn keyboard_event(&mut self, event: wl_keyboard::Event, qh: &QueueHandle<Self>) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(KeymapFormat::XkbV1),
                fd,
                size,
            } => self.read_keymap(fd, size as usize),
            wl_keyboard::Event::Enter { surface, .. } => {
                if let Some(&output_id) = self.surface_id_to_output.get(&surface.id()) {
                    let changed = self.machine().on_output_focused(output_id);
                    if changed {
                        self.repaint_all_surfaces(qh);
                    }
                }
            }
            wl_keyboard::Event::Leave { .. } => {
                self.cancel_key_repeat();
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                let changed =
                    self.update_modifiers([mods_depressed, mods_latched, mods_locked], group);
                if changed {
                    self.repaint_all_surfaces(qh);
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => self.set_repeat_info(rate, delay),
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => self.key_event(key, key_state, qh),
            _ => {}
        }
    }

    fn set_repeat_info(&mut self, rate: i32, delay: i32) {
        self.repeat_rate = rate;
        self.repeat_delay_ms = delay;
        if rate <= 0 {
            self.cancel_key_repeat();
        }
    }

    fn key_event(&mut self, key: u32, key_state: KeyState, qh: &QueueHandle<Self>) {
        match key_state {
            KeyState::Pressed => {
                self.handle_key_press(key, false, qh);
                self.arm_key_repeat(key, qh);
            }
            KeyState::Released => {
                if self.repeat_key == Some(key) {
                    self.cancel_key_repeat();
                }
            }
            KeyState::Repeated => {
                self.compositor_sends_repeat = true;
                self.cancel_key_repeat();
                self.handle_key_press(key, true, qh);
            }
            _ => {}
        }
    }

    fn update_modifiers(&mut self, [depressed, latched, locked]: [u32; 3], group: u32) -> bool {
        self.ensure_default_keymap();
        let mut layout_changed = false;
        if let Some(keymap) = &self.xkb_keymap {
            let next_badge = extract_xkb_layout_badge(keymap, group);
            if next_badge != self.xkb_layout_name {
                self.xkb_layout_name = next_badge;
                layout_changed = true;
            }
        }
        let caps_changed = if let Some(xkb_state) = &mut self.xkb_state {
            xkb_state.update_mask(depressed, latched, locked, 0, 0, group);
            let caps = xkb_state.mod_name_is_active(xkb::MOD_NAME_CAPS, xkb::STATE_MODS_EFFECTIVE);
            self.machine().on_caps_lock_changed(caps)
        } else {
            false
        };
        caps_changed || layout_changed
    }

    fn rune_runtime(&mut self, id: u32) -> Option<&mut CpuPanelRuntime<LockSurfaceState>> {
        match &mut self.surfaces.get_mut(&id)?.backend {
            LockSurfaceBackend::Rune { runtime, .. } => Some(runtime),
            LockSurfaceBackend::Shm { .. } => None,
        }
    }

    pub(super) fn move_pointer(&mut self, id: u32, primary_changed: bool, qh: &QueueHandle<Self>) {
        let (x, y) = self.pointer_pos;
        let hover_dirty = self.rune_runtime(id).is_some_and(|runtime| {
            runtime.pointer_move(x, y);
            runtime.needs_frame()
        });
        if primary_changed {
            self.repaint_all_surfaces(qh);
        } else if hover_dirty {
            self.render_and_commit_surface(id, qh);
        }
    }

    pub(super) fn leave_surface(&mut self, surface: &WlSurface, qh: &QueueHandle<Self>) {
        let Some(&id) = self.surface_id_to_output.get(&surface.id()) else {
            return;
        };
        if self.pointer_output_id == Some(id) {
            self.pointer_output_id = None;
        }
        if let Some(runtime) = self.rune_runtime(id) {
            runtime.pointer_leave();
            if runtime.needs_frame() {
                self.render_and_commit_surface(id, qh);
            }
        }
    }

    pub(super) fn pointer_button(&mut self, button: u32, pressed: bool, qh: &QueueHandle<Self>) {
        let rune_btn = translate_linux_button(button);
        let (x, y) = self.pointer_pos;
        if let Some(id) = self.pointer_output_id {
            if let Some(runtime) = self.rune_runtime(id) {
                runtime.pointer_button(x, y, rune_btn, pressed);
            }
            self.render_and_commit_surface(id, qh);
        }
    }
}

struct KeyModifiers {
    ctrl: bool,
    alt: bool,
    logo: bool,
}

impl KeyModifiers {
    fn read(state: &xkb::State) -> Self {
        Self {
            ctrl: state.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE),
            alt: state.mod_name_is_active(xkb::MOD_NAME_ALT, xkb::STATE_MODS_EFFECTIVE),
            logo: state.mod_name_is_active(xkb::MOD_NAME_LOGO, xkb::STATE_MODS_EFFECTIVE),
        }
    }

    fn accepts_text(&self) -> bool {
        !self.ctrl && !self.alt && !self.logo
    }
}

fn extract_xkb_layout_badge(keymap: &xkb::Keymap, group: u32) -> String {
    let raw = keymap.layout_get_name(group);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "US".to_owned();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("english") {
        if lower.contains("uk") || lower.contains("british") {
            return "GB".to_owned();
        }
        return "US".to_owned();
    }
    let languages = [
        ("german", "DE"),
        ("french", "FR"),
        ("spanish", "ES"),
        ("japanese", "JP"),
        ("korean", "KR"),
        ("chinese", "ZH"),
        ("russian", "RU"),
    ];
    if let Some((_, badge)) = languages
        .into_iter()
        .find(|(name, _)| lower.starts_with(name))
    {
        return badge.to_owned();
    }
    trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(2)
        .collect::<String>()
        .to_ascii_uppercase()
}
