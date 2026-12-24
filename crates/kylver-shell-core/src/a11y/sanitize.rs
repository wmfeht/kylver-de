// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use rune::rune_a11y::{Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind};

pub struct SanitizedTree {
    pub tree: TreeUpdate,
    pub keys: HashMap<NodeId, String>,
    pub focused: bool,
}

#[must_use]
pub fn blank_tree() -> TreeUpdate {
    TreeUpdate {
        nodes: vec![(NodeId(1), Node::new(Role::Window))],
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    }
}

fn owner(id: NodeId) -> rune::NodeId {
    // Rune reserves the low 16 accessibility ID bits for element-owned subnodes.
    rune::NodeId(id.0 >> 16)
}

fn is_secure_or_unmapped(
    id: NodeId,
    root_id: Option<NodeId>,
    lookup: impl Fn(rune::NodeId) -> Option<bool>,
) -> bool {
    if Some(id) == root_id {
        return false;
    }
    lookup(owner(id)).unwrap_or(true)
}

pub fn sanitize_runtime_tree<S: 'static>(runtime: &rune::Runtime<S>) -> SanitizedTree {
    let tree = runtime.accessibility_tree();
    let root_id = tree.tree.as_ref().map(|info| info.root);
    let mut sanitized = sanitize_tree(tree, |id| {
        is_secure_or_unmapped(id, root_id, |el_id| {
            runtime
                .element_path(el_id)
                .map(|(path, _)| runtime.element_is_secure(path))
        })
    });
    sanitized.focused = runtime.window_focused();
    sanitized
}

struct RedactionSets {
    redacted_roots: HashSet<NodeId>,
    secure_roots: HashSet<NodeId>,
}

pub fn sanitize_tree(mut tree: TreeUpdate, secure: impl Fn(NodeId) -> bool) -> SanitizedTree {
    let children_map: HashMap<NodeId, Vec<NodeId>> = tree
        .nodes
        .iter()
        .map(|(id, node)| (*id, node.children().to_vec()))
        .collect();
    let parents_map = build_parents_map(&children_map);
    let sets = classify_redactions(&tree.nodes, secure);
    let hidden_descendants = collect_redacted_descendants(&sets.redacted_roots, &children_map);
    let root_id = tree.tree.as_ref().map(|info| info.root);
    tree.focus = resolve_focus(tree.focus, &hidden_descendants, &parents_map, root_id);

    let (nodes, keys) = rebuild_nodes(tree.nodes, &sets, &hidden_descendants);
    tree.nodes = nodes;
    SanitizedTree {
        tree,
        keys,
        focused: false,
    }
}

fn classify_redactions(nodes: &[(NodeId, Node)], secure: impl Fn(NodeId) -> bool) -> RedactionSets {
    let mut redacted_roots = HashSet::new();
    let mut secure_roots = HashSet::new();
    for (id, node) in nodes {
        let is_secure = secure(*id);
        if node.role() == Role::PasswordInput || is_secure {
            redacted_roots.insert(*id);
            if is_secure {
                secure_roots.insert(*id);
            }
        }
    }
    RedactionSets {
        redacted_roots,
        secure_roots,
    }
}

fn rebuild_nodes(
    nodes: Vec<(NodeId, Node)>,
    sets: &RedactionSets,
    hidden_descendants: &HashSet<NodeId>,
) -> (Vec<(NodeId, Node)>, HashMap<NodeId, String>) {
    let mut keys = HashMap::new();
    let mut kept = Vec::with_capacity(nodes.len());
    for (id, node) in nodes {
        if hidden_descendants.contains(&id) {
            continue;
        }
        if sets.redacted_roots.contains(&id) {
            let preserve_label =
                node.role() == Role::PasswordInput && !sets.secure_roots.contains(&id);
            kept.push((id, redact_node(&node, preserve_label)));
            continue;
        }
        if let Some(key) = node.author_id() {
            keys.insert(id, key.to_owned());
        }
        kept.push((id, node));
    }
    (kept, keys)
}

fn build_parents_map(children_map: &HashMap<NodeId, Vec<NodeId>>) -> HashMap<NodeId, NodeId> {
    let mut parents = HashMap::new();
    for (&parent, children) in children_map {
        for &child in children {
            parents.insert(child, parent);
        }
    }
    parents
}

fn collect_redacted_descendants(
    redacted_roots: &HashSet<NodeId>,
    children_map: &HashMap<NodeId, Vec<NodeId>>,
) -> HashSet<NodeId> {
    let mut descendants = HashSet::new();
    let mut stack: Vec<NodeId> = redacted_roots
        .iter()
        .filter_map(|id| children_map.get(id))
        .flatten()
        .copied()
        .collect();
    while let Some(id) = stack.pop() {
        if !descendants.insert(id) {
            continue;
        }
        if let Some(children) = children_map.get(&id) {
            stack.extend(children.iter().copied());
        }
    }
    descendants
}

fn resolve_focus(
    mut focus: NodeId,
    hidden: &HashSet<NodeId>,
    parents: &HashMap<NodeId, NodeId>,
    root: Option<NodeId>,
) -> NodeId {
    let mut visited = HashSet::new();
    while hidden.contains(&focus) {
        if !visited.insert(focus) {
            return root.unwrap_or(focus);
        }
        match parents.get(&focus).copied() {
            Some(parent) => focus = parent,
            None => return root.unwrap_or(focus),
        }
    }
    focus
}

fn redact_node(source: &Node, preserve_label: bool) -> Node {
    let mut node = Node::new(source.role());
    if let Some(bounds) = source.bounds() {
        node.set_bounds(bounds);
    }
    if let Some(transform) = source.transform() {
        node.set_transform(*transform);
    }
    if source.is_hidden() {
        node.set_hidden();
    }
    if source.is_disabled() {
        node.set_disabled();
    }
    if preserve_label && let Some(label) = source.label() {
        node.set_label(label);
    }
    node
}

#[cfg(test)]
mod tests {
    use rune::rune_a11y::Action;

    use super::*;

    fn node_with_label(role: Role, label: &str) -> Node {
        let mut node = Node::new(role);
        node.set_label(label);
        node
    }

    fn value_node(role: Role, value: &str) -> Node {
        let mut node = Node::new(role);
        node.set_value(value);
        node
    }

    fn unmapped_tree_fixture() -> TreeUpdate {
        let root_id = NodeId(1);
        let unmapped_id = NodeId(99 << 16);
        let unmapped_child_id = NodeId((99 << 16) | 1);
        let text_id = NodeId(5 << 16);
        let text_run_id = NodeId((5 << 16) | 1);
        let secure_id = NodeId(6 << 16);
        let secure_run_id = NodeId((6 << 16) | 1);

        let mut root = Node::new(Role::Window);
        root.set_children(vec![unmapped_id, NodeId(2), text_id, secure_id]);

        let mut unmapped = node_with_label(Role::Button, "Unknown Element");
        unmapped.set_value("secret-ish");
        unmapped.set_author_id("unknown-btn");
        unmapped.add_action(Action::Click);
        unmapped.set_children(vec![unmapped_child_id]);

        let mut text = node_with_label(Role::Label, "Greeting");
        text.set_author_id("greeting");
        text.set_children(vec![text_run_id]);

        let mut secure = node_with_label(Role::TextInput, "API Key");
        secure.set_value("sk-live");
        secure.set_children(vec![secure_run_id]);

        TreeUpdate {
            nodes: vec![
                (root_id, root),
                (unmapped_id, unmapped),
                (unmapped_child_id, value_node(Role::TextRun, "hidden child")),
                (NodeId(2), node_with_label(Role::Tooltip, "Tooltip text")),
                (text_id, text),
                (text_run_id, value_node(Role::TextRun, "Hello world")),
                (secure_id, secure),
                (secure_run_id, value_node(Role::TextRun, "sk-live")),
            ],
            tree: Some(TreeInfo::new(root_id)),
            tree_id: TreeId::ROOT,
            focus: unmapped_child_id,
            kind: UpdateKind::Full,
        }
    }

    #[test]
    fn unmapped_non_root_nodes_fail_closed_while_non_secure_text_runs_survive() {
        let root_id = NodeId(1);
        let unmapped_id = NodeId(99 << 16);
        let text_id = NodeId(5 << 16);
        let secure_id = NodeId(6 << 16);
        let sanitized = sanitize_tree(unmapped_tree_fixture(), |id| {
            is_secure_or_unmapped(id, Some(root_id), |el_id| match el_id.0 {
                5 => Some(false),
                6 => Some(true),
                _ => None,
            })
        });
        let by_id: HashMap<NodeId, &Node> = sanitized
            .tree
            .nodes
            .iter()
            .map(|(id, n)| (*id, n))
            .collect();

        assert!(by_id.contains_key(&root_id));
        assert_eq!(sanitized.tree.focus, unmapped_id);
        let unknown = by_id[&unmapped_id];
        assert_eq!((unknown.label(), unknown.value()), (None, None));
        assert!(!unknown.supports_action(Action::Click));
        assert!(!by_id.contains_key(&NodeId((99 << 16) | 1)));
        assert!(!sanitized.keys.contains_key(&unmapped_id));
        assert_eq!(by_id[&NodeId(2)].label(), None);

        assert_eq!(by_id[&text_id].label(), Some("Greeting"));
        assert_eq!(by_id[&NodeId((5 << 16) | 1)].value(), Some("Hello world"));
        assert_eq!(
            sanitized.keys.get(&text_id).map(String::as_str),
            Some("greeting")
        );
        assert_eq!(
            (by_id[&secure_id].label(), by_id[&secure_id].value()),
            (None, None)
        );
        assert!(!by_id.contains_key(&NodeId((6 << 16) | 1)));
    }
}
