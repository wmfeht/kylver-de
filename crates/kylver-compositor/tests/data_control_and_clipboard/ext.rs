// SPDX-License-Identifier: MIT

//! `ext_data_control_v1` + optional `kylver_shell_manager_v1` watcher client

use super::*;

#[derive(Default)]
pub(super) struct ExtDataControlClient {
    seat: Option<wl_seat::WlSeat>,
    pub(super) dc_mgr: Option<ExtDataControlManagerV1>,
    pub(super) dc_dev: Option<ExtDataControlDeviceV1>,
    shell_mgr: Option<KylverShellManagerV1>,
    pub(super) offers: Offers<ExtDataControlOfferV1>,
    pub(super) payloads: HashMap<String, Vec<u8>>,
    pub(super) streamed_payloads: HashMap<String, usize>,
    pub(super) stream_threads: Vec<thread::JoinHandle<()>>,
    pub(super) send_requests: Vec<String>,
    cancelled_count: usize,
    pub(super) capture_events: Vec<CaptureEventPayload>,
}

delegate_dispatch!(ExtDataControlClient: [wl_registry::WlRegistry: ()] => TestDispatch);
impl HandleEvent<wl_registry::WlRegistry> for ExtDataControlClient {
    fn handle(
        &mut self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_seat" => self.seat = Some(reg.bind(name, version.min(7), qh, ())),
                "ext_data_control_manager_v1" => {
                    self.dc_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "kylver_shell_manager_v1" if self.shell_mgr.is_none() => {
                    self.shell_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

delegate_noop!(ExtDataControlClient: ignore wl_seat::WlSeat);

delegate_noop!(ExtDataControlClient: ignore ExtDataControlManagerV1);

delegate_dispatch!(ExtDataControlClient: [ExtDataControlDeviceV1: ()] => TestDispatch);
impl HandleEvent<ExtDataControlDeviceV1> for ExtDataControlClient {
    fn handle(
        &mut self,
        _: &ExtDataControlDeviceV1,
        ev: ext_data_control_device_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                self.offers.announce(&id);
            }
            ext_data_control_device_v1::Event::Selection { id } => {
                self.offers.select(id);
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(ExtDataControlClient, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

delegate_dispatch!(ExtDataControlClient: [ExtDataControlOfferV1: ()] => TestDispatch);
impl HandleEvent<ExtDataControlOfferV1> for ExtDataControlClient {
    fn handle(
        &mut self,
        offer: &ExtDataControlOfferV1,
        ev: ext_data_control_offer_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = ev {
            self.offers.advertise(offer, mime_type);
        }
    }
}

delegate_dispatch!(ExtDataControlClient: [ExtDataControlSourceV1: ()] => TestDispatch);
impl HandleEvent<ExtDataControlSourceV1> for ExtDataControlClient {
    fn handle(
        &mut self,
        _: &ExtDataControlSourceV1,
        ev: ext_data_control_source_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                self.send_requests.push(mime_type.clone());
                if let Some(&byte_count) = self.streamed_payloads.get(&mime_type) {
                    let handle = thread::spawn(move || stream_payload(fd, byte_count));
                    self.stream_threads.push(handle);
                } else {
                    let mut file = File::from(fd);
                    if let Some(bytes) = self.payloads.get(&mime_type) {
                        let _ = file.write_all(bytes);
                    }
                }
            }
            ext_data_control_source_v1::Event::Cancelled => {
                self.cancelled_count += 1;
            }
            _ => {}
        }
    }
}

delegate_dispatch!(ExtDataControlClient: [KylverShellManagerV1: ()] => TestDispatch);
impl HandleEvent<KylverShellManagerV1> for ExtDataControlClient {
    fn handle(
        &mut self,
        _: &KylverShellManagerV1,
        ev: kylver_shell_manager_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if let kylver_shell_manager_v1::Event::CaptureEvent { event_json } = ev
            && let Ok(parsed) = serde_json::from_str::<CaptureEventPayload>(&event_json)
        {
            self.capture_events.push(parsed);
        }
    }
}

impl ExtDataControlClient {
    pub(super) fn attach_device(&mut self, qh: &QueueHandle<Self>) {
        let seat = self.seat.clone().expect("wl_seat bound");
        let mgr = self
            .dc_mgr
            .clone()
            .expect("ext_data_control_manager_v1 bound");
        self.dc_dev = Some(mgr.get_data_device(&seat, qh, ()));
    }
}

fn stream_payload(fd: OwnedFd, byte_count: usize) {
    let mut file = File::from(fd);
    let chunk = vec![b'Z'; 64 * 1024];
    let mut remaining = byte_count;
    while remaining > 0 {
        let n = remaining.min(chunk.len());
        if !write_chunk(&mut file, &chunk[..n]) {
            return;
        }
        remaining -= n;
    }
}

fn wait_writable(file: &File) -> bool {
    use smithay::reexports::rustix::event::{PollFd, PollFlags, poll};
    let mut fds = [PollFd::new(file, PollFlags::OUT)];
    poll(&mut fds, None).is_ok()
}

fn write_chunk(file: &mut File, chunk: &[u8]) -> bool {
    use std::io::ErrorKind;

    let mut offset = 0;
    while offset < chunk.len() {
        match file.write(&chunk[offset..]) {
            Ok(0) => return false,
            Ok(written) => offset += written,
            Err(err) if err.kind() == ErrorKind::WouldBlock && wait_writable(file) => continue,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
    true
}
