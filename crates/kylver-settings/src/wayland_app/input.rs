// SPDX-License-Identifier: MIT

//! Seat capabilities, pointer frames, text input and clipboard transfers.

use std::io::Read;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use kylver_shell_core::PanelImeState;
use kylver_shell_core::wayland::apply_text_input_requests;
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat, wl_touch};
use wayland_client::{Connection, Proxy, QueueHandle};

use super::{WaylandAppState, WindowEvent};

/// Maximum clipboard paste payload read from a `wl_data_offer` pipe (256 KiB).
const MAX_CLIPBOARD_BYTES: u64 = 256 * 1024;
/// Upper bound waiting for a clipboard owner to stream paste bytes before giving up cleanly.
const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_millis(250);

/// Bind a newly available device, or return true when an existing device was lost.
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

    pub(super) fn accumulate_axis(&mut self, axis: wl_pointer::Axis, value: f64) {
        match axis {
            wl_pointer::Axis::VerticalScroll => {
                self.pending_axis_dy -= value as f32;
                self.has_pending_axis = true;
            }
            wl_pointer::Axis::HorizontalScroll => {
                self.pending_axis_dx -= value as f32;
                self.has_pending_axis = true;
            }
            _ => {}
        }
    }

    pub(super) fn flush_axis(&mut self) {
        if !self.has_pending_axis {
            return;
        }
        let dx = self.pending_axis_dx;
        let dy = self.pending_axis_dy;
        self.pending_axis_dx = 0.0;
        self.pending_axis_dy = 0.0;
        self.has_pending_axis = false;
        let (x, y) = self.pointer_pos;
        self.events
            .push_back(WindowEvent::PointerScroll { x, y, dx, dy });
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
}
