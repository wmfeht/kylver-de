// SPDX-License-Identifier: MIT

use super::*;
use rune::rune_a11y::{Action, ActionData, Role};

#[test]
fn semantic_slider_actions_forward_one_change_and_commit() {
    for (action, data, expected) in [
        (Action::Increment, None, 51.0),
        (Action::Decrement, None, 49.0),
        (Action::SetValue, Some(ActionData::NumericValue(76.8)), 77.0),
    ] {
        let state = volume_slider();
        let sink = Arc::clone(&state.sink);
        let mut rt = layout_slider(state, 60.0);
        assert!(
            rt.runtime_mut()
                .accessibility_action("luau:audio:vol-slider-track", action, data)
        );
        rt.runtime_mut().frame(0.016);
        let events = sink.events.lock().expect("events");
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0].1, "change");
        assert_eq!(events[1].1, "commit");
        assert_eq!(events[0].2, events[1].2);
        assert_eq!(events[1].2["phase"], "up");
        assert_eq!(events[1].2["value"], expected);
    }
}

#[test]
fn disabled_slider_has_no_semantic_mutations() {
    let mut state = volume_slider();
    if let Some(ViewNode::Slider { disabled, .. }) = &mut state.tree {
        *disabled = true;
    }
    let rt = layout_slider(state, 60.0);
    let tree = rt.runtime().accessibility_tree();
    let (_, slider) = tree
        .nodes
        .iter()
        .find(|(_, node)| node.role() == Role::Slider)
        .expect("slider");
    assert!(slider.is_disabled());
    for action in [Action::Increment, Action::Decrement, Action::SetValue] {
        assert!(!slider.supports_action(action));
    }
}

#[test]
fn icon_button_name_prefers_explicit_over_visible_over_tooltip() {
    for variant in [
        ButtonVariant::Primary,
        ButtonVariant::Ghost,
        ButtonVariant::Pill,
    ] {
        for (label, named, expected) in [
            ("", None, "Silence"),
            ("\u{e000}\u{fe0f}", None, "Silence"),
            ("\u{f0000}", None, "Silence"),
            ("Mute", None, "Mute"),
            ("Mute", Some("Mute speakers"), "Mute speakers"),
        ] {
            let mut button = mute_button(120.0, 32.0);
            if let ViewNode::Button {
                props,
                label: text,
                variant: kind,
                ..
            } = &mut button
            {
                props.events.tooltip = Some("Silence".to_owned());
                props.events.a11y_label = named.map(str::to_owned);
                *text = label.to_owned();
                *kind = variant;
            }
            let state = TestRuntimeState {
                tree: Some(button),
                ..Default::default()
            };
            let mut rt = rune::Runtime::new(
                state,
                render_audio,
                (180.0, 60.0),
                rune::Env::new(true, 1.0),
            );
            rt.frame(0.016);
            let tree = rt.accessibility_tree();
            let (_, button) = tree
                .nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Button)
                .expect("button");
            assert_eq!(button.label(), Some(expected));
        }
    }
}

#[test]
fn slider_keyboard_uses_step_and_range_limits() {
    use rune::Key;

    let state = volume_slider();
    let sink = Arc::clone(&state.sink);
    let mut rt = layout_slider(state, 60.0);
    rt.set_keyboard_focus(true);
    for key in [Key::Tab, Key::Right, Key::Home, Key::End] {
        rt.key_event(key.clone().into(), true, false);
        rt.key_event(key.into(), false, false);
        rt.step_frame(0.016, Default::default()).expect("key frame");
    }
    let events = sink.events.lock().expect("events");
    let commits: Vec<_> = events
        .iter()
        .filter(|(_, handler, _)| handler == "commit")
        .map(|(_, _, event)| event["value"].as_f64().expect("value"))
        .collect();
    assert_eq!(commits, [51.0, 0.0, 100.0]);
}
