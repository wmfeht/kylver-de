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

pub fn sanitize_runtime_tree<S: 'static>(runtime: &rune::Runtime<S>) -> SanitizedTree {
    let mut sanitized = sanitize_tree(runtime.accessibility_tree(), |id| {
        runtime
            .element_path(rune::NodeId(id.0 >> 16))
            .is_some_and(|(path, _)| runtime.element_is_secure(path))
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
