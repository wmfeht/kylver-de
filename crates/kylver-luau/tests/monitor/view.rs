// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn node_props(node: &ViewNode) -> Option<&NodeProps> {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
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
        | ViewNode::Canvas { props, .. } => Some(props),
    }
}

fn walk_nodes<'a>(node: &'a ViewNode, f: &mut impl FnMut(&'a ViewNode)) {
    f(node);
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                walk_nodes(child, f);
            }
        }
        ViewNode::SectionHeader {
            trailing: Some(t), ..
        }
        | ViewNode::PanelHero {
            trailing: Some(t), ..
        } => {
            walk_nodes(t, f);
        }
        _ => {}
    }
}

pub(super) fn collect_texts(node: &ViewNode) -> Vec<String> {
    let mut out = Vec::new();
    walk_nodes(node, &mut |n| match n {
        ViewNode::Text { text, .. } | ViewNode::Marquee { text, .. } => out.push(text.clone()),
        ViewNode::Button { label, .. } => out.push(label.clone()),
        ViewNode::Toggle {
            label, description, ..
        } => {
            out.push(label.clone());
            if let Some(desc) = description {
                out.push(desc.clone());
            }
        }
        ViewNode::SectionHeader { title, .. } => out.push(title.clone()),
        ViewNode::PanelHero {
            title, subtitle, ..
        } => {
            out.push(title.clone());
            if let Some(sub) = subtitle {
                out.push(sub.clone());
            }
        }
        ViewNode::MenuRow { label, .. } => out.push(label.clone()),
        ViewNode::Segmented { options, .. } => {
            for opt in options {
                out.push(opt.label.clone());
            }
        }
        _ => {}
    });
    out
}

pub(super) fn has_key(node: &ViewNode, target_key: &str) -> bool {
    let mut found = false;
    walk_nodes(node, &mut |n| {
        if node_props(n).and_then(|p| p.events.key.as_deref()) == Some(target_key) {
            found = true;
        }
    });
    found
}

#[derive(Debug)]
pub(super) struct SliderSnapshot {
    pub(super) min: f64,
    pub(super) max: f64,
    pub(super) step: Option<f64>,
    pub(super) value: f64,
    pub(super) unit: Option<String>,
    pub(super) ticks: Vec<SliderTick>,
    pub(super) on_commit: Option<ActionRef>,
}

pub(super) fn find_slider(node: &ViewNode, target_key: &str) -> Option<SliderSnapshot> {
    let mut result = None;
    walk_nodes(node, &mut |n| {
        if let ViewNode::Slider {
            props,
            min,
            max,
            step,
            value,
            unit,
            ticks,
            on_commit,
            ..
        } = n
            && props.events.key.as_deref() == Some(target_key)
        {
            result = Some(SliderSnapshot {
                min: *min,
                max: *max,
                step: *step,
                value: *value,
                unit: unit.clone(),
                ticks: ticks.clone(),
                on_commit: on_commit.clone(),
            });
        }
    });
    result
}

#[derive(Debug)]
pub(super) struct ToggleSnapshot {
    pub(super) label: String,
    pub(super) description: Option<String>,
    pub(super) checked: bool,
    pub(super) on_change: Option<ActionRef>,
}

pub(super) fn find_toggle(node: &ViewNode, target_key: &str) -> Option<ToggleSnapshot> {
    let mut result = None;
    walk_nodes(node, &mut |n| {
        if let ViewNode::Toggle {
            props,
            label,
            description,
            checked,
            on_change,
            ..
        } = n
            && props.events.key.as_deref() == Some(target_key)
        {
            result = Some(ToggleSnapshot {
                label: label.clone(),
                description: description.clone(),
                checked: *checked,
                on_change: on_change.clone(),
            });
        }
    });
    result
}

pub(super) fn find_button_on_press(
    node: &ViewNode,
    target_key: &str,
) -> Option<(String, bool, Option<ActionRef>)> {
    let mut result = None;
    walk_nodes(node, &mut |n| {
        if let ViewNode::Button {
            props,
            label,
            active,
            ..
        } = n
            && props.events.key.as_deref() == Some(target_key)
        {
            result = Some((label.clone(), *active, props.events.on_press.clone()));
        }
    });
    result
}
