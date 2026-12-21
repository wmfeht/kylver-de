// SPDX-License-Identifier: MIT

use super::*;
use std::path::Path;

impl Watcher {
    pub(super) fn live(conn: Connection, registry: &str, device: &str) -> Self {
        let mut peer = Self::new(conn);
        peer.roundtrip(registry);
        peer.client.attach_device(&peer.qh);
        peer.roundtrip(device);
        peer
    }
}

impl App {
    pub(super) fn map(&mut self, registry: &str, device: &str) -> MappedAppWindow {
        self.roundtrip(registry);
        self.client.dd = Some(
            self.client
                .dd_mgr
                .as_ref()
                .expect("dd_mgr")
                .get_data_device(self.client.seat.as_ref().expect("wl_seat"), &self.qh, ()),
        );
        self.roundtrip(device);
        map_app_window(&mut self.queue, &mut self.client)
    }
}

pub(super) fn click_owner(handle: &HeadlessHandle, owner: &mut App) -> u32 {
    // Click inside the mapped window's settled content area to obtain a genuine seat button serial.
    let poses = handle.window_poses().expect("window poses");
    let pose = poses.first().expect("mapped window pose");
    let click_x = f64::from(pose.desired.rect.x + pose.desired.rect.width * 0.5);
    let click_y = f64::from(pose.desired.rect.y + pose.desired.rect.height * 0.5);
    handle
        .send_pointer_motion(click_x, click_y)
        .expect("motion");
    handle.send_pointer_button(0x110, true).expect("press");
    handle.send_pointer_button(0x110, false).expect("release");
    let serial_deadline = Instant::now() + Duration::from_secs(2);
    while owner.client.last_button_serial.is_none() && Instant::now() < serial_deadline {
        owner.roundtrip("serial roundtrip");
    }
    owner
        .client
        .last_button_serial
        .expect("real pointer press serial")
}

pub(super) fn check_live_offers(
    owner: &mut App,
    ext: &mut Watcher,
    wlr_watcher: &mut WlrDataControlPeer,
    live_payload: &[u8],
) {
    // 4. Both watchers must observe the live offer and receive exact bytes over pipes.
    let offer_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < offer_deadline {
        ext.roundtrip("ext poll");
        wlr_watcher.roundtrip();
        owner.roundtrip("owner pump");
        if ext.client.offers.current.is_some() && wlr_watcher.current_offer_id_and_mimes().is_some()
        {
            break;
        }
    }

    let ext_offer = ext
        .client
        .offers
        .current
        .clone()
        .expect("ext_data_control must receive live selection offer");
    assert!(
        ext.client
            .offers
            .current_mimes()
            .contains(&"text/plain;charset=utf-8".to_owned()),
        "ext offer mimes: {:?}",
        ext.client.offers.current_mimes()
    );
    let (ext_r, ext_w) = pipe_with(PipeFlags::CLOEXEC).expect("ext pipe");
    ext_offer.receive("text/plain;charset=utf-8".to_owned(), ext_w.as_fd());
    drop(ext_w);
    ext.roundtrip("ext receive");
    owner.roundtrip("owner serve ext");
    assert_eq!(read_fd_bytes(ext_r), live_payload);

    let (wlr_offer_id, wlr_mimes) = wlr_watcher
        .current_offer_id_and_mimes()
        .expect("zwlr_data_control must receive live selection offer");
    assert!(
        wlr_mimes.contains(&"text/plain;charset=utf-8".to_owned()),
        "wlr offer mimes: {wlr_mimes:?}"
    );
    let wlr_r = wlr_watcher.request_receive(&wlr_offer_id, "text/plain;charset=utf-8");
    owner.roundtrip("owner serve wlr");
    assert_eq!(read_fd_bytes(wlr_r), live_payload);
}

pub(super) fn check_reverse_offer(ext: &mut Watcher, wlr_watcher: &mut WlrDataControlPeer) {
    // 5. Reverse direction: `zwlr_data_control_v1` sets a selection and `ext_data_control_v1`
    //    receives its live bytes over a pipe.
    let wlr_payload = b"from zwlr data control".to_vec();
    let prev_ext_sel_events = ext.client.offers.events;
    wlr_watcher.set_selection("text/plain", wlr_payload.clone());

    let rev_deadline = Instant::now() + Duration::from_secs(2);
    while ext.client.offers.events == prev_ext_sel_events && Instant::now() < rev_deadline {
        ext.roundtrip("ext wait rev");
        wlr_watcher.roundtrip();
    }
    let ext_rev_offer = ext
        .client
        .offers
        .current
        .clone()
        .expect("ext_data_control must see zwlr selection");
    let (rev_r, rev_w) = pipe_with(PipeFlags::CLOEXEC).expect("rev pipe");
    ext_rev_offer.receive("text/plain".to_owned(), rev_w.as_fd());
    drop(rev_w);
    ext.roundtrip("ext receive rev");
    wlr_watcher.roundtrip();
    assert_eq!(read_fd_bytes(rev_r), wlr_payload);
}

pub(super) fn publish_then_disconnect(handle: &HeadlessHandle, watcher: &mut Watcher) {
    let a_conn = Connection::from_socket(
        UnixStream::connect(handle.socket_path()).expect("connect client A"),
    )
    .expect("client A conn");
    let mut owner = Watcher::live(a_conn, "A registry", "A device");

    owner.client.payloads.insert(
        "text/plain;charset=utf-8".to_owned(),
        b"hello persisted".to_vec(),
    );
    let src = owner
        .client
        .dc_mgr
        .as_ref()
        .expect("dc_mgr")
        .create_data_source(&owner.qh, ());
    src.offer("text/plain;charset=utf-8".to_owned());
    owner
        .client
        .dc_dev
        .as_ref()
        .expect("dc_dev")
        .set_selection(Some(&src));
    owner.roundtrip("A set_selection");

    // Pump Client A until the compositor's eager snapshot reader has pulled the payload.
    let snap_deadline = Instant::now() + Duration::from_secs(2);
    while owner.client.send_requests.is_empty() && Instant::now() < snap_deadline {
        owner.roundtrip("A snapshot pump");
    }
    assert!(
        owner
            .client
            .send_requests
            .iter()
            .any(|m| m == "text/plain;charset=utf-8"),
        "compositor must eagerly snapshot non-secret selection before Client A exits"
    );
    // Pump watcher once so its baseline selection event count reflects Client A's live offer.
    watcher.roundtrip("watcher pre-disconnect");
    // Drop Client A connection here -> simulates source app exiting!
}

pub(super) fn check_promotion(watcher: &mut Watcher) {
    // Wait for compositor to detect disconnect and promote persisted cache.
    let prev_events = watcher.client.offers.events;
    let promo_deadline = Instant::now() + Duration::from_secs(2);
    while watcher.client.offers.events == prev_events && Instant::now() < promo_deadline {
        watcher.roundtrip("wait promotion");
    }
    assert!(
        watcher.client.offers.events > prev_events,
        "watcher must receive a fresh promoted selection event after Client A disconnects"
    );
    assert!(
        watcher.client.offers.current.is_some(),
        "clipboard must remain populated after Client A disconnects"
    );
}

pub(super) fn clear_then_disconnect(handle: &HeadlessHandle) {
    let c_conn = Connection::from_socket(
        UnixStream::connect(handle.socket_path()).expect("connect client C"),
    )
    .expect("client C conn");
    let mut owner = Watcher::live(c_conn, "C registry", "C device");

    owner
        .client
        .payloads
        .insert("text/plain".to_owned(), b"temporary".to_vec());
    let src = owner
        .client
        .dc_mgr
        .as_ref()
        .expect("dc_mgr")
        .create_data_source(&owner.qh, ());
    src.offer("text/plain".to_owned());
    owner
        .client
        .dc_dev
        .as_ref()
        .expect("dc_dev")
        .set_selection(Some(&src));
    owner.roundtrip("C set");

    let snap_dl = Instant::now() + Duration::from_secs(2);
    while owner.client.send_requests.is_empty() && Instant::now() < snap_dl {
        owner.roundtrip("C snap");
    }
    assert!(
        owner.client.send_requests.iter().any(|m| m == "text/plain"),
        "compositor must eagerly snapshot Client C before explicit clear"
    );

    // Now explicitly clear while still live.
    owner
        .client
        .dc_dev
        .as_ref()
        .expect("dc_dev")
        .set_selection(None);
    owner.roundtrip("C explicit clear");
}

pub(super) fn capture(control_sock: &Path, shot_path: &Path) {
    // 3. Trigger native screenshot-to-clipboard via Control IPC (in-process compositor publication,
    //    zero `wl-copy` subprocess spawned).
    let resp = send_request(
        control_sock,
        &ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 8,
                    y: 12,
                    width: 80,
                    height: 60,
                },
                include_cursor: false,
                copy_to_clipboard: true,
                save_path: Some(shot_path.to_string_lossy().into_owned()),
                annotate: false,
            },
        },
    )
    .expect("send screenshot IPC");
    assert!(resp.is_ok(), "unexpected screenshot IPC error: {resp:?}");
}

fn saved(watcher: &Watcher) -> bool {
    watcher.client.capture_events.iter().any(|ev| {
        matches!(
            ev,
            CaptureEventPayload::ScreenshotSaved {
                width: 80,
                height: 60,
                copied_to_clipboard: true,
                ..
            }
        )
    })
}

pub(super) fn wait_for_capture(watcher: &mut Watcher, app: &mut App) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        watcher.roundtrip("watcher roundtrip");
        app.roundtrip("app roundtrip");
        if saved(watcher) && both_have_offers(watcher, app) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert!(
        saved(watcher),
        "expected ScreenshotSaved {{ copied_to_clipboard: true }}, got {:?}",
        watcher.client.capture_events
    );
}

fn both_have_offers(watcher: &Watcher, app: &App) -> bool {
    watcher.client.offers.current.is_some() && app.client.offers.current.is_some()
}

pub(super) fn read_ext_png(watcher: &mut Watcher) -> Vec<u8> {
    // 4. Read `image/png` from `ext_data_control_offer_v1` and verify valid PNG + exact bytes.
    let ext_offer = watcher
        .client
        .offers
        .current
        .clone()
        .expect("ext_data_control must receive image/png offer");
    assert_eq!(
        watcher.client.offers.current_mimes(),
        vec!["image/png".to_owned()]
    );
    let (ext_r, ext_w) = pipe_with(PipeFlags::CLOEXEC).expect("ext png pipe");
    ext_offer.receive("image/png".to_owned(), ext_w.as_fd());
    drop(ext_w);
    watcher.roundtrip("ext png roundtrip");
    read_fd_bytes(ext_r)
}

pub(super) fn read_app_png(app: &mut App) -> Vec<u8> {
    // 5. Read `image/png` from regular focused client's `wl_data_offer` and verify exact bytes.
    let app_offer = app
        .client
        .offers
        .current
        .clone()
        .expect("focused wl_data_device client must receive image/png offer");
    let app_mimes = app
        .client
        .offers
        .mimes
        .get(&app_offer.id())
        .cloned()
        .unwrap_or_default();
    assert_eq!(app_mimes, vec!["image/png".to_owned()]);
    let (app_r, app_w) = pipe_with(PipeFlags::CLOEXEC).expect("app png pipe");
    app_offer.receive("image/png".to_owned(), app_w.as_fd());
    drop(app_w);
    app.roundtrip("app png roundtrip");
    read_fd_bytes(app_r)
}
