// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn drag_and_drop_transfers_file_uri_between_two_clients() {
    let harness = TestHarness::start(Size::new(1000, 600));
    let mut a = harness.connect();
    let mut b = harness.connect();

    // Bind wl_pointer and wl_data_device on both clients.
    a.bind_pointer("seat A");
    a.state.data_device = Some(
        a.state
            .data_device_manager
            .as_ref()
            .expect("ddm A")
            .get_data_device(a.state.seat.as_ref().expect("seat A"), &a.qh, ()),
    );
    b.bind_pointer("seat B");
    b.state.data_device = Some(
        b.state
            .data_device_manager
            .as_ref()
            .expect("ddm B")
            .get_data_device(b.state.seat.as_ref().expect("seat B"), &b.qh, ()),
    );

    // Map Window A (left master: x=12..543) and Window B (right stack: x=553..988).
    let win_a = a.map(1);
    a.sync("roundtrip A");

    let win_b = b.map(2);
    b.sync("roundtrip B");
    a.sync("roundtrip A split");

    let expected_uri = "file:///home/user/report.pdf\r\n";
    let (source, drag_icon) = start_drag(&harness, &mut a, &win_a, expected_uri);
    drop_on_target(&harness, &mut b);
    receive_uri(&mut a, &mut b, expected_uri);
    drag_icon.destroy();
    source.destroy();
    win_b.destroy();
    win_a.destroy();
    a.try_roundtrip();
    b.try_roundtrip();
    harness.handle.stop().expect("clean headless shutdown");
}

fn start_drag(
    harness: &TestHarness,
    a: &mut Session,
    win_a: &ManagedTestWindow,
    expected_uri: &str,
) -> (wl_data_source::WlDataSource, wl_surface::WlSurface) {
    // Press left mouse button over Window A to establish an implicit pointer grab serial.
    harness
        .handle
        .send_pointer_motion(200.0, 300.0)
        .expect("move pointer over A");
    harness
        .handle
        .send_pointer_button(0x110, true)
        .expect("press left button on A");
    a.wait(|s| s.last_button_press_serial.is_some());
    let press_serial = a.state.last_button_press_serial.expect("press serial");

    // Client A starts a file URI drag with a preview icon surface.
    a.state.dnd_payload_to_send = Some(expected_uri.to_owned());
    let source = a
        .state
        .data_device_manager
        .as_ref()
        .expect("ddm A")
        .create_data_source(&a.qh, ());
    source.offer("text/uri-list".to_owned());
    source.set_actions(
        wl_data_device_manager::DndAction::Copy | wl_data_device_manager::DndAction::Move,
    );
    let drag_icon = a
        .state
        .compositor
        .as_ref()
        .expect("compositor A")
        .create_surface(&a.qh, ());
    drag_icon.commit();
    a.state.data_device.as_ref().expect("dd A").start_drag(
        Some(&source),
        &win_a.surface,
        Some(&drag_icon),
        press_serial,
    );
    a.sync("start_drag roundtrip");
    (source, drag_icon)
}

fn drop_on_target(harness: &TestHarness, b: &mut Session) {
    // Drag pointer across onto Window B and move slightly inside it.
    harness
        .handle
        .send_pointer_motion(760.0, 300.0)
        .expect("drag over B");
    harness
        .handle
        .send_pointer_motion(775.0, 310.0)
        .expect("drag motion inside B");
    b.wait(|s| {
        s.dnd_entered
            && s.dnd_motion_count >= 1
            && s.dnd_offers.iter().any(|m| m == "text/uri-list")
    });
    // Flush B's accept + set_actions to the compositor before dropping.
    b.sync("roundtrip B accept");

    // Release button over Window B to perform the drop.
    harness
        .handle
        .send_pointer_button(0x110, false)
        .expect("release button over B");
    b.wait(|s| s.dnd_dropped);
}

fn receive_uri(a: &mut Session, b: &mut Session, expected_uri: &str) {
    // Client B receives the file URI payload over a Unix pipe and marks the drop finished.
    let (read_fd, write_fd) = rustix::pipe::pipe().expect("create DnD pipe");
    let offer = b
        .state
        .active_offer
        .clone()
        .expect("active data offer on B");
    offer.receive("text/uri-list".to_owned(), write_fd.as_fd());
    drop(write_fd);
    b.sync("flush receive on B");

    // Pump Client A so it handles `wl_data_source::send` and writes the URI to the pipe.
    a.wait(|s| s.dnd_drop_performed);

    let mut received = String::new();
    File::from(read_fd)
        .read_to_string(&mut received)
        .expect("read file URI from DnD pipe");
    assert_eq!(received, expected_uri);

    offer.finish();
    b.sync("flush finish on B");
    a.wait(|s| s.dnd_finished);
    assert!(!a.state.dnd_cancelled);
}
