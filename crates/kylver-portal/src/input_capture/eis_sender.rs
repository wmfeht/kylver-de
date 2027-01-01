// SPDX-License-Identifier: MIT

use std::{
    io,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use reis::{
    ei::connection::DisconnectReason,
    eis::{self, device::DeviceType, handshake::ContextType},
    handshake::EisHandshaker,
    request::{Device, DeviceCapability, EisRequest, EisRequestConverter, Seat},
};
use tokio::{io::unix::AsyncFd, sync::mpsc, task::JoinHandle};
use tracing::{debug, warn};

use crate::{
    portal_wayland::{PortalInputCaptureEvent, VirtualPointerAxis},
    remote_desktop::{
        DEVICE_TYPE_KEYBOARD, DEVICE_TYPE_POINTER,
        eis_server::{attach_keymap, read_next_eis_request},
    },
    request::RequestCancelToken,
};

const EIS_SHUTDOWN_FLUSH_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub(super) enum EisSenderMessage {
    StartEmulating,
    StopEmulating,
    Input(PortalInputCaptureEvent),
}

pub(super) struct EisSenderConfig {
    pub(super) stream: std::os::unix::net::UnixStream,
    pub(super) granted_capabilities: u32,
    pub(super) keymap_bytes: Arc<[u8]>,
    pub(super) initial_active: bool,
    pub(super) event_rx: mpsc::UnboundedReceiver<EisSenderMessage>,
    pub(super) cancel: RequestCancelToken,
}

#[derive(Default)]
struct ReceiverDevices {
    seat: Option<Seat>,
    keyboard: Option<Device>,
    pointer: Option<Device>,
    touch: Option<Device>,
    emulating: bool,
    sequence: u32,
}

impl ReceiverDevices {
    fn clear_device(&mut self, closed: &Device) {
        for slot in [&mut self.keyboard, &mut self.pointer, &mut self.touch] {
            if slot.as_ref() == Some(closed) {
                *slot = None;
            }
        }
    }

    fn all_devices(&self) -> impl Iterator<Item = &Device> {
        [&self.keyboard, &self.pointer, &self.touch]
            .into_iter()
            .flatten()
    }

    fn start_emulating(&mut self) {
        if self.emulating {
            return;
        }
        self.emulating = true;
        self.sequence = self.sequence.wrapping_add(1).max(1);
        let seq = self.sequence;
        for dev in self.all_devices() {
            dev.start_emulating(seq);
        }
    }

    fn stop_emulating(&mut self) {
        if !self.emulating {
            return;
        }
        self.emulating = false;
        for dev in self.all_devices() {
            dev.stop_emulating();
        }
    }
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX))
}

fn advertised_capabilities(caps_mask: u32) -> reis::enumflags2::BitFlags<DeviceCapability> {
    let mut caps = reis::enumflags2::BitFlags::empty();
    if (caps_mask & DEVICE_TYPE_KEYBOARD) != 0 {
        caps |= DeviceCapability::Keyboard;
    }
    if (caps_mask & DEVICE_TYPE_POINTER) != 0 {
        caps |= DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll;
    }
    caps
}

fn bind_requested_devices(
    devices: &mut ReceiverDevices,
    seat: &Seat,
    requested: reis::enumflags2::BitFlags<DeviceCapability>,
    granted_capabilities: u32,
    keymap_bytes: &[u8],
) {
    let mut added = Vec::new();
    if (granted_capabilities & DEVICE_TYPE_KEYBOARD) != 0
        && devices.keyboard.is_none()
        && requested.contains(DeviceCapability::Keyboard)
    {
        let dev = seat.add_device(
            Some("kylver-capture-keyboard"),
            DeviceType::Virtual,
            DeviceCapability::Keyboard.into(),
            |d| attach_keymap(d, keymap_bytes),
        );
        dev.resumed();
        added.push(dev.clone());
        devices.keyboard = Some(dev);
    }
    if (granted_capabilities & DEVICE_TYPE_POINTER) != 0
        && devices.pointer.is_none()
        && requested.intersects(
            DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll,
        )
    {
        let dev = seat.add_device(
            Some("kylver-capture-pointer"),
            DeviceType::Virtual,
            DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll,
            |_| {},
        );
        dev.resumed();
        added.push(dev.clone());
        devices.pointer = Some(dev);
    }
    if devices.emulating {
        if devices.sequence == 0 {
            devices.sequence = 1;
        }
        for dev in added {
            dev.start_emulating(devices.sequence);
        }
    }
}

fn dispatch_input_event(
    connection: &reis::request::Connection,
    devices: &ReceiverDevices,
    event: PortalInputCaptureEvent,
) {
    if !devices.emulating {
        return;
    }
    match event {
        PortalInputCaptureEvent::PointerMotion { dx, dy, .. } => {
            if let Some(dev) = &devices.pointer
                && let Some(ptr) = dev.interface::<eis::Pointer>()
            {
                ptr.motion_relative(dx as f32, dy as f32);
            }
        }
        PortalInputCaptureEvent::PointerButton {
            button, pressed, ..
        } => {
            if let Some(dev) = &devices.pointer
                && let Some(btn) = dev.interface::<eis::Button>()
            {
                let state = if pressed {
                    eis::button::ButtonState::Press
                } else {
                    eis::button::ButtonState::Released
                };
                btn.button(button, state);
            }
        }
        PortalInputCaptureEvent::PointerAxis { axis, value, .. } => {
            if let Some(dev) = &devices.pointer
                && let Some(scroll) = dev.interface::<eis::Scroll>()
            {
                match axis {
                    VirtualPointerAxis::Vertical => scroll.scroll(0.0, value as f32),
                    VirtualPointerAxis::Horizontal => scroll.scroll(value as f32, 0.0),
                }
            }
        }
        PortalInputCaptureEvent::PointerAxisDiscrete { axis, value120, .. } => {
            if let Some(dev) = &devices.pointer
                && let Some(scroll) = dev.interface::<eis::Scroll>()
            {
                match axis {
                    VirtualPointerAxis::Vertical => scroll.scroll_discrete(0, value120),
                    VirtualPointerAxis::Horizontal => scroll.scroll_discrete(value120, 0),
                }
            }
        }
        PortalInputCaptureEvent::PointerFrame => {
            if let Some(dev) = &devices.pointer {
                dev.frame(now_us());
            }
        }
        PortalInputCaptureEvent::KeyboardKey {
            evdev_key, pressed, ..
        } => {
            if let Some(dev) = &devices.keyboard
                && let Some(kbd) = dev.interface::<eis::Keyboard>()
            {
                let state = if pressed {
                    eis::keyboard::KeyState::Press
                } else {
                    eis::keyboard::KeyState::Released
                };
                kbd.key(evdev_key, state);
                dev.frame(now_us());
            }
        }
        PortalInputCaptureEvent::KeyboardModifiers {
            depressed,
            latched,
            locked,
            group,
        } => {
            if let Some(dev) = &devices.keyboard
                && let Some(kbd) = dev.interface::<eis::Keyboard>()
            {
                connection.with_next_serial(|serial| {
                    kbd.modifiers(serial, depressed, locked, latched, group);
                });
            }
        }
        PortalInputCaptureEvent::ZonesChanged { .. }
        | PortalInputCaptureEvent::Activated { .. }
        | PortalInputCaptureEvent::Deactivated { .. }
        | PortalInputCaptureEvent::Disabled => {}
    }
}

#[expect(
    unsafe_code,
    reason = "tokio requires unsafe AsyncFd::register_with_interest to uphold I/O safety"
)]
fn register_eis_rw(context: eis::Context) -> io::Result<AsyncFd<eis::Context>> {
    // SAFETY: `eis::Context` owns a valid non-blocking `UnixStream` fd that is never replaced or
    // closed while owned by this `AsyncFd`.
    unsafe {
        AsyncFd::register_with_interest(
            context,
            tokio::io::Interest::READABLE | tokio::io::Interest::WRITABLE,
        )
        .map_err(io::Error::from)
    }
}

fn try_flush_eis(context: &eis::Context) -> Result<bool, io::Error> {
    loop {
        match context.flush() {
            Ok(()) => return Ok(false),
            Err(err) => {
                let io_err = io::Error::from(err);
                match io_err.kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => return Ok(true),
                    _ => return Err(io_err),
                }
            }
        }
    }
}

async fn flush_eis_bounded(async_fd: &AsyncFd<eis::Context>, timeout: Duration) {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        match try_flush_eis(async_fd.get_ref()) {
            Ok(false) | Err(_) => return,
            Ok(true) => {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return;
                }
                match tokio::time::timeout(remaining, async_fd.writable()).await {
                    Ok(Ok(mut guard)) => guard.clear_ready(),
                    _ => return,
                }
            }
        }
    }
}

async fn run_eis_sender_loop(mut cfg: EisSenderConfig) {
    let context = match eis::Context::new(cfg.stream) {
        Ok(ctx) => ctx,
        Err(err) => {
            warn!(error = %err, "failed to create reis EIS sender context");
            return;
        }
    };
    let async_fd = match register_eis_rw(context) {
        Ok(fd) => fd,
        Err(err) => {
            warn!(error = %err, "failed to register reis EIS sender fd with tokio");
            return;
        }
    };

    let mut handshaker = EisHandshaker::new(async_fd.get_ref(), 1);
    let handshake_resp = loop {
        let Some(req) = read_next_eis_request(&async_fd, &cfg.cancel).await else {
            return;
        };
        match handshaker.handle_request(req) {
            Ok(Some(resp)) => break resp,
            Ok(None) => {
                flush_eis_bounded(&async_fd, EIS_SHUTDOWN_FLUSH_TIMEOUT).await;
            }
            Err(err) => {
                debug!(error = %err, "InputCapture EIS handshake rejected");
                return;
            }
        }
    };

    let mut converter = EisRequestConverter::new(async_fd.get_ref(), handshake_resp, 1);
    let connection = converter.handle().clone();
    if connection.context_type() != ContextType::Receiver {
        debug!("rejecting non-receiver EIS client on InputCapture portal");
        connection.disconnected(
            DisconnectReason::Value,
            Some("InputCapture requires receiver EIS context"),
        );
        flush_eis_bounded(&async_fd, EIS_SHUTDOWN_FLUSH_TIMEOUT).await;
        return;
    }

    let caps = advertised_capabilities(cfg.granted_capabilities);
    let seat = connection.add_seat(Some("default"), caps);
    let mut devices = ReceiverDevices {
        seat: Some(seat),
        emulating: cfg.initial_active,
        sequence: u32::from(cfg.initial_active),
        ..ReceiverDevices::default()
    };
    let mut flush_pending = matches!(try_flush_eis(async_fd.get_ref()), Ok(true));

    loop {
        tokio::select! {
            ready = async_fd.writable(), if flush_pending => {
                let Ok(mut guard) = ready else {
                    break;
                };
                match try_flush_eis(guard.get_inner()) {
                    Ok(still_pending) => {
                        flush_pending = still_pending;
                        if still_pending {
                            guard.clear_ready();
                        }
                    }
                    Err(err) => {
                        debug!(error = %err, "InputCapture EIS flush error; closing client");
                        break;
                    }
                }
            }
            () = cfg.cancel.cancelled() => break,
            maybe_msg = cfg.event_rx.recv() => {
                let Some(msg) = maybe_msg else {
                    break;
                };
                match msg {
                    EisSenderMessage::StartEmulating => devices.start_emulating(),
                    EisSenderMessage::StopEmulating => devices.stop_emulating(),
                    EisSenderMessage::Input(ev) => dispatch_input_event(&connection, &devices, ev),
                }
                match try_flush_eis(async_fd.get_ref()) {
                    Ok(still_pending) => flush_pending = still_pending,
                    Err(err) => {
                        debug!(error = %err, "InputCapture EIS flush error; closing client");
                        break;
                    }
                }
            }
            maybe_req = read_next_eis_request(&async_fd, &cfg.cancel) => {
                let Some(raw_req) = maybe_req else {
                    break;
                };
                if let Err(err) = converter.handle_request(raw_req) {
                    debug!(error = %err, "InputCapture EIS protocol error; closing client");
                    connection.disconnected(DisconnectReason::Protocol, Some("invalid EIS request"));
                    flush_eis_bounded(&async_fd, EIS_SHUTDOWN_FLUSH_TIMEOUT).await;
                    break;
                }
                let mut should_exit = false;
                while let Some(ev) = converter.next_request() {
                    match ev {
                        EisRequest::Disconnect => {
                            should_exit = true;
                            break;
                        }
                        EisRequest::Bind(bind) => {
                            if let Some(seat) = devices.seat.clone() {
                                bind_requested_devices(
                                    &mut devices,
                                    &seat,
                                    bind.capabilities,
                                    cfg.granted_capabilities,
                                    &cfg.keymap_bytes,
                                );
                            }
                        }
                        EisRequest::DeviceClosed(closed) => {
                            devices.clear_device(&closed.device);
                            closed.device.remove();
                        }
                        _ => {}
                    }
                }
                match try_flush_eis(async_fd.get_ref()) {
                    Ok(still_pending) => flush_pending = still_pending,
                    Err(err) => {
                        debug!(error = %err, "InputCapture EIS flush error; closing client");
                        break;
                    }
                }
                if should_exit {
                    break;
                }
            }
        }
    }

    while let Ok(msg) = cfg.event_rx.try_recv() {
        match msg {
            EisSenderMessage::StartEmulating => {}
            EisSenderMessage::StopEmulating => devices.stop_emulating(),
            EisSenderMessage::Input(ev) => dispatch_input_event(&connection, &devices, ev),
        }
    }
    devices.stop_emulating();
    if cfg.cancel.is_cancelled() {
        connection.disconnected(DisconnectReason::Disconnected, None);
    }
    flush_eis_bounded(&async_fd, EIS_SHUTDOWN_FLUSH_TIMEOUT).await;
}

pub(super) fn spawn_eis_sender(cfg: EisSenderConfig) -> JoinHandle<()> {
    tokio::spawn(run_eis_sender_loop(cfg))
}
