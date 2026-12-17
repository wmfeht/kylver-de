// SPDX-License-Identifier: MIT

use kylver_luau::ViewNode;

fn find_node<'a>(
    node: &'a ViewNode,
    predicate: &dyn Fn(&ViewNode) -> bool,
) -> Option<&'a ViewNode> {
    if predicate(node) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                if let Some(found) = find_node(child, predicate) {
                    return Some(found);
                }
            }
        }
        ViewNode::PanelHero { trailing, .. } | ViewNode::SectionHeader { trailing, .. } => {
            if let Some(t) = trailing
                && let Some(found) = find_node(t, predicate)
            {
                return Some(found);
            }
        }
        _ => {}
    }
    None
}

pub(super) fn find_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    find_node(node, &|n| node_key(n) == Some(target_key))
}

fn node_key(node: &ViewNode) -> Option<&str> {
    let props = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props,
    };
    props.events.key.as_deref()
}

pub(super) fn collect_texts<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.as_str()),
        ViewNode::Marquee { text, .. } => out.push(text.as_str()),
        ViewNode::Button { label, .. } => {
            if !label.is_empty() {
                out.push(label.as_str());
            }
        }
        ViewNode::SectionHeader { title, .. } => out.push(title.as_str()),
        ViewNode::MenuRow {
            label,
            subtitle,
            trailing_text,
            ..
        } => {
            out.push(label.as_str());
            if let Some(sub) = subtitle {
                out.push(sub.as_str());
            }
            if let Some(tr) = trailing_text {
                out.push(tr.as_str());
            }
        }
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_texts(child, out);
            }
        }
        _ => {}
    }
}
