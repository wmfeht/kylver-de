// SPDX-License-Identifier: MIT

//! Membership changes must not leave live targets behind a moving clip.
use super::*;

const NETWORK: &str = "luau-bar:kylver.tray:tray-item:network";

fn set_pair(shared: &LuauBarExtensions, ids: [&str; 2]) {
    let items = ids.map(|id| json!({"id": id, "icon_name": "wifi"}));
    shared
        .extensions
        .lock()
        .expect("manager")
        .deliver_event("tray.changed", json!({"items": items}));
}

fn change_pair(edge: BarEdge, before: [&str; 2], after: [&str; 2]) {
    let shared = composer();
    set_pair(&shared, before);
    let mut tray = Tray::on_output(&shared, "DP-1", edge, true);
    advance(&mut tray, Phase::Open);
    let keys = |ids: [&str; 2]| ids.map(|id| format!("luau-bar:kylver.tray:tray-item:{id}"));
    let slots = keys(before).map(|key| tray.presented(&key).0);
    let [first, second] = keys(after);
    let check = |t: &Tray| {
        let a = t.presented(&first).0;
        let b = t.presented(&second).0;
        assert!(
            a[t.axis] + a[t.axis + 2] <= b[t.axis],
            "{edge:?}: {first} {a:?}, {second} {b:?}"
        );
        assert_eq!([a, b], slots);
        assert!(t.hits(&first), "wrong hit at {a:?}");
        assert!(t.hits(&second), "wrong hit at {b:?}");
        t.check_power();
    };
    set_pair(&shared, after);
    tray.bar.on_context(&tray.ctx);
    tray.step();
    check(&tray);
    tray.settle_checking(check);
}

#[test]
fn equal_count_replacement_moves_surviving_item_with_its_hit_target() {
    for edge in [BarEdge::Top, BarEdge::Right] {
        change_pair(edge, ["audio", "network"], ["network", "video"]);
    }
}

#[test]
fn reordered_items_keep_distinct_hit_targets_even_with_delimiters_in_ids() {
    for edge in [BarEdge::Top, BarEdge::Right] {
        change_pair(edge, ["audio", "network"], ["network", "audio"]);
        // Joining with ':' gives the same key in both orders.
        change_pair(edge, ["音", "音:音"], ["音:音", "音"]);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Change {
    NetworkOnly,
    Empty,
    Hide,
    Pin,
}

const SHRINK: [Change; 3] = [Change::NetworkOnly, Change::Hide, Change::Pin];

fn change(tray: &mut Tray, shared: &LuauBarExtensions, event: Change) {
    let mut mgr = shared.extensions.lock().expect("manager");
    match event {
        Change::NetworkOnly => {
            mgr.deliver_event(
                "tray.changed",
                json!({"items":[{"id":"network","icon_name":"wifi"}]}),
            );
        }
        Change::Empty => {
            mgr.deliver_event("tray.changed", json!({"items":[]}));
        }
        Change::Hide | Change::Pin => {
            let action = if event == Change::Pin {
                "manage_toggle_pin"
            } else {
                "manage_toggle_hide"
            };
            mgr.dispatch_action("kylver.tray", action, json!({"id":"audio"}))
                .expect("manage");
        }
    }
    drop(mgr);
    tray.bar.on_context(&tray.ctx);
    tray.step();
}

fn check_network(tray: &Tray) {
    tray.check_power();
    let axis = tray.axis;
    let (drawer, _) = tray.presented(DRAWER);
    let (network, _) = tray.presented(NETWORK);
    assert!(network[axis] >= drawer[axis]);
    assert!(network[axis] + network[axis + 2] <= drawer[axis] + drawer[axis + 2]);
    assert!(tray.hits(NETWORK), "network unreachable at {network:?}");
}

fn check_reopening(tray: &Tray) {
    tray.check_power();
    let axis = tray.axis;
    let (drawer, _) = tray.presented(DRAWER);
    let (network, _) = tray.presented(NETWORK);
    let center = network[axis] + network[axis + 2] / 2.0;
    let visible = (drawer[axis]..drawer[axis] + drawer[axis + 2]).contains(&center);
    assert_eq!(
        tray.hits(NETWORK),
        visible,
        "clip {drawer:?}, item {network:?}"
    );
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Opening,
    Open,
    Closing,
    Reopening,
}

fn partial_motion(tray: &mut Tray) {
    for _ in 0..4 {
        tray.step();
    }
    let alpha = tray.drawer().1;
    assert!(alpha > 0.0 && alpha < 1.0);
}

fn advance(tray: &mut Tray, phase: Phase) {
    tray.hover(CHEVRON);
    if phase == Phase::Opening {
        return partial_motion(tray);
    }
    tray.settle();
    if phase == Phase::Open {
        return;
    }
    tray.bar.on_pointer_leave();
    if phase == Phase::Closing {
        return tray.step();
    }
    partial_motion(tray);
    tray.hover(CHEVRON);
    partial_motion(tray);
}

fn shrink(edge: BarEdge, event: Change, phase: Phase) {
    let shared = composer();
    let mut tray = Tray::on_output(&shared, "DP-1", edge, true);
    advance(&mut tray, phase);
    change(&mut tray, &shared, event);
    check_network(&tray);
    tray.settle_checking(check_network);
    assert_eq!(tray.drawer().0, tray.presented(NETWORK).0[tray.axis + 2]);
    if event == Change::Pin {
        assert!(tray.hits(ITEM));
        let axis = tray.axis;
        let (chevron, _) = tray.presented(CHEVRON);
        assert!(tray.presented(ITEM).0[axis] >= chevron[axis] + chevron[axis + 2]);
    }
}

#[test]
fn shrinking_open_drawer_keeps_live_items_clear_of_power() {
    for edge in [BarEdge::Top, BarEdge::Right] {
        for event in SHRINK {
            shrink(edge, event, Phase::Open);
            shrink(edge, event, Phase::Opening);
            shrink(edge, event, Phase::Reopening);
        }
    }
}

fn reverse_after_change(edge: BarEdge, event: Change) {
    let shared = composer();
    let mut tray = Tray::on_output(&shared, "DP-1", edge, true);
    let closed = tray.presented(POWER);
    advance(&mut tray, Phase::Closing);
    change(&mut tray, &shared, event);
    tray.check_sibling();
    assert!(!tray.hits(NETWORK));
    tray.hover(CHEVRON);
    tray.settle_checking(check_reopening);
    check_network(&tray);
    tray.bar.on_pointer_leave();
    tray.settle_checking(Tray::check_sibling);
    if event == Change::Pin {
        assert!(tray.hits(ITEM));
    } else {
        assert_eq!(tray.presented(POWER), closed);
    }
}

#[test]
fn membership_change_during_collapse_allows_safe_reversal() {
    for edge in [BarEdge::Top, BarEdge::Right] {
        for event in SHRINK {
            reverse_after_change(edge, event);
        }
    }
}

fn empty_then_restore(edge: BarEdge, phase: Phase) {
    let shared = composer();
    let mut tray = Tray::on_output(&shared, "DP-1", edge, true);
    let closed = tray.presented(POWER);
    advance(&mut tray, phase);
    change(&mut tray, &shared, Change::Empty);
    tray.check_power();
    tray.settle_checking(Tray::check_power);
    assert_eq!(tray.drawer().0, 0.0);
    assert_eq!(tray.presented(POWER), closed);
    if phase == Phase::Closing {
        tray.hover(CHEVRON);
        tray.step();
    }
    change(&mut tray, &shared, Change::NetworkOnly);
    check_network(&tray);
    tray.settle_checking(check_network);
}

#[test]
fn empty_tray_releases_space_even_mid_collapse() {
    for edge in [BarEdge::Top, BarEdge::Right] {
        for phase in [
            Phase::Opening,
            Phase::Open,
            Phase::Closing,
            Phase::Reopening,
        ] {
            empty_then_restore(edge, phase);
        }
    }
}
