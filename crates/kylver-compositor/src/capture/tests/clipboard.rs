// SPDX-License-Identifier: MIT

use super::*;
use std::{
    io::Read,
    os::{fd::AsFd, unix::net::UnixStream},
};

use kylver_core::Action;
use smithay::reexports::{
    rustix::pipe::{PipeFlags, pipe_with},
    wayland_server::Display,
};
use wayland_client::{
    Connection,
    protocol::{wl_registry, wl_seat},
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
};

use crate::{data_control::MAX_PERSISTED_MIME_BYTES, state::ClientState};

#[derive(Default)]
struct WatcherState {
    seat: Option<wl_seat::WlSeat>,
    manager: Option<ext_data_control_manager_v1::ExtDataControlManagerV1>,
    device: Option<ext_data_control_device_v1::ExtDataControlDeviceV1>,
    offer_mimes: HashMap<wayland_client::backend::ObjectId, Vec<String>>,
    current_offer: Option<ext_data_control_offer_v1::ExtDataControlOfferV1>,
}

delegate_probe!(WatcherState: wl_registry::WlRegistry, () => registry);

impl WatcherState {
    fn registry(&mut self, msg: RegistryEvent<'_, Self>) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = msg.event
        {
            match interface.as_str() {
                "wl_seat" => self.seat = Some(msg.proxy.bind(name, version.min(5), msg.queue, ())),
                "ext_data_control_manager_v1" => {
                    self.manager = Some(msg.proxy.bind(name, version.min(1), msg.queue, ()));
                }
                _ => {}
            }
        }
    }
}

wayland_client::delegate_noop!(WatcherState: ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(WatcherState: ignore ext_data_control_manager_v1::ExtDataControlManagerV1);
delegate_probe!(
    WatcherState: ext_data_control_device_v1::ExtDataControlDeviceV1, () => selection,
    wayland_client::event_created_child!(
        WatcherState,
        ext_data_control_device_v1::ExtDataControlDeviceV1,
        [
            ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE =>
                (ext_data_control_offer_v1::ExtDataControlOfferV1, ()),
        ]
    );
);

impl WatcherState {
    fn selection(
        &mut self,
        msg: ProbeEvent<'_, Self, ext_data_control_device_v1::ExtDataControlDeviceV1>,
    ) {
        match msg.event {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                self.offer_mimes
                    .insert(wayland_client::Proxy::id(&id), Vec::new());
            }
            ext_data_control_device_v1::Event::Selection { id } => {
                self.current_offer = id;
            }
            _ => {}
        }
    }
}

delegate_probe!(WatcherState: ext_data_control_offer_v1::ExtDataControlOfferV1, () => offer);

impl WatcherState {
    fn offer(
        &mut self,
        msg: ProbeEvent<'_, Self, ext_data_control_offer_v1::ExtDataControlOfferV1>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = msg.event {
            self.offer_mimes
                .entry(wayland_client::Proxy::id(msg.proxy))
                .or_default()
                .push(mime_type);
        }
    }
}

#[test]
fn screenshot_to_clipboard_publishes_exact_png_over_ext_data_control_and_honest_status() {
    let dir = tempfile::tempdir().expect("tempdir");
    let shot_path = dir.path().join("native-clip.png");
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-clip-shot".to_owned(),
        CoreSize::new(640, 480),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;

    let (srv_sock, cli_sock) = UnixStream::pair().expect("watcher pair");
    let _cli = display
        .handle()
        .insert_client(srv_sock, Arc::new(ClientState::default()))
        .expect("insert watcher");
    let conn = Connection::from_socket(cli_sock).expect("conn");

    let mut client = TestClient::<WatcherState>::new(conn);
    let qh = client.queue.handle();
    client.pump(&mut display, &mut state, 8);
    let watcher = &mut client.data;
    watcher.device = Some(
        watcher
            .manager
            .as_ref()
            .expect("ext_data_control_manager_v1")
            .get_data_device(watcher.seat.as_ref().expect("wl_seat"), &qh, ()),
    );

    client.pump(&mut display, &mut state, 8);
    capture_to_clipboard(&mut state, &shot_path);
    let disk_png = assert_png_offer(&mut display, &mut state, &mut client, &shot_path);
    assert_clipboard_denials(&mut state, &shot_path, disk_png);
}

fn capture_to_clipboard(state: &mut KylverState, shot_path: &Path) {
    // 1. Capture screenshot with `copy_to_clipboard: true` -> publishes directly without wl-copy!
    let _ = state
        .execute_capture_action(CaptureAction::Screenshot {
            target: CaptureTarget::Region {
                x: 8,
                y: 12,
                width: 48,
                height: 32,
            },
            include_cursor: false,
            copy_to_clipboard: true,
            save_path: Some(shot_path.to_string_lossy().into_owned()),
            annotate: false,
        })
        .expect("queue screenshot");
    state.process_headless_captures();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saved_event = None;
    while Instant::now() < deadline {
        let events = state.drain_capture_completions();
        if let Some(ev) = events.into_iter().next() {
            saved_event = Some(ev);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        matches!(
            saved_event,
            Some(CaptureEventPayload::ScreenshotSaved {
                width: 48,
                height: 32,
                copied_to_clipboard: true,
                ..
            })
        ),
        "expected ScreenshotSaved with copied_to_clipboard == true, got {saved_event:?}"
    );
}

fn assert_png_offer(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    client: &mut TestClient<WatcherState>,
    shot_path: &Path,
) -> Vec<u8> {
    // 2. Verify ext-data-control-v1 watcher received exact PNG bytes matching the saved file!
    client.pump(display, state, 8);
    let watcher = &client.data;
    let offer = watcher
        .current_offer
        .clone()
        .expect("watcher must receive compositor-published PNG selection offer");
    let offered_mimes = watcher
        .offer_mimes
        .get(&wayland_client::Proxy::id(&offer))
        .cloned()
        .unwrap_or_default();
    assert_eq!(offered_mimes, vec!["image/png".to_owned()]);

    let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
    offer.receive("image/png".to_owned(), write_fd.as_fd());
    drop(write_fd);

    client.pump(display, state, 8);
    let mut pasted_png = Vec::new();
    std::fs::File::from(read_fd)
        .read_to_end(&mut pasted_png)
        .expect("read pasted PNG");
    let disk_png = std::fs::read(shot_path).expect("read saved PNG file");
    assert_eq!(
        pasted_png, disk_png,
        "ext-data-control-v1 clipboard bytes must match saved PNG byte-for-byte"
    );

    disk_png
}

fn assert_clipboard_denials(state: &mut KylverState, shot_path: &Path, disk_png: Vec<u8>) {
    // 3. Honest reporting: locked session MUST report `copied_to_clipboard == false`.
    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    let _ = state
        .capture
        .async_tx
        .send(AsyncCaptureCompletion::ScreenshotSaved {
            path: shot_path.to_string_lossy().into_owned(),
            hdr_path: None,
            width: 48,
            height: 32,
            png_bytes: Some(disk_png),
            annotate: false,
        });
    let locked_events = state.drain_capture_completions();
    assert!(matches!(
        locked_events.as_slice(),
        [CaptureEventPayload::ScreenshotSaved {
            copied_to_clipboard: false,
            ..
        }]
    ));

    // 4. Honest reporting: oversized PNG (> 8 MiB) MUST report `copied_to_clipboard == false`.
    state.dispatch(Action::SessionUnlocked);
    assert!(!state.core.is_locked());
    let _ = state
        .capture
        .async_tx
        .send(AsyncCaptureCompletion::ScreenshotSaved {
            path: shot_path.to_string_lossy().into_owned(),
            hdr_path: None,
            width: 48,
            height: 32,
            png_bytes: Some(vec![0x89; MAX_PERSISTED_MIME_BYTES + 1]),
            annotate: false,
        });
    let oversized_events = state.drain_capture_completions();
    assert!(matches!(
        oversized_events.as_slice(),
        [CaptureEventPayload::ScreenshotSaved {
            copied_to_clipboard: false,
            ..
        }]
    ));
}
