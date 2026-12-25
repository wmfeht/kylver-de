// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixListener;

use kylver_protocol::ipc::broker::scene::{ConsentWindow, FRAME_BYTES, PANEL_READ_LIMIT, VERSION};

use super::*;

#[path = "window/updates.rs"]
mod updates;

fn snapshot(id: u16, scope: &str) -> Value {
    json!({"id":id, "op":"desktop.snapshot","scope":scope})
}

fn begin(broker: &Broker, listener: &UnixListener) -> (Client, UnixStream, Value) {
    let (client, peer, request) =
        scene::begin::<ConsentWindow>(snapshot(2, "focused_window"), broker, listener);
    assert_eq!(request.version, VERSION);
    let mut response = observation(request.focused_window);
    response["event"] = json!("window");
    (client, peer, response)
}

fn observation(grant: std::num::NonZeroU64) -> Value {
    json!({
        "scope":{"version":VERSION, "grant":grant,"window":41},
        "structural_revision":3,"output_id":8,"output_epoch":1,
        "bounds_logical":[0,30,640,320],"scale_120":120,
        "focused":true,"keyboard_owner":false,"pointer_target":true,"blocking_modal":false
    })
}

fn refused(reply: Value) {
    assert_eq!(reply["error"]["code"], "denied", "{reply}");
    for key in [
        "window",
        "focused_window",
        "surface",
        "bounds_logical",
        "cursor",
    ] {
        assert!(reply.get(key).is_none());
    }
}

#[test]
fn window_demo_rejects_unrelated_or_missing_approval_without_reprompting() {
    let (broker, listener) = scene::start("--demo-window-inspection");
    for case in ["denied", "version", "grant", "focus", "title", "bounds"] {
        let (mut client, mut peer, mut reply) = begin(&broker, &listener);
        match case {
            "denied" => reply = json!({"event":"revoked"}),
            "version" => reply["scope"]["version"] = json!(0),
            "grant" => {
                reply["scope"]["grant"] = json!(if reply["scope"]["grant"] == 1 { 2 } else { 1 })
            }
            "focus" => reply["focused"] = json!(false),
            "title" => reply["title"] = json!("Private"),
            "bounds" => reply["bounds_logical"][3] = json!(0),
            _ => unreachable!(),
        }
        write_frame(&mut peer, &reply, FRAME_BYTES).expect("scene");
        refused(client.receive());
        refused(client.request(snapshot(3, "focused_window")));
    }
}

#[test]
fn window_demo_bounds_one_connection_to_eight_distinct_snapshots() {
    let (broker, listener) = scene::start("--demo-window-inspection");
    let (mut client, mut peer, reply) = begin(&broker, &listener);
    write_frame(&mut peer, &reply, FRAME_BYTES).expect("scene");
    let first = client.receive();
    let surface = first["surface"].as_str().expect("granted surface");
    let window = first["window"].as_str().expect("opaque");
    assert_ne!(surface, "focused_window");
    assert_eq!(first["focused_window"], window);
    assert_eq!(first["keyboard_owner"], Value::Null);
    assert_eq!(first["pointer_target"]["ref"], window);
    assert!(first.get("scope").is_none());
    refused(client.request(snapshot(2, surface)));
    refused(client.request(snapshot(31, "focused_window")));
    refused(client.request(snapshot(32, "other")));
    refused(client.request(json!({"id":33,"op":"ui.inspect","scope":surface})));
    let mut other = broker.connect();
    assert_eq!(
        other.request(json!({"id":1,"op":"hello","version":1,"request":["inspect"]}))["granted"],
        json!([])
    );
    refused(other.request(snapshot(2, surface)));
    for id in 3..=PANEL_READ_LIMIT + 1 {
        let mut request = snapshot(id, surface);
        request["changes_since"] = first["cursor"].clone();
        let reply = client.request(request.clone());
        assert_eq!(reply["unchanged"], true, "{reply}");
        assert_eq!(reply["cursor"], first["cursor"]);
        refused(client.request(request));
    }
    refused(client.request(snapshot(51, surface)));
    scene::ready(&peer);
    refused(client.request(snapshot(52, "focused_window")));
}

#[test]
fn window_demo_stops_returning_data_after_revocation() {
    let (broker, listener) = scene::start("--demo-window-inspection");
    let (mut client, mut peer, reply) = begin(&broker, &listener);
    write_frame(&mut peer, &reply, FRAME_BYTES).expect("scene");
    let first = client.receive();
    let surface = first["surface"].as_str().expect("granted surface");
    write_frame(&mut peer, &json!({"event":"revoked"}), FRAME_BYTES).expect("stop");
    refused(client.request(snapshot(3, surface)));
    refused(client.request(snapshot(4, "focused_window")));
}
