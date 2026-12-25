// SPDX-License-Identifier: MIT

use super::*;
use kylver_protocol::automation::ControlState::{Focused, Selected};

#[tokio::test]
async fn snapshot_binds_selection_and_keyboard_focus_independently_under_one_permit() {
    let bytes = observation(|o| {
        o.scene.routing.keyboard_owner = true;
        o.tree.nodes[0].states.push(Selected);
        o.tree.nodes[2].states.push(Focused);
    });
    let (panel, _peer) = observe(&bytes, false).await;
    let mut session = Session::with_panel(3, panel.expect("panel"));
    let surface = session.panel.surface().to_owned();
    let snapshot = json!({"op":"desktop.snapshot","scope":surface});
    let view = session.read(snapshot.clone()).await.expect("snapshot");
    let page = session
        .read(json!({"op":"ui.inspect","scope":surface}))
        .await
        .expect("inspect");
    let found = session
        .read(json!({
            "op":"ui.find","within":{"surface":surface},
            "role":"button","name":page["controls"][0]["name"]
        }))
        .await
        .expect("find");
    assert_eq!(
        view["keyboard_owner"],
        json!({"kind":"panel","surface":surface,"ref":page["controls"][2]["ref"]})
    );
    assert_eq!(view["selected_item"], found["ref"]);
    assert_ne!(view["selected_item"], view["keyboard_owner"]["ref"]);
    for field in ["focused_window", "pointer_target", "blocking_modal"] {
        assert_eq!(view.get(field), Some(&Value::Null));
    }
    for hidden in [
        "controls",
        "test_key",
        "wl_surface_id",
        "node",
        "panel_id",
        "routing",
    ] {
        assert!(view.get(hidden).is_none());
    }
    assert!(!view.to_string().contains("Bluetooth"));
    assert_eq!(session.read(snapshot).await, Err(ErrorCode::Denied));
}

#[tokio::test]
async fn panel_focus_without_keyboard_ownership_does_not_imply_an_input_target() {
    let bytes = observation(|o| {
        o.scene.routing.pointer_target = true;
        o.scene.routing.blocking_modal = true;
        o.tree.nodes[0].states = vec![Focused, Selected];
    });
    let (panel, _peer) = observe(&bytes, false).await;
    let mut session = Session::with_panel(1, panel.expect("panel"));
    let surface = session.panel.surface().to_owned();
    let view = session
        .read(json!({"op":"desktop.snapshot","scope":surface}))
        .await
        .expect("snapshot");
    assert_eq!(view.get("keyboard_owner"), Some(&Value::Null));
    assert!(view["selected_item"].is_string());
    assert_eq!(
        view["pointer_target"],
        json!({"kind":"panel","surface":surface,"ref":surface})
    );
    assert_eq!(
        view["blocking_modal"],
        json!({"ref":surface,"protected":false})
    );
}

#[tokio::test]
async fn ambiguous_or_redacted_controls_never_become_snapshot_targets() {
    for redacted in [true, false] {
        let bytes = observation(|o| {
            o.scene.routing.keyboard_owner = true;
            let node = &mut o.tree.nodes[0];
            node.states = vec![Focused, Selected];
            if redacted {
                node.name = None;
                node.name_status = NameStatus::Redacted;
                node.actions.clear();
            } else {
                o.tree.nodes[1].states = vec![Focused, Selected];
            }
        });
        let (panel, _peer) = observe(&bytes, false).await;
        let mut session = Session::with_panel(1, panel.expect("panel"));
        let surface = session.panel.surface().to_owned();
        let view = session
            .read(json!({"op":"desktop.snapshot","scope":surface}))
            .await
            .expect("snapshot");
        assert_eq!(
            view["keyboard_owner"],
            json!({"kind":"panel","surface":surface,"ref":surface})
        );
        assert_eq!(view.get("selected_item"), Some(&Value::Null));
    }
}
