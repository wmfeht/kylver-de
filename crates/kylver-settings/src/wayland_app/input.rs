// SPDX-License-Identifier: MIT

use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use kylver_shell_core::PanelImeState;
use kylver_shell_core::wayland::apply_text_input_requests;
use wayland_client::protocol::{wl_data_source, wl_keyboard, wl_pointer, wl_seat, wl_touch};
use wayland_client::{Connection, Proxy, QueueHandle};

use super::{MIME_TEXT_PLAIN, MIME_UTF8, MIME_UTF8_LEGACY, WaylandAppState, WindowEvent};

const MAX_CLIPBOARD_BYTES: u64 = 256 * 1024;
const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_millis(250);

fn sync_device<P: Proxy>(
    device: &mut Option<P>,
    available: bool,
    bind: impl FnOnce() -> P,
    release: fn(&P),
) -> bool {
    if available {
        device.get_or_insert_with(bind);
        return false;
    }
    let Some(proxy) = device.take() else {
        return false;
    };
    if proxy.version() >= 3 {
        release(&proxy);
    }
    true
}

impl WaylandAppState {
    pub(super) fn sync_seat(
        &mut self,
        seat: &wl_seat::WlSeat,
        qh: &QueueHandle<Self>,
        caps: wl_seat::Capability,
    ) {
        if sync_device(
            &mut self.pointer,
            caps.contains(wl_seat::Capability::Pointer),
            || seat.get_pointer(qh, ()),
            wl_pointer::WlPointer::release,
        ) {
            self.pointer_axis.reset();
            self.events.push_back(WindowEvent::PointerLeave);
        }
        if sync_device(
            &mut self.keyboard,
            caps.contains(wl_seat::Capability::Keyboard),
            || seat.get_keyboard(qh, ()),
            wl_keyboard::WlKeyboard::release,
        ) {
            self.events.push_back(WindowEvent::KeyboardLeave);
        }
        if sync_device(
            &mut self.touch,
            caps.contains(wl_seat::Capability::Touch),
            || seat.get_touch(qh, ()),
            wl_touch::WlTouch::release,
        ) {
            for cancelled in self.touch_tracker.on_cancel() {
                self.events.push_back(WindowEvent::Touch {
                    id: cancelled.id,
                    phase: cancelled.phase,
                    x: cancelled.x,
                    y: cancelled.y,
                    time_ms: cancelled.time_ms,
                });
            }
        }
    }

    pub(super) fn flush_axis(&mut self, framed: bool) {
        let (x, y) = self.pointer_pos;
        if let Some(event) = self.pointer_axis.flush(x, y, self.xkb.mods, framed) {
            self.events.push_back(WindowEvent::PointerScroll(event));
        }
    }

    pub(super) fn ensure_text_input(&mut self, qh: &QueueHandle<Self>) {
        if self.text_input.is_none()
            && let (Some(manager), Some(seat)) = (&self.text_input_manager, &self.seat)
        {
            self.text_input = Some(manager.get_text_input(seat, qh, ()));
        }
    }

    pub(super) fn sync_text_input(&mut self, ime_state: PanelImeState) -> bool {
        let Some(proxy) = self.text_input.as_ref() else {
            return false;
        };
        let requests = self.text_input_state.plan_sync(ime_state);
        if requests.is_empty() {
            return false;
        }
        apply_text_input_requests(proxy, &requests);
        true
    }

    pub(super) fn remove_text_input_manager(&mut self) {
        self.text_input_manager_global = None;
        if let Some(text_input) = self.text_input.take() {
            text_input.destroy();
        }
        if let Some(manager) = self.text_input_manager.take() {
            manager.destroy();
        }
        if let Some(leave_event) = self.text_input_state.on_global_removed() {
            self.events.push_back(leave_event.into());
        }
    }

    pub(super) fn on_pointer_event(
        &mut self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
    ) {
        use kylver_shell_core::wayland::translate_linux_button;
        use wayland_client::WEnum;

        match event {
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            }
            | wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let (x, y) = (surface_x as f32, surface_y as f32);
                self.pointer_pos = (x, y);
                self.events.push_back(WindowEvent::PointerMove { x, y });
            }
            wl_pointer::Event::Leave { .. } => {
                self.pointer_axis.reset();
                self.events.push_back(WindowEvent::PointerLeave);
            }
            wl_pointer::Event::Button {
                serial,
                button,
                state: WEnum::Value(btn_state),
                ..
            } => {
                let (x, y) = self.pointer_pos;
                let pressed = btn_state == wl_pointer::ButtonState::Pressed;
                if pressed {
                    self.last_input_serial = Some(serial);
                }
                self.events.push_back(WindowEvent::PointerButton {
                    x,
                    y,
                    button: translate_linux_button(button),
                    pressed,
                });
            }
            other => self.on_pointer_axis_event(pointer, other),
        }
    }

    fn on_pointer_axis_event(&mut self, pointer: &wl_pointer::WlPointer, event: wl_pointer::Event) {
        use wayland_client::WEnum;

        match event {
            wl_pointer::Event::Axis {
                axis: WEnum::Value(axis),
                value,
                ..
            } => {
                self.pointer_axis.on_axis(axis, value);
                if pointer.version() < 5 {
                    self.flush_axis(false);
                }
            }
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(source),
            } => self.pointer_axis.on_axis_source(source),
            wl_pointer::Event::AxisDiscrete {
                axis: WEnum::Value(axis),
                discrete,
            } => self.pointer_axis.on_axis_discrete(axis, discrete),
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => self.pointer_axis.on_axis_value120(axis, value120),
            wl_pointer::Event::AxisStop {
                axis: WEnum::Value(axis),
                ..
            } => self.pointer_axis.on_axis_stop(axis),
            wl_pointer::Event::Frame => self.flush_axis(true),
            _ => {}
        }
    }

    pub(super) fn on_keyboard_event(&mut self, event: wl_keyboard::Event) {
        use super::events::KeyboardKey;
        use super::keyboard::ModifierMask;
        use kylver_shell_core::wayland::KeyRepeatInfo;
        use wayland_client::WEnum;

        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                self.xkb.load_keymap_fd(fd, size);
            }
            wl_keyboard::Event::Enter { .. } => {
                self.events.push_back(WindowEvent::KeyboardEnter);
            }
            wl_keyboard::Event::Leave { .. } => {
                self.events.push_back(WindowEvent::KeyboardLeave);
            }
            wl_keyboard::Event::Key {
                serial,
                key,
                state: WEnum::Value(key_state),
                ..
            } => {
                let pressed = key_state == wl_keyboard::KeyState::Pressed;
                if pressed {
                    self.last_input_serial = Some(serial);
                }
                if let Some((ev, repeats)) = self.xkb.translate_key(key) {
                    self.events.push_back(WindowEvent::KeyboardKey(KeyboardKey {
                        raw_keycode: key,
                        event: ev,
                        pressed,
                        repeats,
                    }));
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                self.xkb.update_modifiers(ModifierMask {
                    depressed: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    group,
                });
                self.events.push_back(WindowEvent::KeyboardModifiers {
                    mods: self.xkb.mods,
                    mod_state: self.xkb.mod_state,
                });
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                self.events
                    .push_back(WindowEvent::KeyboardRepeatInfo(KeyRepeatInfo {
                        rate_hz: rate,
                        delay_ms: delay,
                    }));
            }
            _ => {}
        }
    }

    pub(super) fn read_clipboard_utf8(&self, conn: &Connection) -> Option<String> {
        let mime = self.clipboard_offer_mime.as_deref()?;
        let offer = self.clipboard_offer.as_ref()?;
        let (read_fd, write_fd) = std::io::pipe().ok()?;
        let owned_write: OwnedFd = write_fd.into();
        offer.receive(mime.to_owned(), owned_write.as_fd());
        drop(owned_write);
        let _ = conn.flush();

        let (tx, rx) = mpsc::channel();
        let _ = thread::Builder::new()
            .name("kylver-settings-clipboard".to_owned())
            .spawn(move || {
                let mut buf = Vec::new();
                let _ = read_fd.take(MAX_CLIPBOARD_BYTES).read_to_end(&mut buf);
                let _ = tx.send(buf);
            });

        let buf = rx.recv_timeout(CLIPBOARD_READ_TIMEOUT).ok()?;
        String::from_utf8(buf).ok()
    }

    pub(super) fn write_clipboard_utf8(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        text: String,
    ) -> bool {
        let (Some(manager), Some(device), Some(serial)) = (
            self.data_device_manager.as_ref(),
            self.data_device.as_ref(),
            self.last_input_serial,
        ) else {
            return false;
        };
        let source = manager.create_data_source(qh, ());
        source.offer(MIME_UTF8.to_owned());
        source.offer(MIME_TEXT_PLAIN.to_owned());
        source.offer(MIME_UTF8_LEGACY.to_owned());
        device.set_selection(Some(&source), serial);
        if let Some(old) = self.clipboard_source.replace(source) {
            old.destroy();
        }
        self.clipboard_source_text = Some(text);
        let _ = conn.flush();
        true
    }

    pub(super) fn send_clipboard_data(
        &self,
        source: &wl_data_source::WlDataSource,
        mime_type: &str,
        fd: OwnedFd,
    ) {
        if !matches!(mime_type, MIME_UTF8 | MIME_TEXT_PLAIN | MIME_UTF8_LEGACY) {
            return;
        }
        let is_current = self
            .clipboard_source
            .as_ref()
            .is_some_and(|current| current.id() == source.id());
        if !is_current {
            return;
        }
        let Some(text) = self.clipboard_source_text.clone() else {
            return;
        };
        let _ = thread::Builder::new()
            .name("kylver-settings-clipboard-write".to_owned())
            .spawn(move || {
                let mut file = std::fs::File::from(fd);
                let _ = file.write_all(text.as_bytes());
            });
    }

    pub(super) fn cancel_clipboard_source(&mut self, source: &wl_data_source::WlDataSource) {
        let is_current = self
            .clipboard_source
            .as_ref()
            .is_some_and(|current| current.id() == source.id());
        if is_current {
            if let Some(old) = self.clipboard_source.take() {
                old.destroy();
            }
            self.clipboard_source_text = None;
        } else {
            source.destroy();
        }
    }
}
