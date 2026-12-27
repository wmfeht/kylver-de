// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::Client;

#[derive(Clone, Copy)]
enum Surface {
    Bar,
    Audio,
    Notifications,
    Media,
}

impl Surface {
    fn name(self) -> &'static str {
        match self {
            Self::Bar => "bar",
            Self::Audio => "audio",
            Self::Notifications => "notifications",
            Self::Media => "media",
        }
    }

    fn bar_key(self) -> &'static str {
        match self {
            Self::Bar => unreachable!("bar is always open"),
            Self::Audio => "luau-bar:kylver.audio:audio_bar_btn",
            Self::Notifications => "luau-bar:kylver.notifications:notif_bar_btn",
            Self::Media => "luau-bar:kylver.media:media-bar",
        }
    }
}

#[derive(Clone, Copy)]
enum Field {
    Actions,
    States,
}

impl Field {
    fn key(self) -> &'static str {
        match self {
            Self::Actions => "actions",
            Self::States => "states",
        }
    }
}

fn contains(control: &Value, field: Field, expected: &str) -> bool {
    control[field.key()]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item == expected))
}

fn assert_has_action(control: &Value, expected: &str) {
    assert!(
        contains(control, Field::Actions, expected),
        "expected action {expected} in {control}"
    );
}

fn has_state(control: &Value, expected: &str) -> bool {
    contains(control, Field::States, expected)
}

fn open_panel(grants: &[&str], surface: Surface) -> Client {
    let mut client = Client::open(grants, false);
    let bar = find_key(&mut client, Surface::Bar, surface.bar_key());
    let open = client.send(json!({
        "id": 3, "op": "ui.act", "request_id": "open-panel", "ref": bar["ref"], "action": "click"
    }));
    assert_eq!(open["ok"], true, "{open}");
    client
}

fn find_key(client: &mut Client, surface: Surface, key: &str) -> Value {
    let control = client.send(json!({
        "id": 4, "op": "ui.find", "within": {"surface": surface.name()}, "key": key
    }));
    assert_eq!(control["ok"], true, "{control}");
    control
}

fn find_slider(client: &mut Client, name: &str) -> Value {
    let control = client.send(json!({
        "id": 4, "op": "ui.find", "within": {"surface": "audio"}, "role": "slider", "name": name
    }));
    assert_eq!(control["ok"], true, "{control}");
    control
}

fn assert_unchanged(reply: &Value, expected_revision: &Value) {
    assert_eq!(reply["status"], "unchanged", "{reply}");
    assert_eq!(reply["delivered"], false, "{reply}");
    assert_eq!(reply["revision"], *expected_revision, "{reply}");
}

fn assert_metadata_shape(control: &Value) {
    assert!(control["full_bounds_logical"].is_array(), "{control}");
    assert!(control["clipped_bounds_logical"].is_array(), "{control}");
    assert_eq!(control["clipped_bounds_logical"], control["bounds_logical"]);
    assert!(control["clipped"].is_boolean(), "{control}");
    let status = control["name_status"].as_str();
    assert!(
        matches!(status, Some("ok" | "missing" | "icon-only" | "redacted")),
        "{control}"
    );
}

#[test]
fn control_metadata_reports_states_name_status_clipping_focus_and_scroll_parent() {
    let mut client = Client::open(&["inspect", "semantic_act"], false);
    let bar_snapshot = client.send(json!({"id": 2, "op": "desktop.snapshot"}));
    assert_eq!(bar_snapshot["focus_key"], Value::Null, "{bar_snapshot}");
    let bar_btn = find_key(&mut client, Surface::Bar, Surface::Audio.bar_key());
    assert_metadata_shape(&bar_btn);
    assert_eq!(bar_btn["scroll_parent"], Value::Null, "{bar_btn}");
    assert_eq!(bar_btn["focused"], false, "{bar_btn}");
    assert!(bar_btn["states"].is_array(), "{bar_btn}");
    let has_new_action = ["reveal", "set_checked", "select"]
        .iter()
        .any(|action| contains(&bar_btn, Field::Actions, action));
    assert!(!has_new_action, "{bar_btn}");

    let open = client.send(json!({
        "id": 3, "op": "ui.act", "request_id": "open-audio", "ref": bar_btn["ref"], "action": "click"
    }));
    assert_eq!(open["ok"], true, "{open}");
    let audio_snapshot = client.send(json!({"id": 4, "op": "desktop.snapshot"}));
    assert_eq!(audio_snapshot["focus_key"], Value::Null, "{audio_snapshot}");

    let output_slider = find_slider(&mut client, "Output volume (%)");
    let input_slider = find_slider(&mut client, "Input volume (%)");
    let settings = find_key(
        &mut client,
        Surface::Audio,
        "luau:kylver.audio:audio_settings_btn",
    );
    let mute = find_key(
        &mut client,
        Surface::Audio,
        "luau:kylver.audio:audio_hero_mute_btn",
    );
    assert_eq!(settings["name_status"], "ok", "{settings}");
    assert_eq!(mute["name_status"], "ok", "{mute}");
    assert!(
        output_slider["scroll_parent"].is_string(),
        "{output_slider}"
    );
    assert_eq!(
        output_slider["scroll_parent"],
        input_slider["scroll_parent"]
    );
    assert_ne!(output_slider["scroll_parent"], settings["scroll_parent"]);
    assert_has_action(&output_slider, "reveal");
    assert_has_action(&settings, "reveal");
    assert_has_action(&mute, "reveal");
    assert_eq!(output_slider["clipped"], false, "{output_slider}");
}

#[test]
fn semantic_set_checked_and_repeated_desired_state_have_zero_second_effect() {
    let mut client = open_panel(&["inspect", "semantic_act"], Surface::Notifications);
    let dnd = find_key(
        &mut client,
        Surface::Notifications,
        "luau:kylver.notifications:notif_dnd_toggle",
    );
    assert_eq!(dnd["role"], "switch", "{dnd}");
    assert_has_action(&dnd, "set_checked");
    assert!(!contains(&dnd, Field::Actions, "pointer"), "{dnd}");
    let same_false = client.send(json!({
        "id": 5, "op": "ui.act", "request_id": "dnd-same-false",
        "ref": dnd["ref"], "action": "set_checked", "value": false
    }));
    assert_unchanged(&same_false, &dnd["revision"]);

    let enable = client.send(json!({
        "id": 6, "op": "ui.act", "request_id": "dnd-on",
        "ref": dnd["ref"], "action": "set_checked", "value": true
    }));
    assert_eq!(enable["status"], "rendered_offline", "{enable}");
    assert_eq!(enable["delivered"], true, "{enable}");
    let checked = find_key(
        &mut client,
        Surface::Notifications,
        "luau:kylver.notifications:notif_dnd_toggle",
    );
    assert!(has_state(&checked, "checked"), "{checked}");
    assert_ne!(checked["ref"], dnd["ref"]);

    let same_true = client.send(json!({
        "id": 7, "op": "ui.act", "request_id": "dnd-same-true",
        "ref": checked["ref"], "action": "set_checked", "value": true
    }));
    assert_unchanged(&same_true, &checked["revision"]);

    let stale = client.send(json!({
        "id": 8, "op": "ui.act", "request_id": "dnd-stale",
        "ref": dnd["ref"], "action": "set_checked", "value": false
    }));
    assert_eq!(stale["error"]["code"], "stale_target", "{stale}");
    let still_checked = find_key(
        &mut client,
        Surface::Notifications,
        "luau:kylver.notifications:notif_dnd_toggle",
    );
    assert_eq!(still_checked, checked);
}

#[test]
fn semantic_select_updates_radio_and_repeats_unchanged() {
    let mut client = open_panel(&["inspect", "semantic_act"], Surface::Notifications);
    let snapshot = client.send(json!({"id": 4, "op": "desktop.snapshot"}));
    let controls = snapshot["controls"].as_array().expect("controls");
    let unselected = controls
        .iter()
        .find(|c| {
            c["role"] == "radio"
                && contains(c, Field::Actions, "select")
                && !has_state(c, "selected")
                && c["name"] == "Unread"
        })
        .unwrap_or_else(|| panic!("no unselected Unread radio in {controls:?}"));
    let unselected_key = unselected["test_key"].as_str().expect("key").to_owned();

    let selected = client.send(json!({
        "id": 5, "op": "ui.act", "request_id": "select-radio",
        "ref": unselected["ref"], "action": "select"
    }));
    assert_eq!(selected["status"], "rendered_offline", "{selected}");
    assert_eq!(selected["delivered"], true, "{selected}");
    let after = find_key(&mut client, Surface::Notifications, &unselected_key);
    assert!(has_state(&after, "selected"), "{after}");
    assert!(!has_state(&after, "checked"), "{after}");

    let repeat_select = client.send(json!({
        "id": 6, "op": "ui.act", "request_id": "select-repeat",
        "ref": after["ref"], "action": "select"
    }));
    assert_unchanged(&repeat_select, &after["revision"]);
}

#[test]
fn disabled_control_refuses_semantic_and_pointer_without_fallback() {
    let mut media = open_panel(
        &["inspect", "semantic_act", "foreground_input"],
        Surface::Media,
    );
    let firefox = find_key(
        &mut media,
        Surface::Media,
        "luau:kylver.media:media-source:firefox",
    );
    let switch = media.send(json!({
        "id": 5, "op": "input.perform", "request_id": "select-firefox",
        "ref": firefox["ref"], "events": [{"click": true}]
    }));
    assert_eq!(switch["ok"], true, "{switch}");
    let disabled = find_key(
        &mut media,
        Surface::Media,
        "luau:kylver.media:media-btn-next",
    );
    assert_eq!(disabled["disabled"], true, "{disabled}");
    assert!(has_state(&disabled, "disabled"), "{disabled}");
    assert!(
        !contains(&disabled, Field::Actions, "pointer"),
        "{disabled}"
    );
    assert!(disabled["actions"].as_array().is_some_and(Vec::is_empty));
    let refused = media.send(json!({
        "id": 8, "op": "ui.act", "request_id": "try-disabled",
        "ref": disabled["ref"], "action": "click"
    }));
    assert_eq!(refused["error"]["code"], "disabled", "{refused}");
    let pointer_refused = media.send(json!({
        "id": 9, "op": "input.perform", "request_id": "try-disabled-pointer",
        "ref": disabled["ref"], "events": [{"click": true}]
    }));
    assert_eq!(
        pointer_refused["error"]["code"], "disabled",
        "{pointer_refused}"
    );
    let unchanged = find_key(
        &mut media,
        Surface::Media,
        "luau:kylver.media:media-btn-next",
    );
    assert_eq!(unchanged, disabled);
}

#[test]
fn semantic_reveal_and_unsupported_or_invalid_action_refusals() {
    let mut client = open_panel(
        &[
            "inspect",
            "semantic_act",
            "audio.inspect",
            "audio.set_muted",
        ],
        Surface::Audio,
    );
    let slider = find_slider(&mut client, "Output volume (%)");
    let before_audio = client.audio();
    let reveal = client.send(json!({
        "id": 5, "op": "ui.act", "request_id": "reveal-slider",
        "ref": slider["ref"], "action": "reveal"
    }));
    assert_eq!(reveal["status"], "rendered_offline", "{reveal}");
    assert_eq!(reveal["delivered"], true, "{reveal}");

    let fresh_slider = find_slider(&mut client, "Output volume (%)");
    let cases = [
        (
            "checked-on-slider",
            "set_checked",
            json!(true),
            "unsupported",
        ),
        ("select-on-slider", "select", Value::Null, "unsupported"),
        (
            "reveal-with-value",
            "reveal",
            json!(true),
            "invalid_argument",
        ),
        (
            "bad-checked-value",
            "set_checked",
            json!(42),
            "invalid_argument",
        ),
        (
            "out-of-range-slider",
            "set_value",
            json!(999),
            "invalid_argument",
        ),
    ];
    for (req_id, action, value, expected) in cases {
        let mut req = json!({
            "id": 6, "op": "ui.act", "request_id": req_id,
            "ref": fresh_slider["ref"], "action": action
        });
        if !value.is_null() {
            req["value"] = value;
        }
        let reply = client.send(req);
        assert_eq!(reply["error"]["code"], expected, "{req_id}: {reply}");
    }
    assert_eq!(client.audio(), before_audio);
    assert_eq!(find_slider(&mut client, "Output volume (%)"), fresh_slider);
}

#[test]
fn repeated_set_muted_returns_unchanged_without_second_effect() {
    let mut client = Client::open(&["audio.inspect", "audio.set_muted"], false);
    let before_audio = client.audio();
    let mute_first = client.send(json!({
        "id": 7, "op": "ui.act", "request_id": "mute-true-1",
        "ref": before_audio["ref"], "action": "set_muted", "value": true
    }));
    assert_eq!(mute_first["status"], "applied", "{mute_first}");
    let after_audio = client.audio();
    assert_eq!(after_audio["muted"], true);
    let mute_repeat = client.send(json!({
        "id": 8, "op": "ui.act", "request_id": "mute-true-2",
        "ref": after_audio["ref"], "action": "set_muted", "value": true
    }));
    assert_unchanged(&mute_repeat, &after_audio["revision"]);
    assert_eq!(client.audio(), after_audio);
}

#[test]
fn reveal_on_unscrolled_bar_button_is_unsupported_without_pointer_fallback() {
    let mut client = Client::open(&["inspect", "semantic_act"], false);
    let bar_btn = find_key(&mut client, Surface::Bar, Surface::Audio.bar_key());
    let refused = client.send(json!({
        "id": 5, "op": "ui.act", "request_id": "reveal-bar",
        "ref": bar_btn["ref"], "action": "reveal"
    }));
    assert_eq!(refused["error"]["code"], "unsupported", "{refused}");
    let snapshot = client.send(json!({"id": 6, "op": "desktop.snapshot"}));
    assert_eq!(snapshot["surface"], "bar");
    assert_eq!(snapshot["structural_revision"], 1);
}

#[test]
fn screenshot_annotations_include_selectable_radio_roles() {
    let mut client = open_panel(
        &["inspect", "capture", "semantic_act"],
        Surface::Notifications,
    );
    let shot = client.send(json!({
        "id": 5, "op": "ui.screenshot",
        "annotate": {"mode": "interactive", "role": "radio"}
    }));
    assert_eq!(shot["ok"], true, "{shot}");
    let marks = shot["control_map"]["marks"].as_array().expect("marks");
    assert!(!marks.is_empty(), "{shot}");
    assert!(marks.iter().all(|m| m["role"] == "radio"), "{marks:?}");
}
