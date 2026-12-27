// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use kylver_protocol::automation::{ControlState, NameStatus};
use kylver_protocol::ipc::broker::panel::{MAX_DEPTH, MAX_NAME_BYTES, MAX_NODES};
use kylver_services::ServiceHub;
use rune::rune_a11y::{Action, Affine, Node, NodeId, Rect, Role, TreeInfo, TreeUpdate};
use rune::{Cx, El, el};

use super::projection::{project, stable_states_match};
use crate::{
    BarEdge, ComponentHost, ComponentPanelDriver, PanelDriver, RunePanelComponent, ShellComponent,
    ShellDispatcher, SurfaceContext, SurfaceSpec,
};

fn button(label: &str) -> El {
    el().w(112.)
        .h(24.)
        .key("developer-key")
        .label(label)
        .role("button")
}

fn step(panel: &mut dyn PanelDriver) -> u32 {
    let frame = panel
        .step_frame(0., &ShellDispatcher::noop())
        .expect("step panel")
        .expect("committed frame");
    panel.on_frame_done(frame.slot_idx, frame.frame_seq);
    frame.frame_seq
}

#[test]
fn observed_frame_is_immutable_and_scoped_to_surface_and_commit() {
    let mut panel = RunePanelComponent::new(
        SurfaceSpec::bar("test", BarEdge::Top, 32.),
        "Play",
        |s, _| button(s),
    )
    .expect("create panel");
    panel.set_viewport((400., 32.), 1.25);
    let initial = step(&mut panel);
    assert!(panel.panel_tree(7, initial).is_none());
    panel.observe_next_frame(7);
    assert!(panel.needs_frame());
    let first = step(&mut panel);
    assert!(panel.panel_tree(8, first).is_none());
    assert!(panel.panel_tree(7, initial).is_none());
    let tree = panel.panel_tree(7, first).expect("first frame");
    assert_eq!(tree.size_logical, [400, 32]);
    assert_eq!(tree.scale_120, 150);
    assert_eq!(tree.nodes[0].name.as_deref(), Some("Play"));
    assert_eq!(tree.nodes[0].role, "button");
    assert!(!format!("{tree:?}").contains("developer-key"));
    let revision = tree.semantic_revision;

    panel.observe_next_frame(7);
    let same = step(&mut panel);
    assert_eq!(
        panel
            .panel_tree(7, same)
            .expect("stable frame")
            .semantic_revision,
        revision
    );
    panel.cpu_runtime_mut().update_state(|s, _| {
        *s = "Pause";
        true
    });
    assert_eq!(
        panel.panel_tree(7, same).expect("immutable frame").nodes[0]
            .name
            .as_deref(),
        Some("Play")
    );
    panel.observe_next_frame(7);
    let changed = step(&mut panel);
    let tree = panel.panel_tree(7, changed).expect("changed frame");
    assert!(tree.semantic_revision > revision);
    assert_eq!(tree.nodes[0].name.as_deref(), Some("Pause"));
    panel.cpu_runtime_mut().force_full_atlas_resync();
    let next = step(&mut panel);
    assert!(panel.panel_tree(7, changed).is_none());
    assert!(panel.panel_tree(7, next).is_none());
}

struct Bar(Rc<Cell<bool>>);

impl ShellComponent for Bar {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec::bar("test", BarEdge::Top, 32.)
    }

    fn is_protected(&self) -> bool {
        self.0.get()
    }

    fn view(&self, _: &SurfaceContext, _: &mut Cx<ComponentHost>) -> El {
        button("Play")
    }
}

#[test]
fn protection_and_visibility_gate_capture_and_retrieval() {
    let protected = Rc::new(Cell::new(false));
    let ctx = SurfaceContext::new(
        "test",
        Arc::new(ServiceHub::offline().snapshot()),
        None,
        (400., 32.),
        1.,
        true,
    );
    let mut panel = ComponentPanelDriver::new(
        Box::new(Bar(protected.clone())),
        ctx,
        ShellDispatcher::noop(),
    )
    .expect("create component");
    panel.observe_next_frame(7);
    protected.set(true);
    let protected_seq = step(&mut panel);
    protected.set(false);
    assert!(panel.panel_tree(7, protected_seq).is_none());
    panel.observe_next_frame(7);
    let seq = step(&mut panel);
    assert!(panel.panel_tree(7, seq).is_some());
    protected.set(true);
    assert!(panel.panel_tree(7, seq).is_none());
    protected.set(false);
    assert!(panel.panel_tree(7, seq).is_none());
    panel.observe_next_frame(7);
    let seq = step(&mut panel);
    assert!(panel.panel_tree(7, seq).is_some());
    panel.set_visible(false);
    panel.set_visible(true);
    assert!(panel.panel_tree(7, seq).is_none());
}

fn chain(roles: &[Role]) -> TreeUpdate {
    let mut nodes = Vec::new();
    for (i, role) in roles.iter().copied().enumerate() {
        let mut node = Node::new(role);
        node.set_bounds(Rect::new(0., 0., 100., 20.));
        if i + 1 < roles.len() {
            node.set_children(vec![NodeId(i as u64 + 2)]);
        }
        nodes.push((NodeId(i as u64 + 1), node));
    }
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: Default::default(),
        focus: NodeId(1),
        kind: Default::default(),
    }
}

#[test]
fn input_labels_descendants_and_derived_ancestor_names_are_redacted() {
    for role in [Role::PasswordInput, Role::TextInput, Role::EditableComboBox] {
        let mut tree = chain(&[Role::Window, Role::Group, role, Role::Button]);
        for (_, node) in &mut tree.nodes {
            node.set_label("private");
            node.set_value("secret");
            node.add_action(Action::Click);
        }
        let nodes = project(tree, [100, 20], |_| false).expect("project inputs");
        assert_eq!(nodes.len(), 2);
        assert!(nodes.iter().all(|node| node.name.is_none()
            && node.name_status == NameStatus::Redacted
            && node.actions.is_empty()));
    }
}

#[test]
fn nested_transforms_clip_to_parent_in_logical_points() {
    let mut tree = chain(&[Role::Window, Role::Group, Role::Button]);
    tree.nodes[0].1.set_transform(Affine::scale(1.25));
    tree.nodes[1].1.set_transform(Affine::translate((15., 0.)));
    tree.nodes[1].1.set_clips_children();
    tree.nodes[2].1.set_transform(Affine::translate((-5., 0.)));
    let nodes = project(tree, [200, 20], |_| false).expect("project transforms");
    assert_eq!(nodes[1].bounds_logical, [15., 0., 95., 20.]);
}

#[test]
fn reject_oversize_or_incomplete_tree_instead_of_skipping_matches() {
    let mut tree = chain(&[Role::Window, Role::Button]);
    tree.nodes[1].1.set_label("x".repeat(MAX_NAME_BYTES + 1));
    assert!(project(tree.clone(), [100, 20], |_| false).is_none());
    tree.nodes.pop();
    assert!(project(tree, [100, 20], |_| false).is_none());
    for count in [usize::from(MAX_DEPTH) + 2, MAX_NODES + 1] {
        assert!(project(chain(&vec![Role::Group; count]), [100, 20], |_| false).is_none());
    }
}

#[test]
fn panel_observation_redacts_secure_non_input_and_subtree() {
    let mut panel =
        RunePanelComponent::new(SurfaceSpec::bar("test", BarEdge::Top, 32.), (), |_, _| {
            rune::row()
                .child(button("private").secure().on_press(|_: &mut ()| {}))
                .child(
                    el().size(112., 24.)
                        .secure()
                        .child(el().size(110., 22.).role("button").label("nested")),
                )
                .child(el().size(112., 24.).role("button").label("public"))
        })
        .expect("create panel");
    panel.set_viewport((400., 32.), 1.);
    panel.observe_next_frame(7);
    let seq = step(&mut panel);
    let tree = panel.panel_tree(7, seq).expect("observed frame");
    assert_eq!(
        tree.nodes
            .iter()
            .filter_map(|n| n.name.as_deref())
            .collect::<Vec<_>>(),
        ["public"]
    );
    assert!(tree.nodes.iter().any(|node| node.role == "button"
        && node.name_status == NameStatus::Redacted
        && node.actions.is_empty()));
}

#[test]
fn panel_observation_redacts_keyed_text_and_search_wrappers() {
    let mut panel =
        RunePanelComponent::new(SurfaceSpec::bar("test", BarEdge::Top, 32.), (), |_, _| {
            let input = |role| {
                el().size(108., 24.)
                    .key(role)
                    .role(role)
                    .label("sensitive-label")
                    .child(button("sensitive-child"))
            };
            rune::row()
                .child(input("textbox"))
                .child(input("searchbox"))
                .child(input("password"))
                .child(input("passwordbox"))
                .child(button("public"))
        })
        .expect("create panel");
    panel.set_viewport((600., 32.), 1.);
    panel.observe_next_frame(7);
    let seq = step(&mut panel);
    let tree = panel.panel_tree(7, seq).expect("observed frame");
    for (role, expected_count) in [("textinput", 1), ("searchinput", 1), ("passwordinput", 2)] {
        let count = tree
            .nodes
            .iter()
            .filter(|node| {
                node.role == role
                    && node.name_status == NameStatus::Redacted
                    && node.name.is_none()
                    && node.actions.is_empty()
            })
            .count();
        assert_eq!(count, expected_count, "role={role}");
    }
    assert_eq!(
        tree.nodes
            .iter()
            .filter_map(|node| node.name.as_deref())
            .collect::<Vec<_>>(),
        ["public"]
    );
}

#[test]
fn stable_states_match_rejects_state_transitions() {
    for state in [
        ControlState::Disabled,
        ControlState::Checked,
        ControlState::Selected,
        ControlState::Expanded,
    ] {
        assert!(stable_states_match(&[], &[]));
        assert!(stable_states_match(&[state], &[state]));
        assert!(!stable_states_match(&[], &[state]), "added {state:?}");
        assert!(!stable_states_match(&[state], &[]), "removed {state:?}");
    }
}

#[test]
fn verify_rejects_root_input_role_at_depth_zero() {
    let runtime = crate::panel_runtime::CpuPanelRuntime::new(
        "root-input",
        (),
        |_, _| el().w(160.0).h(28.0),
        (160.0, 28.0),
        1.0,
    )
    .expect("runtime");
    let root = NodeId(1);
    let child = NodeId(2);
    let mut root_node = Node::new(Role::TextInput);
    root_node.set_children(vec![child]);
    let nodes = [(root, root_node), (child, Node::new(Role::Button))]
        .into_iter()
        .collect();
    let search = super::TargetSearch {
        rune: runtime.runtime(),
        nodes: &nodes,
        target: child,
    };
    let result = search.visit(super::VisitState {
        node: root,
        depth: 0,
        hidden: false,
        sensitive: false,
    });
    assert_eq!(
        result,
        Some(Err(
            kylver_protocol::automation::ErrorCode::ProtectedSurface
        ))
    );
}
