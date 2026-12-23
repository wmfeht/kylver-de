// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixListener;

use kylver_protocol::ipc::broker::scene::{
    ConsentBar, FRAME_BYTES, VERSION, path, receive_request,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::sockopt::socket_peercred;

use super::*;

fn start() -> (Broker, UnixListener) {
    let directory = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .expect("runtime");
    let binary = directory.path().join("kylver-broker");
    fs::copy(BIN, &binary).expect("broker copy");
    symlink(
        std::env::current_exe().expect("test executable"),
        directory.path().join("kylver"),
    )
    .expect("mock compositor");
    let control = directory.path().join("control.sock");
    let scene = UnixListener::bind(path(&control)).expect("scene");
    let child = Command::new(binary)
        .arg("--demo-panel-inspection")
        .env("XDG_RUNTIME_DIR", directory.path())
        .env("KYLVER_SOCKET", control)
        .spawn()
        .expect("start broker");
    (Broker { child, directory }, scene)
}

fn ready(fd: &impl std::os::fd::AsFd) {
    let timeout = Timespec::try_from(Duration::from_secs(2)).expect("timeout");
    assert_eq!(
        poll(&mut [PollFd::new(fd, PollFlags::IN)], Some(&timeout)),
        Ok(1)
    );
}

fn inspect() -> Value {
    json!({"id":2,"op":"ui.inspect","scope":"status_bar"})
}

fn begin(broker: &Broker, scene: &UnixListener) -> (Client, UnixStream, Value) {
    let mut client = broker.connect();
    let hello = client.request(json!({"id":1,"op":"hello","version":1,"request":["inspect"]}));
    assert_eq!(hello["granted"], json!([]));
    write_frame(client.0.get_mut(), &inspect(), MAX_REQUEST_BYTES).expect("inspect");
    ready(scene);
    let (peer, _) = scene.accept().expect("broker connection");
    let mut bytes = [0; FRAME_BYTES];
    ready(&peer);
    let (n, fd) = receive_request(&peer, &mut bytes).expect("consent");
    let request = read_frame::<ConsentBar>(&mut &bytes[..n], FRAME_BYTES)
        .expect("frame")
        .expect("request");
    assert_eq!(request.version, VERSION);
    assert_eq!(
        socket_peercred(fd.expect("client")).expect("identity").pid,
        rustix::process::getpid()
    );
    let observation = json!({
        "scene":{
            "scope":{"version":VERSION,"grant":request.status_bar,"panel":1},
            "structural_revision":1,"shell_generation":2,"wl_surface_id":7,
            "output_id":1,"output_epoch":1,"origin_logical":[0,0],
            "size_logical":[640,32],"scale_120":120,"last_frame_seq":8,
            "routing":{"keyboard_owner":true,"pointer_target":false,"blocking_modal":false}
        },
        "tree":{
            "wl_surface_id":7,"frame_seq":8,"semantic_revision":1,
            "size_logical":[640,32],"scale_120":120,
            "nodes":[{"node":1,"depth":1,"role":"button","name":"Fixture button",
                "name_status":"ok","bounds_logical":[1,1,10,10],"states":["focused","selected"],"actions":["click"]}]
        }
    });
    (client, peer, observation)
}

fn refused(reply: Value) {
    assert_eq!(reply["error"]["code"], "denied", "{reply}");
    assert!(reply.get("controls").is_none());
    assert!(!reply.to_string().contains("Fixture button"));
}

#[test]
fn panel_demo_rejects_mismatched_or_missing_approval_without_reprompting() {
    let (broker, scene) = start();
    for case in [
        "eof",
        "nonce",
        "version",
        "generation",
        "routing",
        "unknown",
        "extra",
    ] {
        let (mut client, mut peer, mut response) = begin(&broker, &scene);
        match case {
            "eof" => peer.shutdown(Shutdown::Write).expect("closed"),
            "nonce" => {
                response["scene"]["scope"]["grant"] =
                    json!(if response["scene"]["scope"]["grant"] == 1 {
                        2
                    } else {
                        1
                    });
            }
            "version" => response["scene"]["scope"]["version"] = json!(0),
            "generation" => response["scene"]["shell_generation"] = json!(0),
            "routing" => response["scene"]["routing"]["keyboard_owner"] = json!("window"),
            "unknown" => response["scene"]["routing"]["window"] = json!(31),
            _ => {}
        }
        if case != "eof" {
            let mut wire = Vec::new();
            write_frame(&mut wire, &response, MAX_REPLY_BYTES).expect("frame");
            if case == "extra" {
                wire.push(b'!');
            }
            peer.write_all(&wire).expect("respond");
        }
        refused(client.receive());
        refused(client.request(inspect()));
    }
}

#[test]
fn panel_demo_binds_the_initial_read_and_revocation_to_one_connection() {
    let (broker, scene) = start();
    let (mut client, mut peer, response) = begin(&broker, &scene);
    write_frame(&mut peer, &response, MAX_REPLY_BYTES).expect("observation");
    let first = client.receive();
    assert_eq!(first["id"], 2);
    assert_eq!(first["controls"][0]["name"], "Fixture button", "{first}");
    assert_eq!(first["controls"][0]["actions"], json!([]));
    let surface = first["surface"].as_str().expect("opaque surface");
    assert_ne!(surface, "status_bar");
    refused(client.request(inspect()));
    refused(client.request(json!({"id":3,"op":"ui.inspect","scope":"other"})));
    refused(client.request(json!({"id":4,"op":"ui.screenshot","surface":surface})));
    let mutation =
        client.request(json!({"id":5,"op":"ui.act","request_id":"one","ref":"x","action":"click"}));
    assert_eq!(mutation["delivered"], false);
    refused(mutation);
    let snapshot = json!({"id":6,"op":"desktop.snapshot","scope":surface});
    let reply = client.request(snapshot.clone());
    assert_eq!(reply["frame_id"], first["frame_id"]);
    assert_eq!(
        reply["keyboard_owner"],
        json!({"kind":"panel","surface":surface,"ref":first["controls"][0]["ref"]})
    );
    assert_eq!(reply["selected_item"], first["controls"][0]["ref"]);
    assert_eq!(reply.get("pointer_target"), Some(&Value::Null));
    assert!(!reply.to_string().contains("Fixture button"));
    refused(client.request(snapshot));
    let found = client.request(json!({"id":7,"op":"ui.find","within":{"surface":surface},"role":"button","name":"Fixture button"}));
    assert_eq!(found["ref"], first["controls"][0]["ref"]);
    let stable =
        client.request(json!({"id":8,"op":"ui.wait","until":{"surface":surface,"stable_ms":1}}));
    assert_eq!(stable["stable_ms"], 1);
    let wait = json!({"id":9,"op":"ui.wait","until":{"surface":surface,"stable_ms":5000}});
    write_frame(client.0.get_mut(), &wait, MAX_REQUEST_BYTES).expect("wait");
    thread::sleep(Duration::from_millis(50));
    peer.write_all(b"!").expect("revoke");
    refused(client.receive());
    refused(client.request(json!({"id":10,"op":"ui.inspect","scope":surface})));
    refused(client.request(inspect()));
}
