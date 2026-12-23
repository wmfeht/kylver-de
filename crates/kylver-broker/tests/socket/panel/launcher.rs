// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::broker::scene::{ConsentLauncher, PANEL_READ_LIMIT};

use super::*;

fn start() -> (Broker, UnixListener) {
    scene::start("--demo-launcher-inspection")
}

fn inspect() -> Value {
    json!({"id":2,"op":"ui.inspect","scope":"launcher"})
}

fn begin(broker: &Broker, scene: &UnixListener) -> (Client, UnixStream, Value) {
    let (client, peer, request) = scene::begin::<ConsentLauncher>(inspect(), broker, scene);
    assert_eq!(request.version, VERSION);
    let observation = json!({"launcher":{
        "scene":{
            "scope":{"version":VERSION,"grant":request.launcher,"panel":4},
            "structural_revision":2,"shell_generation":2,"wl_surface_id":7,
            "output_id":1,"output_epoch":1,"origin_logical":[100,80],
            "size_logical":[640,480],"scale_120":120,"last_frame_seq":8,
            "routing":{"keyboard_owner":true,"pointer_target":false,"blocking_modal":false}
        },
        "tree":{
            "wl_surface_id":7,"frame_seq":8,"semantic_revision":1,
            "size_logical":[640,480],"scale_120":120,
            "nodes":[
                {"node":1,"depth":1,"role":"option","name":null,
                    "name_status":"missing","bounds_logical":[1,1,10,10],"states":["selected"],"actions":[]},
                {"node":2,"depth":1,"role":"gridcell","name":null,
                    "name_status":"missing","bounds_logical":[12,1,10,10],"states":[],"actions":[]}
            ]
        }
    }});
    (client, peer, observation)
}

fn refresh(peer: &mut UnixStream, response: &Value) {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &json!({"event":"refreshing"}), MAX_REPLY_BYTES).expect("marker");
    write_frame(&mut bytes, response, MAX_REPLY_BYTES).expect("update");
    peer.write_all(&bytes).expect("send");
}

fn advance(response: &mut Value, seq: u32) {
    response["launcher"]["scene"]["last_frame_seq"] = json!(seq);
    response["launcher"]["tree"]["frame_seq"] = json!(seq);
}

#[test]
fn launcher_observes_anonymous_results_and_only_unambiguous_selection() {
    let (broker, scene) = start();
    let (mut client, mut peer, mut response) = begin(&broker, &scene);
    write_frame(&mut peer, &response, MAX_REPLY_BYTES).expect("observation");
    let first = client.receive();
    let surface = first["surface"].as_str().expect("opaque surface");
    assert_ne!(surface, "launcher");
    let node = &first["controls"][0];
    assert_eq!(node["role"], "option");
    assert_eq!(node["name_status"], "missing");
    assert!(node["name"].is_null());
    assert_eq!(node["actions"], json!([]));
    assert_eq!(first["controls"][1]["role"], "gridcell");
    let snapshot = |id| json!({"id":id,"op":"desktop.snapshot","scope":surface});
    let reply = client.request(snapshot(3));
    assert_eq!(reply["selected_item"], node["ref"]);
    assert_eq!(
        reply["keyboard_owner"],
        json!({"kind":"panel","surface":surface,"ref":surface})
    );
    advance(&mut response, 9);
    response["launcher"]["tree"]["nodes"][1]["states"] = json!(["selected"]);
    refresh(&mut peer, &response);
    let ambiguous = client.request(snapshot(4));
    assert_eq!(ambiguous.get("selected_item"), Some(&Value::Null));
    assert_ne!(ambiguous["frame_id"], first["frame_id"]);
    advance(&mut response, 10);
    response["launcher"]["scene"]["structural_revision"] = json!(3);
    response["launcher"]["tree"]["nodes"]
        .as_array_mut()
        .expect("nodes")
        .pop();
    refresh(&mut peer, &response);
    let wait =
        client.request(json!({"id":5,"op":"ui.wait","until":{"surface":surface,"stable_ms":1}}));
    assert_eq!(wait["stable_ms"], 1);
    let next = client.request(json!({"id":6,"op":"ui.inspect","scope":surface}));
    assert_eq!(next["structural_revision"], 3);
    assert_eq!(next["frame_id"], wait["frame_id"]);
    assert_eq!(next["controls"].as_array().expect("controls").len(), 1);
    assert_ne!(next["controls"][0]["ref"], node["ref"]);
    assert_eq!(
        client.request(snapshot(7))["selected_item"],
        next["controls"][0]["ref"]
    );
}

#[test]
fn launcher_limits_one_grant_to_eight_scoped_reads_without_find_or_actions() {
    let (broker, scene) = start();
    let (mut client, mut peer, response) = begin(&broker, &scene);
    write_frame(&mut peer, &response, MAX_REPLY_BYTES).expect("observation");
    let first = client.receive();
    let surface = first["surface"].as_str().expect("opaque surface");
    refused(client.request(json!({"id":3,"op":"ui.inspect","scope":"launcher"})));
    refused(client.request(
        json!({"id":4,"op":"ui.find","within":{"surface":surface},"role":"option","name":"secret"}),
    ));
    let action = client.request(json!({"id":5,"op":"ui.act","request_id":"one","ref":first["controls"][0]["ref"],"action":"click"}));
    assert_eq!(action["delivered"], false);
    refused(action);
    let query = |id| json!({"id":id,"op":"ui.inspect","scope":surface});
    refused(client.request(query(2)));
    for id in 10..10 + PANEL_READ_LIMIT - 1 {
        let next = client.request(query(id));
        assert_eq!(next["controls"], first["controls"]);
    }
    refused(client.request(query(99)));
    refused(client.request(inspect()));
}

#[test]
fn launcher_refuses_private_or_unwrapped_observations_on_open_and_refresh() {
    let (broker, scene) = start();
    for update in [false, true] {
        for (field, value) in [
            ("role", json!("button")),
            ("name", json!("Fixture button")),
            ("name_status", json!("redacted")),
            ("states", json!(["focused"])),
            ("actions", json!(["click"])),
            ("depth", json!(2)),
            ("unwrapped", Value::Null),
        ] {
            let (mut client, mut peer, mut response) = begin(&broker, &scene);
            let mut query = inspect();
            if update {
                write_frame(&mut peer, &response, MAX_REPLY_BYTES).expect("observation");
                let first = client.receive();
                assert_eq!(first["ok"], true);
                query = json!({"id":3,"op":"ui.inspect","scope":first["surface"]});
                advance(&mut response, 9);
            }
            if field == "unwrapped" {
                response = response["launcher"].take();
            } else {
                let node = &mut response["launcher"]["tree"]["nodes"][0];
                if field == "name" {
                    node["name_status"] = json!("ok");
                }
                node[field] = value;
            }
            if update {
                refresh(&mut peer, &response);
                refused(client.request(query));
            } else {
                write_frame(&mut peer, &response, MAX_REPLY_BYTES).expect("observation");
                refused(client.receive());
            }
            refused(client.request(inspect()));
        }
    }
}

#[test]
fn launcher_refresh_preserves_identity_geometry_and_revision_order() {
    let (broker, scene) = start();
    for (field, value) in [
        ("structural_revision", json!(1)),
        ("last_frame_seq", json!(8)),
        ("shell_generation", json!(3)),
        ("output_id", json!(2)),
        ("output_epoch", json!(2)),
        ("origin_logical", json!([0, 0])),
        ("wl_surface_id", json!(9)),
        ("panel", json!(5)),
        ("grant", json!(0)),
    ] {
        let (mut client, mut peer, mut response) = begin(&broker, &scene);
        write_frame(&mut peer, &response, MAX_REPLY_BYTES).expect("observation");
        let first = client.receive();
        assert_eq!(first["ok"], true);
        advance(&mut response, 9);
        let panel = &mut response["launcher"];
        match field {
            "panel" => panel["scene"]["scope"]["panel"] = value,
            "grant" => {
                let grant = &mut panel["scene"]["scope"]["grant"];
                *grant = json!(if *grant == 1 { 2 } else { 1 });
            }
            "wl_surface_id" => {
                panel["tree"][field] = value.clone();
                panel["scene"][field] = value;
            }
            "last_frame_seq" => {
                panel["tree"]["frame_seq"] = value.clone();
                panel["scene"][field] = value;
            }
            _ => panel["scene"][field] = value,
        }
        refresh(&mut peer, &response);
        refused(client.request(json!({"id":3,"op":"ui.inspect","scope":first["surface"]})));
    }
}

#[test]
fn bar_consent_never_accepts_launcher_envelopes() {
    let (broker, scene) = super::start();
    let (mut client, mut peer, bar) = super::begin(&broker, &scene);
    write_frame(&mut peer, &json!({"launcher":bar}), MAX_REPLY_BYTES).expect("wrong mode");
    refused(client.receive());
    refused(client.request(inspect()));
}
