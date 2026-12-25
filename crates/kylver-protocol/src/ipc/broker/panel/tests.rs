// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;

use super::*;
use crate::automation::{FrameError, read_frame, write_frame};
use crate::ipc::broker::scene::{FRAME_BYTES, VERSION};
use serde_json::{Value, json};

fn sample() -> ObservedPanel {
    let scene = PanelScene {
        scope: InspectPanel {
            version: VERSION,
            grant: NonZeroU64::MIN,
            panel: NonZeroU64::MIN,
        },
        structural_revision: 17,
        shell_generation: 5,
        wl_surface_id: 27,
        output_id: 3,
        output_epoch: 2,
        origin_logical: [-200, 0],
        size_logical: [400, 30],
        scale_120: 150,
        last_frame_seq: Some(8),
        routing: Default::default(),
    };
    let tree = PanelTree {
        wl_surface_id: scene.wl_surface_id,
        frame_seq: 8,
        semantic_revision: 9,
        size_logical: scene.size_logical,
        scale_120: scene.scale_120,
        nodes: vec![PanelNode {
            node: 22,
            depth: 1,
            role: "button".into(),
            name: Some("Bluetooth · Connected\nHeadphones".into()),
            name_status: NameStatus::Ok,
            bounds_logical: [12.25, 3., 20., 16.],
            states: vec![ControlState::Focused],
            actions: vec!["click".into()],
        }],
    };
    ObservedPanel { scene, tree }
}

#[test]
fn panel_observation_round_trips_without_matching_inspect_requests() {
    let panel = sample();
    let request = ObservePanel {
        observe: panel.scene.scope,
    };
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &request, FRAME_BYTES).expect("request");
    assert!(read_frame::<InspectPanel>(&mut bytes.as_slice(), FRAME_BYTES).is_err());
    assert_eq!(
        read_frame(&mut bytes.as_slice(), FRAME_BYTES).expect("request"),
        Some(request)
    );

    bytes.clear();
    panel.tree.validate_tree().expect("safe tree");
    write_frame(&mut bytes, &panel.tree, TREE_BYTES).expect("datagram");
    assert_eq!(
        read_frame(&mut bytes.as_slice(), TREE_BYTES).expect("tree"),
        Some(panel.tree.clone())
    );

    bytes.clear();
    write_frame(&mut bytes, &panel, OBSERVATION_BYTES).expect("observation");
    let decoded: ObservedPanel = read_frame(&mut bytes.as_slice(), OBSERVATION_BYTES)
        .expect("observation")
        .expect("complete frame");
    assert_eq!(decoded, panel);
    decoded.tree.validate(&decoded.scene).expect("matched");
}

#[test]
fn panel_wire_refuses_unknown_fields_at_each_level() {
    let mut bytes = Vec::new();
    let request = json!({"observe": sample().scene.scope, "extra": true});
    write_frame(&mut bytes, &request, FRAME_BYTES).expect("request");
    assert!(read_frame::<ObservePanel>(&mut bytes.as_slice(), FRAME_BYTES).is_err());

    for path in ["", "/scene", "/tree", "/tree/nodes/0"] {
        let mut panel = json!(sample());
        panel.pointer_mut(path).expect("object")["test_key"] = Value::Bool(true);
        bytes.clear();
        write_frame(&mut bytes, &panel, OBSERVATION_BYTES).expect("observation");
        assert!(read_frame::<ObservedPanel>(&mut bytes.as_slice(), OBSERVATION_BYTES).is_err());
    }
}

#[test]
fn panel_wire_never_emits_partial_oversized_trees() {
    let mut panel = sample();
    let mut node = panel.tree.nodes.pop().expect("sample button");
    node.name = Some("a".repeat(MAX_NAME_BYTES));
    panel.tree.nodes = (0..MAX_NODES as u64)
        .map(|id| PanelNode {
            node: id,
            ..node.clone()
        })
        .collect();
    panel.tree.validate_tree().expect("within semantic bounds");
    let mut bytes = Vec::new();
    assert!(matches!(
        write_frame(&mut bytes, &panel.tree, TREE_BYTES),
        Err(FrameError::TooLarge)
    ));
    assert!(matches!(
        write_frame(&mut bytes, &panel, OBSERVATION_BYTES),
        Err(FrameError::TooLarge)
    ));
    assert!(bytes.is_empty());
}

#[test]
fn panel_validation_enforces_redaction_and_finite_bounds_before_transport() {
    let mut panel = sample();
    let tree = &mut panel.tree;
    tree.nodes[0].name_status = NameStatus::Redacted;
    tree.nodes[0].actions.clear();
    assert_eq!(tree.validate_tree(), Err(ErrorCode::InvalidArgument));
    tree.nodes[0].name = None;
    tree.nodes[0].actions.push("focus".into());
    assert_eq!(tree.validate_tree(), Err(ErrorCode::InvalidArgument));
    tree.nodes[0].actions.clear();
    tree.validate_tree().expect("redacted");
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        tree.nodes[0].bounds_logical[1] = bad;
        assert_eq!(tree.validate_tree(), Err(ErrorCode::InvalidArgument));
        assert_eq!(tree.validate(&panel.scene), Err(ErrorCode::InvalidArgument));
    }
}

#[cfg(debug_assertions)]
#[test]
fn launcher_projection_keeps_only_option_geometry_and_selection() {
    let mut panel = sample();
    let mut option = panel.tree.nodes[0].clone();
    option.role = "option".into();
    option.states.push(ControlState::Selected);
    option.node = 23;
    option.depth = 3;
    panel.tree.nodes.push(option.clone());
    option.node = 24;
    option.role = "gridcell".into();
    option.name = None;
    option.name_status = NameStatus::Redacted;
    option.actions.clear();
    panel.tree.nodes.push(option);
    panel.tree.restrict_to_launcher();
    panel.tree.validate(&panel.scene).expect("valid");
    assert_eq!(panel.tree.nodes.len(), 1);
    let row = &panel.tree.nodes[0];
    assert_eq!(row.states, [ControlState::Selected]);
    assert_eq!(row.name_status, NameStatus::Missing);
    assert!(row.actions.is_empty() && row.name.is_none());
    assert_eq!(row.depth, 1);
    let frame = serde_json::to_value(ObservedLauncher { launcher: panel }).expect("frame");
    assert!(serde_json::from_value::<ObservedPanel>(frame).is_err());
}
