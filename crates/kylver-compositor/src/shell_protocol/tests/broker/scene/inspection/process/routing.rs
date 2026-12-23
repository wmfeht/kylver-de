// SPDX-License-Identifier: MIT

use kylver_protocol::automation::ControlState;
use smithay::{input::pointer::MotionEvent, utils::SERIAL_COUNTER};

use super::*;
use crate::focus::FocusTarget;

fn route_pointer(scene: &mut Scene, target: Option<FocusTarget>, time: u32) {
    let pointer = scene.state.pointer.clone();
    let location = if target.is_some() {
        (24., 40.)
    } else {
        (0., 0.)
    };
    pointer.motion(
        &mut scene.state,
        target.map(|bar| (bar, (12., 34.).into())),
        &MotionEvent {
            location: location.into(),
            serial: SERIAL_COUNTER.next_serial(),
            time,
        },
    );
    pointer.frame(&mut scene.state);
}

fn observe_routing_change(demo: &mut Inspection, seq: u32) {
    demo.scene.poll();
    demo.scene.pump_bar();
    let socket = demo.take_observation();
    let mut focused = button("Focused button");
    focused.states.push(ControlState::Focused);
    let selected = PanelNode {
        node: 2,
        states: vec![ControlState::Selected],
        bounds_logical: [86., 2., 80., 20.],
        ..button("Selected button")
    };
    demo.send_frame(&socket, seq, vec![focused, selected]);
}

fn check_snapshot(
    cli: &mut Cli,
    request: Value,
    surface: &str,
    keyboard: bool,
    pointer: bool,
) -> Value {
    let id = request["id"].as_u64().expect("request id");
    let snapshot = cli.request(request);
    assert_eq!(snapshot["ok"], true, "{snapshot}");
    assert_eq!(snapshot["surface"], surface);
    assert_eq!(snapshot.get("focused_window"), Some(&Value::Null));
    assert_eq!(snapshot.get("blocking_modal"), Some(&Value::Null));
    assert!(!snapshot.to_string().contains("bar:DP-1"));
    let view = cli.request(json!({"id":id+1,"op":"ui.inspect","scope":surface}));
    assert_eq!(view["ok"], true, "{view}");
    assert_eq!(view["frame_id"], snapshot["frame_id"]);
    assert_eq!(view["controls"][0]["states"], json!(["focused"]));
    assert_eq!(view["controls"][1]["states"], json!(["selected"]));
    let focused = view["controls"][0]["ref"].as_str().expect("focus ref");
    let selected = view["controls"][1]["ref"].as_str().expect("selection ref");
    assert_ne!(focused, selected);
    assert_eq!(snapshot["selected_item"], selected);
    if keyboard {
        assert_eq!(
            snapshot["keyboard_owner"],
            json!({"kind":"panel","ref":focused,"surface":surface})
        );
    } else {
        assert_eq!(snapshot.get("keyboard_owner"), Some(&Value::Null));
    }
    if pointer {
        assert_eq!(
            snapshot["pointer_target"],
            json!({"kind":"panel","ref":surface,"surface":surface})
        );
    } else {
        assert_eq!(snapshot.get("pointer_target"), Some(&Value::Null));
    }
    snapshot
}

#[test]
#[ignore = "run mise run test-panel-inspection to build the matching CLI and broker"]
fn panel_process_snapshot_tracks_keyboard_and_pointer_independently_of_selection() {
    with_approved_bar(|cli, demo, first| {
        let surface = first["surface"].as_str().expect("opaque surface");
        let bar = FocusTarget::ShellPanel(demo.scene.panel_mut().surface.clone());
        route_pointer(&mut demo.scene, Some(bar.clone()), 1);
        observe_routing_change(demo, 4);
        let snapshot = json!({"id":3,"op":"desktop.snapshot","scope":surface});
        let hover = check_snapshot(cli, snapshot, surface, false, true);

        let state = &mut demo.scene.state;
        state
            .keyboard
            .clone()
            .set_focus(state, Some(bar), SERIAL_COUNTER.next_serial());
        observe_routing_change(demo, 5);
        let delta =
            json!({"id":5,"op":"desktop.snapshot","scope":surface,"changes_since":hover["cursor"]});
        let both = check_snapshot(cli, delta, surface, true, true);
        assert_ne!(both["frame_id"], hover["frame_id"]);
        assert_ne!(both["selected_item"], hover["selected_item"]);

        route_pointer(&mut demo.scene, None, 2);
        observe_routing_change(demo, 6);
        let delta =
            json!({"id":7,"op":"desktop.snapshot","scope":surface,"changes_since":both["cursor"]});
        let keyboard = check_snapshot(cli, delta, surface, true, false);
        assert_ne!(keyboard["frame_id"], both["frame_id"]);
        demo.stop();
    });
}
