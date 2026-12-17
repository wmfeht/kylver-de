// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn assert_footer_buttons(children: &[ViewNode]) {
    let expected = [
        (
            "power_session_lock",
            "󰌾",
            "Lock",
            "lock",
            ButtonVariant::Default,
        ),
        (
            "power_session_suspend",
            "󰤄",
            "Suspend",
            "suspend",
            ButtonVariant::Default,
        ),
        (
            "power_session_logout",
            "󰍃",
            "Log Out",
            "logout",
            ButtonVariant::Default,
        ),
        (
            "power_session_reboot",
            "󰜉",
            "Reboot",
            "reboot",
            ButtonVariant::Default,
        ),
        (
            "power_session_shutdown",
            "󰐥",
            "Shut Down",
            "shutdown",
            ButtonVariant::Danger,
        ),
    ];

    for (node, (key, glyph, tooltip, action, variant)) in children.iter().zip(expected) {
        match node {
            ViewNode::Button {
                props,
                icon,
                variant: actual_variant,
                disabled,
                ..
            } => {
                assert_eq!(props.events.key.as_deref(), Some(key));
                assert_eq!(icon.as_deref(), Some(glyph));
                assert_eq!(props.events.tooltip.as_deref(), Some(tooltip));
                assert_eq!(*actual_variant, variant);
                assert!(!disabled, "button {key} should be enabled");
                let on_press = props
                    .events
                    .on_press
                    .as_ref()
                    .expect("enabled session button must wire on_press");
                assert_eq!(on_press.handler, "session_action");
                assert_eq!(on_press.payload, Some(json!({ "action": action })));
            }
            other => panic!("expected Button for {key}, got {other:?}"),
        }
    }
}

pub(super) fn assert_gated_buttons(panel: &ViewNode) {
    // Lock, Log Out, and Reboot remain enabled.
    for (key, tooltip) in [
        ("power_session_lock", "Lock"),
        ("power_session_logout", "Log Out"),
        ("power_session_reboot", "Reboot"),
    ] {
        let btn = find_node_by_key(panel, key).expect("enabled button present");
        assert!(
            matches!(
                btn,
                ViewNode::Button { props, disabled: false, .. }
                    if props.events.tooltip.as_deref() == Some(tooltip)
                        && props.events.on_press.is_some()
            ),
            "expected enabled button {key} with tooltip '{tooltip}', got {btn:?}"
        );
    }

    // Suspend and Shut Down are disabled with informative tooltips and no press handler.
    for (key, tooltip) in [
        ("power_session_suspend", "Suspend unavailable"),
        ("power_session_shutdown", "Shut Down unavailable"),
    ] {
        let btn = find_node_by_key(panel, key).expect("disabled button present");
        assert!(
            matches!(
                btn,
                ViewNode::Button {
                    props,
                    variant: ButtonVariant::Default,
                    disabled: true,
                    ..
                } if props.events.tooltip.as_deref() == Some(tooltip)
                    && props.events.on_press.is_none()
            ),
            "expected disabled button {key} with tooltip '{tooltip}', got {btn:?}"
        );
    }
}

pub(super) fn check_blocked_actions(mgr: &mut ExtensionManager, bridge: &PowerMockBridge) {
    // Attempting to dispatch unavailable or invalid session actions must be blocked.
    bridge.clear_records();
    mgr.dispatch_action(
        "kylver.power",
        "session_action",
        json!({ "action": "suspend" }),
    )
    .expect("blocked suspend dispatch must not error");
    mgr.dispatch_action(
        "kylver.power",
        "session_action",
        json!({ "action": "shutdown" }),
    )
    .expect("blocked shutdown dispatch must not error");
    mgr.dispatch_action(
        "kylver.power",
        "session_action",
        json!({ "action": "hibernate" }),
    )
    .expect("invalid session action must be ignored safely");

    {
        let s = bridge.lock_state();
        assert!(
            s.ui_commands.is_empty(),
            "blocked/invalid session_action must not close panel: {:?}",
            s.ui_commands
        );
        assert!(
            s.service_calls.is_empty(),
            "blocked/invalid session_action must not call shell.power.session_action: {:?}",
            s.service_calls
        );
        assert!(
            s.process_calls.is_empty(),
            "no subprocess calls permitted: {:?}",
            s.process_calls
        );
    }
}

pub(super) fn assert_refreshed_buttons(panel: &ViewNode) {
    let suspend_btn =
        find_node_by_key(panel, "power_session_suspend").expect("suspend button present");
    assert!(
        matches!(
            suspend_btn,
            ViewNode::Button { props, disabled: false, .. }
                if props.events.tooltip.as_deref() == Some("Suspend")
                    && props.events.on_press.is_some()
        ),
        "direct render_panel must reflect refreshed can_suspend=true: {suspend_btn:?}"
    );
    let reboot_btn =
        find_node_by_key(panel, "power_session_reboot").expect("reboot button present");
    assert!(
        matches!(
            reboot_btn,
            ViewNode::Button { props, disabled: false, .. }
                if props.events.tooltip.as_deref() == Some("Reboot")
                    && props.events.on_press.is_some()
        ),
        "direct render_panel must reflect refreshed can_reboot=true: {reboot_btn:?}"
    );
    let shutdown_btn =
        find_node_by_key(panel, "power_session_shutdown").expect("shutdown button present");
    assert!(
        matches!(
            shutdown_btn,
            ViewNode::Button { props, disabled: true, .. }
                if props.events.tooltip.as_deref() == Some("Shut Down unavailable")
                    && props.events.on_press.is_none()
        ),
        "direct render_panel must keep can_poweroff=false disabled: {shutdown_btn:?}"
    );
}
