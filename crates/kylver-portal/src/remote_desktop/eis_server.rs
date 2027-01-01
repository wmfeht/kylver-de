// SPDX-License-Identifier: MIT

use std::{
    io::{self, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use reis::{
    PendingRequestResult,
    ei::connection::DisconnectReason,
    eis::{self, device::DeviceType, handshake::ContextType},
    handshake::EisHandshaker,
    request::{Device, DeviceCapability, EisRequest, EisRequestConverter, Seat},
};
use rustix::fs::{MemfdFlags, memfd_create};
use tokio::{io::unix::AsyncFd, task::JoinHandle};
use tracing::{debug, warn};

use super::translate::{
    DEVICE_TYPE_KEYBOARD, DEVICE_TYPE_POINTER, DEVICE_TYPE_TOUCHSCREEN, NormalizedInputEvent,
    RemoteInputTranslator, StreamRegion,
};
use crate::{
    portal_wayland::{PortalWaylandClient, VirtualInputCommand, VirtualPointerAxisSource},
    request::RequestCancelToken,
};

pub(super) struct EisSessionConfig {
    pub(super) stream: UnixStream,
    pub(super) granted_devices: u32,
    pub(super) translator: Arc<Mutex<RemoteInputTranslator>>,
    pub(super) wayland: Arc<PortalWaylandClient>,
    pub(super) virtual_input_id: u64,
    pub(super) cancel: RequestCancelToken,
}

#[derive(Default)]
struct EisDevices {
    seat: Option<Seat>,
    keyboard: Option<Device>,
    pointer: Option<Device>,
    pointer_abs: Option<Device>,
    touch: Option<Device>,
    text: Option<Device>,
}

impl EisDevices {
    fn clear_device(&mut self, closed: &Device) {
        for slot in [
            &mut self.keyboard,
            &mut self.pointer,
            &mut self.pointer_abs,
            &mut self.touch,
            &mut self.text,
        ] {
            if slot.as_ref() == Some(closed) {
                *slot = None;
            }
        }
    }
}

fn now_ms() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map_or(0, |d| {
            u32::try_from(d.as_millis() & u128::from(u32::MAX)).unwrap_or(0)
        })
}

const fn us_to_ms(time_us: u64) -> u32 {
    (time_us / 1_000) as u32
}

fn advertised_capabilities(granted_devices: u32) -> reis::enumflags2::BitFlags<DeviceCapability> {
    let mut caps = reis::enumflags2::BitFlags::empty();
    if (granted_devices & DEVICE_TYPE_KEYBOARD) != 0 {
        caps |= DeviceCapability::Keyboard | DeviceCapability::Text;
    }
    if (granted_devices & DEVICE_TYPE_POINTER) != 0 {
        caps |= DeviceCapability::Pointer
            | DeviceCapability::PointerAbsolute
            | DeviceCapability::Button
            | DeviceCapability::Scroll;
    }
    if (granted_devices & DEVICE_TYPE_TOUCHSCREEN) != 0 {
        caps |= DeviceCapability::Touch;
    }
    caps
}

fn attach_regions(dev: &Device, regions: &[StreamRegion], extent: (u32, u32)) {
    if regions.is_empty() {
        dev.device()
            .region(0, 0, extent.0.max(1), extent.1.max(1), 1.0);
        return;
    }
    let min_x = regions.iter().map(|r| r.x).min().unwrap_or(0).min(0);
    let min_y = regions.iter().map(|r| r.y).min().unwrap_or(0).min(0);
    for region in regions {
        let ox = u32::try_from(region.x.saturating_sub(min_x).max(0)).unwrap_or(0);
        let oy = u32::try_from(region.y.saturating_sub(min_y).max(0)).unwrap_or(0);
        dev.device()
            .region(ox, oy, region.width.max(1), region.height.max(1), 1.0);
        if !region.mapping_id.is_empty() {
            dev.device().region_mapping_id(&region.mapping_id);
        }
    }
}

pub(crate) fn attach_keymap(dev: &Device, keymap_bytes: &[u8]) {
    let Some(kbd) = dev.interface::<eis::Keyboard>() else {
        return;
    };
    if keymap_bytes.is_empty() {
        return;
    }
    let Ok(fd) = memfd_create(c"kylver-eis-keymap", MemfdFlags::CLOEXEC) else {
        return;
    };
    let mut file = std::fs::File::from(fd);
    let Ok(size) = u32::try_from(keymap_bytes.len()) else {
        return;
    };
    if file.write_all(keymap_bytes).is_err() {
        return;
    }
    kbd.keymap(eis::keyboard::KeymapType::Xkb, size, file.as_fd());
}

fn ensure_bound_devices(
    devices: &mut EisDevices,
    seat: &Seat,
    requested: reis::enumflags2::BitFlags<DeviceCapability>,
    granted_devices: u32,
    translator: &Arc<Mutex<RemoteInputTranslator>>,
) {
    let (regions, extent, keymap_bytes) = {
        let guard = translator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            guard.streams().to_vec(),
            guard.desktop_extent(),
            guard.keymap_bytes(),
        )
    };
    if (granted_devices & DEVICE_TYPE_KEYBOARD) != 0
        && devices.keyboard.is_none()
        && requested.contains(DeviceCapability::Keyboard)
    {
        let dev = seat.add_device(
            Some("kylver-remote-keyboard"),
            DeviceType::Virtual,
            DeviceCapability::Keyboard.into(),
            |d| attach_keymap(d, &keymap_bytes),
        );
        dev.resumed();
        devices.keyboard = Some(dev);
    }
    if (granted_devices & DEVICE_TYPE_POINTER) != 0
        && devices.pointer.is_none()
        && requested.contains(DeviceCapability::Pointer)
    {
        let dev = seat.add_device(
            Some("kylver-remote-pointer"),
            DeviceType::Virtual,
            DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll,
            |_| {},
        );
        dev.resumed();
        devices.pointer = Some(dev);
    }
    if (granted_devices & DEVICE_TYPE_POINTER) != 0
        && devices.pointer_abs.is_none()
        && requested.contains(DeviceCapability::PointerAbsolute)
    {
        let dev = seat.add_device(
            Some("kylver-remote-pointer-abs"),
            DeviceType::Virtual,
            DeviceCapability::PointerAbsolute | DeviceCapability::Button | DeviceCapability::Scroll,
            |d| attach_regions(d, &regions, extent),
        );
        dev.resumed();
        devices.pointer_abs = Some(dev);
    }
    if (granted_devices & DEVICE_TYPE_TOUCHSCREEN) != 0
        && devices.touch.is_none()
        && requested.contains(DeviceCapability::Touch)
    {
        let dev = seat.add_device(
            Some("kylver-remote-touch"),
            DeviceType::Virtual,
            DeviceCapability::Touch.into(),
            |d| attach_regions(d, &regions, extent),
        );
        dev.resumed();
        devices.touch = Some(dev);
    }
    if (granted_devices & DEVICE_TYPE_KEYBOARD) != 0
        && devices.text.is_none()
        && requested.contains(DeviceCapability::Text)
    {
        let dev = seat.add_device(
            Some("kylver-remote-text"),
            DeviceType::Virtual,
            DeviceCapability::Text.into(),
            |_| {},
        );
        dev.resumed();
        devices.text = Some(dev);
    }
}

fn eis_request_to_events(req: EisRequest) -> Vec<NormalizedInputEvent> {
    match req {
        EisRequest::PointerMotion(ev) => vec![NormalizedInputEvent::PointerMotion {
            time_ms: us_to_ms(ev.time),
            dx: f64::from(ev.dx),
            dy: f64::from(ev.dy),
        }],
        EisRequest::PointerMotionAbsolute(ev) => {
            vec![NormalizedInputEvent::PointerMotionAbsolute {
                time_ms: us_to_ms(ev.time),
                stream_id: 0,
                x: f64::from(ev.dx_absolute),
                y: f64::from(ev.dy_absolute),
            }]
        }
        EisRequest::Button(ev) => vec![NormalizedInputEvent::PointerButton {
            time_ms: us_to_ms(ev.time),
            button: ev.button,
            pressed: ev.state == eis::button::ButtonState::Press,
        }],
        EisRequest::ScrollDelta(ev) => vec![NormalizedInputEvent::PointerAxis {
            time_ms: us_to_ms(ev.time),
            dx: f64::from(ev.dx),
            dy: f64::from(ev.dy),
            source: VirtualPointerAxisSource::Continuous,
            finish: false,
        }],
        EisRequest::ScrollStop(ev) => vec![NormalizedInputEvent::PointerAxisStop {
            time_ms: us_to_ms(ev.time),
            stop_x: ev.x,
            stop_y: ev.y,
        }],
        EisRequest::ScrollCancel(ev) => vec![NormalizedInputEvent::PointerAxisStop {
            time_ms: us_to_ms(ev.time),
            stop_x: ev.x,
            stop_y: ev.y,
        }],
        EisRequest::ScrollDiscrete(ev) => {
            // Each libei discrete unit corresponds to 1/120th of a wheel detent.
            let mut out = Vec::with_capacity(2);
            let time_ms = us_to_ms(ev.time);
            if ev.discrete_dy != 0 {
                let raw = (ev.discrete_dy / 120).clamp(-64, 64);
                let steps = if raw == 0 {
                    ev.discrete_dy.signum()
                } else {
                    raw
                };
                out.push(NormalizedInputEvent::PointerAxisDiscrete {
                    time_ms,
                    axis: crate::portal_wayland::VirtualPointerAxis::Vertical,
                    steps,
                });
            }
            if ev.discrete_dx != 0 {
                let raw = (ev.discrete_dx / 120).clamp(-64, 64);
                let steps = if raw == 0 {
                    ev.discrete_dx.signum()
                } else {
                    raw
                };
                out.push(NormalizedInputEvent::PointerAxisDiscrete {
                    time_ms,
                    axis: crate::portal_wayland::VirtualPointerAxis::Horizontal,
                    steps,
                });
            }
            out
        }
        EisRequest::KeyboardKey(ev) => vec![NormalizedInputEvent::KeyboardKeycode {
            time_ms: us_to_ms(ev.time),
            evdev_keycode: ev.key,
            pressed: ev.state == eis::keyboard::KeyState::Press,
        }],
        EisRequest::TextKeysym(ev) => vec![NormalizedInputEvent::KeyboardKeysym {
            time_ms: us_to_ms(ev.time),
            keysym: ev.keysym,
            pressed: ev.state == eis::keyboard::KeyState::Press,
        }],
        EisRequest::TouchDown(ev) => vec![NormalizedInputEvent::TouchDown {
            time_ms: us_to_ms(ev.time),
            stream_id: 0,
            slot: ev.touch_id,
            x: f64::from(ev.x),
            y: f64::from(ev.y),
        }],
        EisRequest::TouchMotion(ev) => vec![NormalizedInputEvent::TouchMotion {
            time_ms: us_to_ms(ev.time),
            stream_id: 0,
            slot: ev.touch_id,
            x: f64::from(ev.x),
            y: f64::from(ev.y),
        }],
        EisRequest::TouchUp(ev) => vec![NormalizedInputEvent::TouchUp {
            time_ms: us_to_ms(ev.time),
            slot: ev.touch_id,
        }],
        EisRequest::TouchCancel(ev) => vec![NormalizedInputEvent::TouchCancel {
            time_ms: us_to_ms(ev.time),
            slot: ev.touch_id,
        }],
        EisRequest::Frame(_) => vec![NormalizedInputEvent::PointerFrame],
        EisRequest::Disconnect
        | EisRequest::Bind(_)
        | EisRequest::DeviceClosed(_)
        | EisRequest::RequestDevice(_)
        | EisRequest::Ready(_)
        | EisRequest::DeviceStartEmulating(_)
        | EisRequest::DeviceStopEmulating(_)
        | EisRequest::TextUtf8(_) => Vec::new(),
    }
}

fn dispatch_commands(
    wayland: &PortalWaylandClient,
    virtual_input_id: u64,
    commands: Vec<VirtualInputCommand>,
) {
    if !commands.is_empty() {
        let _ = wayland.send_virtual_input(virtual_input_id, commands);
    }
}

fn release_all_inputs(
    translator: &Arc<Mutex<RemoteInputTranslator>>,
    wayland: &PortalWaylandClient,
    virtual_input_id: u64,
    cancel: Option<&RequestCancelToken>,
) {
    let guard = translator
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cancel.is_some_and(RequestCancelToken::is_cancelled) {
        return;
    }
    let mut tr = guard;
    let commands = tr.release_all(now_ms());
    dispatch_commands(wayland, virtual_input_id, commands);
}

pub(crate) async fn read_next_eis_request(
    async_fd: &AsyncFd<eis::Context>,
    cancel: &RequestCancelToken,
) -> Option<eis::Request> {
    loop {
        if let Some(pending) = async_fd.get_ref().pending_request() {
            match pending {
                PendingRequestResult::Request(req) => return Some(req),
                PendingRequestResult::ParseError(err) => {
                    debug!(error = %err, "EIS parse error; closing client");
                    return None;
                }
                PendingRequestResult::InvalidObject(id) => {
                    debug!(object_id = id, "EIS invalid object; ignoring request");
                    continue;
                }
            }
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            ready = async_fd.readable() => {
                let mut guard = ready.ok()?;
                match guard.get_inner().read() {
                    Ok(_) => guard.clear_ready(),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        guard.clear_ready();
                    }
                    Err(err) => {
                        debug!(error = %err, "EIS read error; closing client");
                        return None;
                    }
                }
            }
        }
    }
}

#[expect(
    unsafe_code,
    reason = "tokio requires unsafe AsyncFd::register_with_interest to uphold I/O safety"
)]
pub(crate) fn register_eis_readable(context: eis::Context) -> io::Result<AsyncFd<eis::Context>> {
    // SAFETY: `eis::Context` owns a valid non-blocking `UnixStream` fd that is never replaced or
    // closed while owned by this `AsyncFd`.
    unsafe {
        AsyncFd::register_with_interest(context, tokio::io::Interest::READABLE)
            .map_err(io::Error::from)
    }
}

async fn run_eis_loop(cfg: EisSessionConfig) {
    let context = match eis::Context::new(cfg.stream) {
        Ok(ctx) => ctx,
        Err(err) => {
            warn!(error = %err, "failed to create reis EIS context");
            return;
        }
    };
    let async_fd = match register_eis_readable(context) {
        Ok(fd) => fd,
        Err(err) => {
            warn!(error = %err, "failed to register reis EIS fd with tokio");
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
                let _ = async_fd.get_ref().flush();
            }
            Err(err) => {
                debug!(error = %err, "EIS handshake rejected");
                return;
            }
        }
    };

    let mut converter = EisRequestConverter::new(async_fd.get_ref(), handshake_resp, 1);
    let connection = converter.handle().clone();
    if connection.context_type() != ContextType::Sender {
        debug!("rejecting non-sender EIS client on RemoteDesktop portal");
        connection.disconnected(
            DisconnectReason::Value,
            Some("RemoteDesktop requires sender EIS context"),
        );
        let _ = connection.flush();
        return;
    }

    let caps = advertised_capabilities(cfg.granted_devices);
    let seat = connection.add_seat(Some("default"), caps);
    let mut devices = EisDevices {
        seat: Some(seat),
        ..EisDevices::default()
    };
    let _ = connection.flush();

    loop {
        let Some(raw_req) = read_next_eis_request(&async_fd, &cfg.cancel).await else {
            break;
        };
        if let Err(err) = converter.handle_request(raw_req) {
            debug!(error = %err, "EIS request protocol error; closing client");
            connection.disconnected(DisconnectReason::Protocol, Some("invalid EIS request"));
            let _ = connection.flush();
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
                        ensure_bound_devices(
                            &mut devices,
                            &seat,
                            bind.capabilities,
                            cfg.granted_devices,
                            &cfg.translator,
                        );
                    }
                }
                EisRequest::DeviceClosed(closed) => {
                    release_all_inputs(
                        &cfg.translator,
                        &cfg.wayland,
                        cfg.virtual_input_id,
                        Some(&cfg.cancel),
                    );
                    devices.clear_device(&closed.device);
                    closed.device.remove();
                }
                EisRequest::DeviceStopEmulating(_) => {
                    release_all_inputs(
                        &cfg.translator,
                        &cfg.wayland,
                        cfg.virtual_input_id,
                        Some(&cfg.cancel),
                    );
                }
                other => {
                    let norms = eis_request_to_events(other);
                    if !norms.is_empty() {
                        let mut tr = cfg
                            .translator
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if !cfg.cancel.is_cancelled() {
                            let mut cmds = Vec::new();
                            for norm in norms {
                                cmds.extend(tr.translate(norm));
                            }
                            dispatch_commands(&cfg.wayland, cfg.virtual_input_id, cmds);
                        }
                    }
                }
            }
        }
        let _ = connection.flush();
        if should_exit {
            break;
        }
    }

    release_all_inputs(
        &cfg.translator,
        &cfg.wayland,
        cfg.virtual_input_id,
        Some(&cfg.cancel),
    );
    if cfg.cancel.is_cancelled() {
        connection.disconnected(DisconnectReason::Disconnected, None);
        let _ = connection.flush();
    }
}

pub(super) fn spawn_eis_session(cfg: EisSessionConfig) -> JoinHandle<()> {
    tokio::spawn(run_eis_loop(cfg))
}
