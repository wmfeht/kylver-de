// SPDX-License-Identifier: MIT

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::SettingsState;
use rune::rune_a11y::{
    A11yTree, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Node, Rect,
    Role, TreeUpdate, linux::Adapter,
};

struct Activate(Arc<AtomicBool>);

impl ActivationHandler for Activate {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.0.store(true, Ordering::Relaxed);
        None
    }
}

struct ReadOnly;

impl ActionHandler for ReadOnly {
    fn do_action(&mut self, _: ActionRequest) {}
}

impl DeactivationHandler for ReadOnly {
    fn deactivate_accessibility(&mut self) {}
}

pub(super) struct Inspection {
    adapter: Adapter,
    pending: Arc<AtomicBool>,
}

impl Inspection {
    pub(super) fn new() -> Option<Self> {
        let address = "unix:path=/run/user/atspi";
        if ["AT_SPI_BUS_ADDRESS", "DBUS_SESSION_BUS_ADDRESS"]
            .iter()
            .any(|name| std::env::var(name).as_deref() != Ok(address))
        {
            return None;
        }
        let pending = Arc::new(AtomicBool::new(false));
        let adapter = Adapter::new(Activate(Arc::clone(&pending)), ReadOnly, ReadOnly);
        Some(Self { adapter, pending })
    }

    pub(super) fn requested(&self) -> bool {
        self.pending.swap(false, Ordering::Relaxed)
    }

    pub(super) fn update(
        &mut self,
        runtime: &rune::Runtime<SettingsState>,
        width: u32,
        height: u32,
    ) {
        let rect = Rect::new(0., 0., f64::from(width), f64::from(height));
        self.adapter.set_root_window_bounds(rect, rect);
        self.adapter
            .update_window_focus_state(runtime.window_focused());
        self.adapter.update_if_active(|| {
            self.pending.store(false, Ordering::Relaxed);
            read_only(runtime.accessibility_tree(), rect)
        });
    }
}

fn read_only(mut tree: TreeUpdate, viewport: Rect) -> TreeUpdate {
    if tree
        .nodes
        .iter()
        .any(|(_, node)| node.role() == Role::PasswordInput)
        && let Some(info) = &tree.tree
    {
        tree.focus = info.root;
        tree.nodes = vec![(info.root, Node::new(Role::PasswordInput))];
        return tree;
    }

    // Measure transformed bounds so scrolling reveals controls without overflowing the inspector.
    let layout = A11yTree::new(tree.clone(), false);
    for (id, node) in &mut tree.nodes {
        if layout
            .node_by_id(*id)
            .and_then(|n| n.bounding_box())
            .is_some_and(|bounds| bounds.intersect(viewport).is_empty())
        {
            node.set_hidden();
        }
        prepare_node(node);
    }
    tree
}

fn prepare_node(node: &mut Node) {
    node.clear_actions();
    node.clear_child_actions();
    node.clear_custom_actions();
    if let Some(name) = node.label().and_then(shortened) {
        node.set_label(name);
    }
    if node.role() == Role::Label
        && let Some(name) = node.value().and_then(shortened)
    {
        node.set_value(name);
    }
}

fn shortened(name: &str) -> Option<String> {
    // The private inspector rejects the entire tree if any name exceeds 256 bytes.
    const LIMIT: usize = 256;
    (name.len() > LIMIT).then(|| {
        let end = name.floor_char_boundary(LIMIT - "…".len());
        format!("{}…", &name[..end])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::rune_a11y::{Action, Affine, NodeId, TreeId, TreeInfo, UpdateKind};

    const VIEWPORT: Rect = Rect::new(0., 0., 100., 100.);

    fn tree_with(child: Node) -> TreeUpdate {
        let mut root = Node::new(Role::Window);
        root.set_bounds(VIEWPORT);
        root.set_children(vec![NodeId(2)]);
        TreeUpdate {
            nodes: vec![(NodeId(1), root), (NodeId(2), child)],
            tree: Some(TreeInfo::new(NodeId(1))),
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
            kind: UpdateKind::Full,
        }
    }

    #[test]
    fn password_fields_replace_the_entire_private_tree() {
        let mut password = Node::new(Role::PasswordInput);
        password.set_value("protected");
        let tree = read_only(tree_with(password), VIEWPORT);
        assert_eq!(tree.focus, NodeId(1));
        assert_eq!(
            tree.nodes,
            vec![(NodeId(1), Node::new(Role::PasswordInput))]
        );
    }

    #[test]
    fn scrolled_controls_keep_their_bounds_but_cannot_be_activated() {
        let mut button = Node::new(Role::Button);
        button.set_bounds(Rect::new(5., 100., 25., 120.));
        button.add_action(Action::Click);
        let hidden = read_only(tree_with(button.clone()), VIEWPORT);
        assert!(hidden.nodes[1].1.is_hidden());
        button.set_transform(Affine::translate((0., -10.)));
        let visible = read_only(tree_with(button.clone()), VIEWPORT);
        let node = &visible.nodes[1].1;
        assert!(!node.is_hidden());
        assert!(!node.supports_action(Action::Click));
        assert_eq!(node.bounds(), button.bounds());
        assert_eq!(node.transform(), button.transform());
    }

    #[test]
    fn long_label_values_and_control_names_fit_the_inspector() {
        let prefix = "a".repeat(252);
        let long = format!("{prefix}→ more");
        let mut label = Node::new(Role::Label);
        label.set_value(long.clone());
        prepare_node(&mut label);
        let mut button = Node::new(Role::Button);
        button.set_label(long);
        prepare_node(&mut button);
        assert_eq!(label.value(), Some(format!("{prefix}…").as_str()));
        assert_eq!(label.value(), button.label());
        assert!(shortened(&"a".repeat(256)).is_none());
    }
}
