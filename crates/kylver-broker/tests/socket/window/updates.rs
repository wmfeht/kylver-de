// SPDX-License-Identifier: MIT

use std::io::Read;

use kylver_protocol::ipc::broker::scene::{ConsentWindowUpdates, WINDOW_REFRESH};

use super::*;

const UPDATES: &str = "focused_window_updates";

fn begin_updates(broker: &Broker, listener: &UnixListener) -> (Client, UnixStream, Value) {
    let (client, peer, request) =
        scene::begin::<ConsentWindowUpdates>(snapshot(2, UPDATES), broker, listener);
    assert_eq!(request.version, VERSION);
    let scene = observation(request.focused_window_updates);
    (
        client,
        peer,
        json!({"event":"window_update","scene":scene,"revision":1}),
    )
}

fn send(peer: &mut UnixStream, response: &Value) {
    write_frame(peer, response, FRAME_BYTES).expect("reply");
}

fn pull(client: &mut Client, peer: &mut UnixStream, query: &Value) {
    write_frame(client.0.get_mut(), query, MAX_REQUEST_BYTES).expect("snapshot");
    scene::ready(peer);
    let mut byte = [0];
    peer.read_exact(&mut byte).expect("refresh request");
    assert_eq!(byte, [WINDOW_REFRESH]);
}

fn since(id: u16, snapshot: &Value) -> Value {
    json!({"id":id, "op":"desktop.snapshot","scope":snapshot["surface"],"changes_since":snapshot["cursor"]})
}

#[test]
fn window_updates_cannot_use_a_fixed_receipt_or_the_reverse() {
    let (broker, listener) = scene::start("--demo-window-inspection");
    let (mut client, mut peer, mut update) = begin_updates(&broker, &listener);
    update["scene"]["event"] = json!("window");
    send(&mut peer, &update["scene"]);
    refused(client.receive());
    refused(client.request(snapshot(3, UPDATES)));

    let (mut client, mut peer, mut fixed) = begin(&broker, &listener);
    fixed.as_object_mut().expect("fixed event").remove("event");
    send(
        &mut peer,
        &json!({"event":"window_update","scene":fixed,"revision":1}),
    );
    refused(client.receive());

    let (mut client, mut peer, mut update) = begin_updates(&broker, &listener);
    update["revision"] = json!(2);
    send(&mut peer, &update);
    refused(client.receive());
}

#[test]
fn window_updates_rotate_references_and_cursors_within_the_original_budget() {
    let (broker, listener) = scene::start("--demo-window-inspection");
    let (mut client, mut peer, mut update) = begin_updates(&broker, &listener);
    send(&mut peer, &update);
    let first = client.receive();
    let surface = first["surface"].as_str().expect("surface");
    refused(client.request(snapshot(30, "focused_window")));
    refused(client.request(snapshot(31, UPDATES)));
    refused(client.request(snapshot(2, surface)));
    pull(&mut client, &mut peer, &since(3, &first));
    send(&mut peer, &update);
    let same = client.receive();
    assert_eq!(same["unchanged"], true);
    assert_eq!(same["cursor"], first["cursor"]);

    let mut last = first.clone();
    for id in [4, 5] {
        pull(&mut client, &mut peer, &since(id, &last));
        update["revision"] = json!(id);
        if id == 5 {
            update["scene"]["keyboard_owner"] = json!(true);
        }
        send(&mut peer, &update);
        let next = client.receive();
        assert_eq!(next["surface"], surface);
        assert_eq!(next["structural_revision"], first["structural_revision"]);
        assert_ne!(next["window"], last["window"]);
        assert!(
            next["cursor"].as_u64().expect("cursor") > last["cursor"].as_u64().expect("cursor")
        );
        assert_eq!(next["focused_window"], next["window"]);
        last = next;
    }
    assert_eq!(last["keyboard_owner"]["ref"], last["window"]);
    let stale = client.request(since(6, &first));
    assert_eq!(stale["error"]["code"], "cursor_expired");
    for id in 7..=PANEL_READ_LIMIT + 1 {
        pull(&mut client, &mut peer, &snapshot(id, surface));
        send(&mut peer, &update);
        let same = client.receive();
        assert_eq!(same["cursor"], last["cursor"]);
        assert_eq!(same["window"], last["window"]);
    }
    refused(client.request(snapshot(10, surface)));
}

#[test]
fn window_updates_never_reuse_a_scene_after_a_failed_pull() {
    let (broker, listener) = scene::start("--demo-window-inspection");
    for modify in [
        |e: &mut Value| e["revision"] = json!(0),
        |e: &mut Value| e["scene"]["scope"]["window"] = json!(42),
        |e: &mut Value| {
            let grant = &mut e["scene"]["scope"]["grant"];
            *grant = json!(if *grant == 1 { 2 } else { 1 });
        },
        |e: &mut Value| e["scene"]["output_id"] = json!(9),
        |e: &mut Value| e["scene"]["output_epoch"] = json!(2),
        |e: &mut Value| e["scene"]["focused"] = json!(false),
        |e: &mut Value| e["scene"]["structural_revision"] = json!(2),
        |e: &mut Value| e["scene"]["scale_120"] = json!(0),
        |e: &mut Value| e["scene"]["bounds_logical"][2] = json!(-1),
        |e: &mut Value| {
            e["revision"] = json!(1);
            e["scene"]["keyboard_owner"] = json!(true);
        },
        |e: &mut Value| *e = json!({"event":"revoked"}),
    ] {
        let (mut client, mut peer, mut update) = begin_updates(&broker, &listener);
        send(&mut peer, &update);
        let first = client.receive();
        pull(&mut client, &mut peer, &since(3, &first));
        update["revision"] = json!(2);
        modify(&mut update);
        send(&mut peer, &update);
        refused(client.receive());
        refused(client.request(since(4, &first)));
    }
}

#[test]
fn window_updates_bound_a_partial_reply() {
    let (broker, listener) = scene::start("--demo-window-inspection");
    let (mut client, mut peer, update) = begin_updates(&broker, &listener);
    send(&mut peer, &update);
    let first = client.receive();
    pull(&mut client, &mut peer, &since(3, &first));
    peer.write_all(b"{").expect("partial reply");
    refused(client.receive());
    refused(client.request(since(4, &first)));
}
