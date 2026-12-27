// SPDX-License-Identifier: MIT

use super::*;

fn check_action_layout(variant: ButtonVariant, width: Option<f32>, flex: Option<f32>) {
    let mut props = NodeProps::default();
    props.style.width = width;
    props.style.flex = flex;
    props.events.key = Some("action".into());
    let glyph = variant == ButtonVariant::Ghost;
    let button = ViewNode::Button {
        props,
        variant,
        label: if glyph { String::new() } else { "Mute".into() },
        icon: glyph.then(|| "󰒭".into()),
        icon_color: None,
        active: false,
        disabled: false,
    };
    let state = TestRuntimeState {
        tree: Some(ViewNode::Row {
            props: NodeProps::default(),
            children: vec![button],
        }),
        ..Default::default()
    };
    let mut rt = CpuPanelRuntime::new("actions", state, render_audio, (300.0, 60.0), 1.0)
        .expect("button runtime");
    rt.step_frame(0.0, Default::default()).expect("layout");
    let rt = rt.runtime();
    let [x, _, w, _] = rt.presented("luau:audio:action").expect("action").0;
    let [tx, _, tw, _] = rt
        .elements()
        .into_iter()
        .find(|el| el.text.is_some())
        .expect("label or glyph")
        .rect;
    let expected = width.or(flex.map(|_| 300.0));
    assert!(expected.map_or(w < 100.0, |value| (w - value).abs() < 0.5));
    assert!((x + w * 0.5 - tx - tw * 0.5).abs() < 0.5, "{variant:?}");
}

#[test]
fn luau_actions_hug_labels_and_center_content_at_explicit_and_flex_widths() {
    for variant in [
        ButtonVariant::Primary,
        ButtonVariant::Danger,
        ButtonVariant::Default,
        ButtonVariant::Ghost,
    ] {
        check_action_layout(variant, None, None);
        check_action_layout(variant, Some(180.0), None);
        check_action_layout(variant, None, Some(1.0));
    }
}
