// SPDX-License-Identifier: MIT

use serde_json::json;

use super::Client;

#[test]
fn bluetooth_action_names_resolve_to_explicit_buttons() {
    let mut client = Client::open(&["inspect", "semantic_act"], false);
    let bar = client.send(json!({
        "id":2, "op":"ui.find", "within":{"surface":"bar"},
        "key":"luau-bar:kylver.bluetooth:bt_bar_btn"
    }));
    let open = client.send(json!({
        "id":3, "op":"ui.act", "request_id":"open", "ref":bar["ref"], "action":"click"
    }));
    assert_eq!(open["ok"], true, "{open}");
    for key in [
        "luau:kylver.bluetooth:bt_paired_disclosure",
        "luau:kylver.bluetooth:bt_available_disclosure",
    ] {
        let disclosure = client.send(json!({
            "id":4, "op":"ui.find", "within":{"surface":"bluetooth"}, "key":key
        }));
        let expanded = client.send(json!({
            "id":4, "op":"ui.act", "request_id":key, "ref":disclosure["ref"], "action":"click"
        }));
        assert_eq!(expanded["ok"], true, "{expanded}");
    }
    for (action, suffix, name) in [
        ("connect", "44", "Connect to Keychron K3"),
        ("disconnect", "33", "Disconnect Sony WH-1000XM5"),
        ("pair", "55", "Pair and connect to JBL Flip 6"),
    ] {
        let button = client.send(json!({
            "id":4, "op":"ui.find", "within":{"surface":"bluetooth"},
            "role":"button", "name":name
        }));
        assert_eq!(
            button["test_key"],
            format!("luau:kylver.bluetooth:bt_{action}:AA:BB:CC:11:22:{suffix}"),
            "{name} resolved to {button}"
        );
    }
}
