// SPDX-License-Identifier: MIT

use smithay::wayland::selection::SelectionTarget;

use crate::xwayland::XWaylandSelectionBridge;

#[test]
fn xwayland_selection_bridge_state_machine_covers_copy_focus_x11_clear_and_disconnect() {
    let mut bridge = XWaylandSelectionBridge::new();
    assert!(bridge.pending_readvertisements(false, false).is_empty());

    let clip_mimes = vec![
        "text/plain;charset=utf-8".to_owned(),
        "UTF8_STRING".to_owned(),
    ];
    let prim_mimes = vec!["text/plain".to_owned()];

    // 1. Wayland copy while non-XWayland focused queues both Clipboard and Primary.
    bridge.record_wayland_selection(SelectionTarget::Clipboard, Some(clip_mimes.clone()), false);
    bridge.record_wayland_selection(SelectionTarget::Primary, Some(prim_mimes.clone()), false);
    assert_eq!(
        bridge.tracked_mimes(SelectionTarget::Clipboard),
        Some(clip_mimes.as_slice())
    );
    assert_eq!(
        bridge.tracked_mimes(SelectionTarget::Primary),
        Some(prim_mimes.as_slice())
    );
    assert!(!bridge.is_advertised_while_xwayland_focused(SelectionTarget::Clipboard));
    assert_eq!(
        bridge.pending_readvertisements(false, false),
        vec![
            (SelectionTarget::Clipboard, clip_mimes.clone()),
            (SelectionTarget::Primary, prim_mimes.clone()),
        ]
    );
    check_focus_and_disconnect(&mut bridge, &clip_mimes, &prim_mimes);
    check_x11_ownership(&mut bridge, prim_mimes);
    check_clear(&mut bridge, clip_mimes);
}

fn check_focus_and_disconnect(
    bridge: &mut XWaylandSelectionBridge,
    clip_mimes: &[String],
    prim_mimes: &[String],
) {
    // 2. Marking advertised deduplicates subsequent X11 -> X11 focus changes.
    bridge.mark_advertised_while_xwayland_focused(SelectionTarget::Clipboard);
    assert!(bridge.is_advertised_while_xwayland_focused(SelectionTarget::Clipboard));
    assert_eq!(
        bridge.pending_readvertisements(false, false),
        vec![(SelectionTarget::Primary, prim_mimes.to_vec())]
    );
    bridge.mark_advertised_while_xwayland_focused(SelectionTarget::Primary);
    assert!(bridge.pending_readvertisements(false, false).is_empty());

    // 3. XWayland disconnect resets advertised flags while retaining surviving Wayland MIMEs.
    bridge.on_xwayland_disconnected();
    assert_eq!(
        bridge.pending_readvertisements(false, false),
        vec![
            (SelectionTarget::Clipboard, clip_mimes.to_vec()),
            (SelectionTarget::Primary, prim_mimes.to_vec()),
        ]
    );
}

fn check_x11_ownership(bridge: &mut XWaylandSelectionBridge, prim_mimes: Vec<String>) {
    // 4. X11-owned selection guard prevents ping-pong loop both via explicit flag and via
    //    `record_x11_selection`.
    assert_eq!(
        bridge.pending_readvertisements(true, false),
        vec![(SelectionTarget::Primary, prim_mimes.clone())]
    );
    bridge.record_x11_selection(SelectionTarget::Clipboard);
    assert_eq!(bridge.tracked_mimes(SelectionTarget::Clipboard), None);
    assert_eq!(
        bridge.pending_readvertisements(false, false),
        vec![(SelectionTarget::Primary, prim_mimes)]
    );
}

fn check_clear(bridge: &mut XWaylandSelectionBridge, clip_mimes: Vec<String>) {
    // 5. Clearing selection (`None` or empty `Vec`) never re-advertises.
    bridge.record_wayland_selection(SelectionTarget::Primary, Some(Vec::new()), false);
    assert_eq!(bridge.tracked_mimes(SelectionTarget::Primary), None);
    assert!(bridge.pending_readvertisements(false, false).is_empty());

    bridge.record_wayland_selection(SelectionTarget::Clipboard, Some(clip_mimes), true);
    assert!(bridge.is_advertised_while_xwayland_focused(SelectionTarget::Clipboard));
    assert!(bridge.pending_readvertisements(false, false).is_empty());

    bridge.clear_all();
    assert_eq!(bridge.tracked_mimes(SelectionTarget::Clipboard), None);
    assert_eq!(bridge.tracked_mimes(SelectionTarget::Primary), None);
}
