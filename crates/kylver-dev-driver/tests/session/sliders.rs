// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::Client;

const OUTPUT: &str = "Output volume (%)";

fn audio_panel(grants: &[&str]) -> Client {
    let mut client = Client::open(grants, false);
    let bar = client.send(json!({
        "id":2,"op":"ui.find","within":{"surface":"bar"},"key":"luau-bar:kylver.audio:audio_bar_btn"
    }));
    let opened = if grants.contains(&"semantic_act") {
        client.send(
            json!({"id":3,"op":"ui.act","action":"click","request_id":"open","ref":bar["ref"]}),
        )
    } else {
        client.send(json!({"id":3,"op":"input.perform","request_id":"open","ref":bar["ref"],"events":[{"click":true}]}))
    };
    assert_eq!(opened["ok"], true, "{opened}");
    client
}

fn find(client: &mut Client, name: &str) -> Value {
    let control = client.send(json!({
        "id":4,"op":"ui.find","within":{"surface":"audio"},"role":"slider","name":name
    }));
    assert_eq!(control["ok"], true, "{control}");
    control
}

fn output(controls: &Value) -> &Value {
    controls
        .as_array()
        .expect("controls")
        .iter()
        .find(|c| c["name"] == OUTPUT)
        .expect("volume")
}

#[test]
fn slider_metadata_and_mark_action_follow_the_rendered_volume() {
    let mut client = audio_panel(&["inspect", "semantic_act", "capture"]);
    let slider = find(&mut client, OUTPUT);
    assert_eq!(slider["value"], 68.0);
    assert_eq!(
        slider["actions"],
        json!(["set_value", "increment", "decrement", "reveal"])
    );
    assert_eq!(
        slider["range"],
        json!({"min":0.0,"max":150.0,"step":1.0,"unit":"%"})
    );
    assert_eq!(find(&mut client, "Input volume (%)")["range"]["max"], 100.0);
    let inspected = client.send(json!({"id":5,"op":"ui.inspect","ref":slider["ref"]}));
    let image = client.send(
        json!({"id":6,"op":"ui.screenshot","annotate":{"mode":"interactive","action":"set_value"}}),
    );
    let mark = output(&image["control_map"]["marks"]);
    for field in ["value", "range", "ref", "actions"] {
        assert_eq!(inspected[field], slider[field]);
        assert_eq!(mark[field], slider[field]);
    }
    let mut command = json!({
        "id":7,"op":"ui.act","request_id":"change","capture":image["capture"],"mark":mark["mark"],
        "expected_revision":slider["revision"],"action":"set_value","value":86,"observe_after":"ui"
    });
    let result = client.send(command.clone());
    assert_eq!(result["status"], "rendered_offline", "{result}");
    assert_eq!(result["delivered"], true);
    let after = output(&result["observation"]["controls"]);
    assert_eq!(after["value"], 86.0);
    assert_ne!(after["ref"], slider["ref"]);
    assert_eq!(client.audio()["volume_pct"], 86);
    assert_eq!(client.send(command.clone()), result);
    command["request_id"] = json!("stale-mark");
    assert_eq!(client.send(command)["error"]["code"], "stale_frame");
}

#[test]
fn slider_steps_invalidate_only_after_delivery() {
    let mut client = audio_panel(&["inspect", "semantic_act"]);
    let slider = find(&mut client, OUTPUT);
    let command = json!({"id":5,"op":"ui.act","request_id":"same","ref":slider["ref"],"action":"set_value","value":68});
    let same = client.send(command);
    assert_eq!(same["status"], "unchanged");
    assert_eq!(same["delivered"], false);
    for (action, expected) in [("increment", 69), ("decrement", 68)] {
        let current = find(&mut client, OUTPUT);
        let mut command =
            json!({"id":6,"op":"ui.act","request_id":action,"ref":current["ref"],"action":action});
        let result = client.send(command.clone());
        assert_eq!(result["status"], "rendered_offline", "{result}");
        assert_eq!(client.audio()["volume_pct"], expected);
        command["request_id"] = json!(format!("stale-{action}"));
        assert_eq!(client.send(command)["error"]["code"], "stale_target");
    }
}

#[test]
fn slider_rehearsal_and_refusals_preserve_device_and_reference() {
    let mut client = audio_panel(&["inspect", "semantic_act"]);
    let slider = find(&mut client, OUTPUT);
    let original = client.audio();
    let mut command = json!({
        "id":5,"op":"ui.act","request_id":"preview","ref":slider["ref"],
        "action":"set_value","value":22,"dry_run":true,"observe_after":"ui"
    });
    let preview = client.send(command.clone());
    assert_eq!(preview["status"], "rehearsed");
    assert_eq!(preview["delivered"], false);
    assert_eq!(output(&preview["observation"]["controls"])["value"], 68.0);
    command["dry_run"] = json!(false);
    command["expected_revision"] = json!(0);
    command["request_id"] = json!("bad-revision");
    assert_eq!(
        client.send(command.clone())["error"]["code"],
        "stale_target"
    );
    command["expected_revision"] = slider["revision"].clone();
    for value in [json!(-1), json!(151), json!(true), Value::Null] {
        command["request_id"] = json!(format!("bad-{value}"));
        command["value"] = value;
        let result = client.send(command.clone());
        assert_eq!(result["error"]["code"], "invalid_argument", "{result}");
        assert_eq!(result["error"]["details"]["range"], slider["range"]);
    }
    command["request_id"] = json!("bad-step");
    command["action"] = json!("increment");
    command["value"] = json!(1);
    assert_eq!(client.send(command)["error"]["code"], "invalid_argument");
    assert_eq!(client.audio(), original);
    assert_eq!(find(&mut client, OUTPUT), slider);
}

#[test]
fn slider_requires_semantic_grant_even_with_pointer_access() {
    let mut client = audio_panel(&["inspect", "foreground_input"]);
    let slider = find(&mut client, OUTPUT);
    assert!(
        !slider["actions"]
            .as_array()
            .expect("actions")
            .contains(&json!("set_value"))
    );
    let denied = client.send(json!({
        "id":5,"op":"ui.act","request_id":"denied","ref":slider["ref"],"action":"set_value","value":22
    }));
    assert_eq!(denied["error"]["code"], "denied");
    assert_eq!(client.audio()["volume_pct"], 68);
}
