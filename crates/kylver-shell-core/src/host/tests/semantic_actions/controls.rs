// SPDX-License-Identifier: MIT

use std::cell::RefCell;
use std::rc::Rc;

use kylver_protocol::automation::command::Desired;
use kylver_protocol::automation::{Capability, ErrorCode, Status};
use kylver_protocol::ipc::broker::panel::PanelTree;
use rune::rune_a11y::{NodeId, Role, Toggled};

use super::super::*;
use crate::host::semantic_actions::{
    ActionAuthority, ControlAction, PanelControlRequest, decide_control_action,
    is_session_power_action,
};
use crate::panel_runtime::{
    ComponentPanelDriver, ControlTarget, CpuPanelRuntime, PanelObservation, VerifiedControl,
};
use crate::surface::{ComponentHost, ShellComponent, SurfaceContext};

const CONTROL_AUTH: ActionAuthority<'static> = ActionAuthority {
    granted: &[Capability::SemanticAct],
    allowed: true,
};

#[derive(Default)]
struct ControlsModel {
    clicks: u32,
    checked: bool,
    selected: bool,
    value: f64,
    disabled_clicks: u32,
    power_clicks: u32,
}

type SharedControls = Rc<RefCell<ControlsModel>>;

fn build_primary_controls(state: &SharedControls) -> [El; 3] {
    let (click_state, check_state, select_state) =
        (Rc::clone(state), Rc::clone(state), Rc::clone(state));
    let (checked, selected) = {
        let model = state.borrow();
        (model.checked, model.selected)
    };
    [
        el().key("apply-btn")
            .role("button")
            .label("Apply")
            .w(80.0)
            .h(28.0)
            .on_press(move |_: &mut SharedControls| click_state.borrow_mut().clicks += 1),
        el().key("mute-switch")
            .role("switch")
            .label("Mute")
            .checked(checked)
            .w(80.0)
            .h(28.0)
            .on_press(move |_: &mut SharedControls| {
                let mut m = check_state.borrow_mut();
                m.checked = !m.checked;
            }),
        el().key("mode-option")
            .role("option")
            .label("Balanced")
            .checked(selected)
            .w(100.0)
            .h(28.0)
            .on_press(move |_: &mut SharedControls| select_state.borrow_mut().selected = true),
    ]
}

fn build_extra_controls(state: &SharedControls) -> [El; 3] {
    let (set_state, step_state, disabled_state) =
        (Rc::clone(state), Rc::clone(state), Rc::clone(state));
    let power_state = Rc::clone(state);
    let value = state.borrow().value;
    [
        el().key("level-slider")
            .role("slider")
            .label("Level")
            .range_value(value, 0.0, 100.0)
            .range_step(5.0)
            .on_step(move |_: &mut SharedControls, delta, _| {
                let mut m = step_state.borrow_mut();
                m.value = (m.value + f64::from(delta) * 5.0).clamp(0.0, 100.0);
            })
            .on_set_value(move |_: &mut SharedControls, next, _| {
                set_state.borrow_mut().value = next.clamp(0.0, 100.0);
            })
            .w(160.0)
            .h(24.0),
        el().key("disabled-btn")
            .role("button")
            .label("Disabled")
            .disabled(true)
            .w(80.0)
            .h(28.0)
            .on_press(move |_: &mut SharedControls| {
                disabled_state.borrow_mut().disabled_clicks += 1;
            }),
        el().key("logout")
            .role("button")
            .label("Log Out")
            .w(80.0)
            .h(28.0)
            .on_press(move |_: &mut SharedControls| power_state.borrow_mut().power_clicks += 1),
    ]
}

fn controls_view(state: &SharedControls, _cx: &mut Cx<SharedControls>) -> El {
    let [apply, mute, option] = build_primary_controls(state);
    let [slider, disabled, power] = build_extra_controls(state);
    el().w(320.0)
        .h(240.0)
        .children([apply, mute, option, slider, disabled, power])
}

fn mount_controls_host(model: SharedControls) -> (TestHost, Records) {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let mut spec = SurfaceSpec::launcher("launcher");
    spec.initially_visible = true;
    let panel = RunePanelComponent::new(spec, model, controls_view).expect("controls panel");
    host.mount_panel(Box::new(panel), None).expect("mount");
    (host, records)
}

fn acknowledge_last_frame(host: &mut TestHost, records: &Records) {
    let frame = records
        .lock()
        .expect("records")
        .commits
        .last()
        .expect("commit")
        .1;
    host.wayland.push_event(WaylandEvent::PanelFrameDone {
        panel_id: "launcher".to_owned(),
        surface_id: None,
        slot_idx: frame.slot_idx,
        frame_seq: frame.frame_seq,
    });
    host.process_wayland_events();
}

fn observe_panel(host: &mut TestHost, records: &Records) -> PanelTree {
    let surface_id = host.panels["launcher"].wayland.surface_key().protocol_id();
    host.panels
        .get_mut("launcher")
        .expect("launcher")
        .driver
        .observe_next_frame(surface_id);
    host.commit_pending_frames();
    let frame = records
        .lock()
        .expect("records")
        .commits
        .last()
        .expect("commit")
        .1;
    acknowledge_last_frame(host, records);
    host.panels["launcher"]
        .driver
        .panel_tree(surface_id, frame.frame_seq)
        .expect("observed panel tree")
        .clone()
}

fn target_for(tree: &PanelTree, label: &str) -> ControlTarget {
    let node = tree
        .nodes
        .iter()
        .find(|n| n.name.as_deref() == Some(label))
        .unwrap_or_else(|| panic!("missing node labeled {label}"));
    ControlTarget {
        wl_surface_id: tree.wl_surface_id,
        frame_seq: tree.frame_seq,
        semantic_revision: tree.semantic_revision,
        node_id: node.node,
    }
}

fn control_request(target: ControlTarget, action: ControlAction) -> PanelControlRequest {
    PanelControlRequest {
        panel_id: "launcher".to_owned(),
        target,
        action,
    }
}

fn dispatch_label(
    host: &mut TestHost,
    records: &Records,
    label: &str,
    action: ControlAction,
) -> Status {
    let tree = observe_panel(host, records);
    let target = target_for(&tree, label);
    let outcome = host
        .dispatch_panel_control_action(CONTROL_AUTH, &control_request(target, action))
        .expect("dispatch ok");
    if outcome.status == Status::Accepted {
        host.commit_pending_frames();
        acknowledge_last_frame(host, records);
    }
    outcome.status
}

#[test]
fn rune_click_reveal_check_and_select_dispatch_without_input_synthesis() {
    let model = Rc::new(RefCell::new(ControlsModel::default()));
    let (mut host, records) = mount_controls_host(Rc::clone(&model));

    assert_eq!(
        dispatch_label(&mut host, &records, "Apply", ControlAction::Click),
        Status::Accepted
    );
    assert_eq!(model.borrow().clicks, 1);
    assert_eq!(
        dispatch_label(&mut host, &records, "Apply", ControlAction::Reveal),
        Status::Accepted
    );
    assert_eq!(
        dispatch_label(
            &mut host,
            &records,
            "Mute",
            ControlAction::SetChecked(false)
        ),
        Status::Unchanged
    );
    assert_eq!(
        dispatch_label(&mut host, &records, "Mute", ControlAction::SetChecked(true)),
        Status::Accepted
    );
    assert!(model.borrow().checked);
    assert_eq!(
        dispatch_label(&mut host, &records, "Mute", ControlAction::SetChecked(true)),
        Status::Unchanged
    );
    assert_eq!(
        dispatch_label(&mut host, &records, "Balanced", ControlAction::Select),
        Status::Accepted
    );
    assert!(model.borrow().selected);
    assert_eq!(
        dispatch_label(&mut host, &records, "Balanced", ControlAction::Select),
        Status::Unchanged
    );

    let recorded = records.lock().expect("records");
    assert_eq!((recorded.quit_session_calls, recorded.lock_calls), (0, 0));
}

#[test]
fn rune_range_actions_update_values_and_stop_at_bounds() {
    let model = Rc::new(RefCell::new(ControlsModel {
        value: 20.0,
        ..ControlsModel::default()
    }));
    let (mut host, records) = mount_controls_host(Rc::clone(&model));

    assert_eq!(
        dispatch_label(&mut host, &records, "Level", ControlAction::SetValue(65.0)),
        Status::Accepted
    );
    assert_eq!(model.borrow().value, 65.0);
    assert_eq!(
        dispatch_label(&mut host, &records, "Level", ControlAction::Increment),
        Status::Accepted
    );
    assert_eq!(model.borrow().value, 70.0);
    assert_eq!(
        dispatch_label(&mut host, &records, "Level", ControlAction::Decrement),
        Status::Accepted
    );
    assert_eq!(model.borrow().value, 65.0);
    assert_eq!(
        dispatch_label(&mut host, &records, "Level", ControlAction::SetValue(100.0)),
        Status::Accepted
    );
    assert_eq!(
        dispatch_label(&mut host, &records, "Level", ControlAction::Increment),
        Status::Unchanged
    );
    assert_eq!(
        dispatch_label(&mut host, &records, "Level", ControlAction::SetValue(0.0)),
        Status::Accepted
    );
    assert_eq!(
        dispatch_label(&mut host, &records, "Level", ControlAction::Decrement),
        Status::Unchanged
    );
}

#[test]
fn rune_control_actions_reject_disabled_and_out_of_range() {
    let model = Rc::new(RefCell::new(ControlsModel {
        value: 50.0,
        ..ControlsModel::default()
    }));
    let (mut host, records) = mount_controls_host(Rc::clone(&model));
    let tree = observe_panel(&mut host, &records);

    let disabled = host
        .dispatch_panel_control_action(
            CONTROL_AUTH,
            &control_request(target_for(&tree, "Disabled"), ControlAction::Click),
        )
        .expect_err("disabled control rejected");
    assert_eq!(disabled.code, ErrorCode::Disabled);
    assert_eq!(model.borrow().disabled_clicks, 0);

    for bad_value in [-1.0, 101.0, f64::NAN, f64::INFINITY] {
        let req = control_request(
            target_for(&tree, "Level"),
            ControlAction::SetValue(bad_value),
        );
        let err = host
            .dispatch_panel_control_action(CONTROL_AUTH, &req)
            .expect_err("out of range");
        assert_eq!(err.code, ErrorCode::InvalidArgument);
    }
    assert_eq!(
        ControlAction::parse("set_value", Some(Desired::Number(f64::NAN)))
            .expect_err("nan")
            .code,
        ErrorCode::InvalidArgument
    );
}

#[test]
fn rune_control_actions_reject_stale_revision_frame_surface_and_node() {
    let model = Rc::new(RefCell::new(ControlsModel::default()));
    let (mut host, records) = mount_controls_host(Rc::clone(&model));
    let tree = observe_panel(&mut host, &records);
    let base = target_for(&tree, "Apply");

    let cases = [
        (
            ControlTarget {
                semantic_revision: base.semantic_revision + 1,
                ..base
            },
            ErrorCode::StaleTarget,
        ),
        (
            ControlTarget {
                frame_seq: base.frame_seq + 1,
                ..base
            },
            ErrorCode::StaleFrame,
        ),
        (
            ControlTarget {
                wl_surface_id: base.wl_surface_id + 1,
                ..base
            },
            ErrorCode::StaleTarget,
        ),
        (
            ControlTarget {
                node_id: 999_999,
                ..base
            },
            ErrorCode::StaleTarget,
        ),
    ];
    for (target, expected) in cases {
        let req = control_request(target, ControlAction::Click);
        assert_eq!(
            host.dispatch_panel_control_action(CONTROL_AUTH, &req)
                .expect_err("stale")
                .code,
            expected
        );
    }
    assert_eq!(model.borrow().clicks, 0);
}

fn sample_verified_control(key: &str, name: &str, role: Role) -> VerifiedControl {
    VerifiedControl {
        key: key.to_owned(),
        name: Some(name.to_owned()),
        role,
        toggled: None,
        selected: None,
        numeric_value: None,
        min_numeric_value: None,
        max_numeric_value: None,
        supports_click: true,
        supports_set_value: false,
        supports_increment: false,
        supports_decrement: false,
    }
}

#[test]
fn rune_control_actions_reject_every_session_power_action() {
    let model = Rc::new(RefCell::new(ControlsModel::default()));
    let (mut host, records) = mount_controls_host(Rc::clone(&model));
    let tree = observe_panel(&mut host, &records);
    let req = control_request(target_for(&tree, "Log Out"), ControlAction::Click);
    assert_eq!(
        host.dispatch_panel_control_action(CONTROL_AUTH, &req)
            .expect_err("power denied")
            .code,
        ErrorCode::Denied
    );
    assert_eq!(model.borrow().power_clicks, 0);

    for name in [
        "quit",
        "logout",
        "logout-btn",
        "log-out",
        "log_out",
        "suspend",
        "hibernate",
        "poweroff",
        "power-off",
        "power_off",
        "power-off-button",
        "reboot",
        "desktop_reboot",
        "lock",
        "lock-screen",
        "lock_screen",
        "lockscreen",
        "QUIT",
        "session.logout",
        "session.shutdown.confirm",
        "power.reboot",
        "desktop.lock",
        "shutdown",
        "shut-down",
        "shut_down",
    ] {
        assert!(is_session_power_action(name), "must match {name}");
        assert_eq!(
            ControlAction::parse(name, None).expect_err("refused").code,
            ErrorCode::Denied
        );
    }
}

#[test]
fn session_power_filter_allows_benign_labels_and_blocks_power_label_on_generic_key() {
    for benign in [
        "Clock",
        "clock",
        "Caps Lock",
        "caps-lock",
        "caps_lock",
        "num-lock",
        "num_lock",
        "scroll-lock",
        "scroll_lock",
        "Unlock",
        "block",
        "padlock",
    ] {
        assert!(!is_session_power_action(benign), "must not match {benign}");
        let control = sample_verified_control(benign, benign, Role::Button);
        assert!(
            decide_control_action(&control, &ControlAction::Click).is_ok(),
            "benign control {benign} must be allowed"
        );
    }

    let disguised_power = sample_verified_control("menu-item-3", "Log Out", Role::Button);
    assert_eq!(
        decide_control_action(&disguised_power, &ControlAction::Click),
        Err(ErrorCode::Denied)
    );

    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let clicks = Rc::new(RefCell::new(0u32));
    let mut spec = SurfaceSpec::launcher("launcher");
    spec.initially_visible = true;
    let panel = RunePanelComponent::new(spec, Rc::clone(&clicks), |state, _| {
        let cb = Rc::clone(state);
        el().w(120.0).h(40.0).child(
            el().key("menu-item-3")
                .role("button")
                .label("Log Out")
                .w(80.0)
                .h(28.0)
                .on_press(move |_: &mut Rc<RefCell<u32>>| *cb.borrow_mut() += 1),
        )
    })
    .expect("disguised panel");
    host.mount_panel(Box::new(panel), None).expect("mount");
    let tree = observe_panel(&mut host, &records);
    let req = control_request(target_for(&tree, "Log Out"), ControlAction::Click);
    assert_eq!(
        host.dispatch_panel_control_action(CONTROL_AUTH, &req)
            .expect_err("label power denied")
            .code,
        ErrorCode::Denied
    );
    assert_eq!(*clicks.borrow(), 0);
}

#[test]
fn set_checked_rejects_unknown_or_mixed_toggle_state() {
    for role in [Role::CheckBox, Role::Switch] {
        for toggled in [None, Some(Toggled::Mixed)] {
            let control = VerifiedControl {
                toggled,
                ..sample_verified_control("setting-toggle", "Setting", role)
            };
            for desired in [true, false] {
                assert_eq!(
                    decide_control_action(&control, &ControlAction::SetChecked(desired)),
                    Err(ErrorCode::Unsupported),
                    "role={role:?} toggled={toggled:?} desired={desired}"
                );
            }
        }
    }
}

#[test]
fn range_actions_fail_closed_on_non_finite_or_inverted_bounds() {
    let base = VerifiedControl {
        numeric_value: Some(50.0),
        min_numeric_value: Some(0.0),
        max_numeric_value: Some(100.0),
        supports_click: false,
        supports_set_value: true,
        supports_increment: true,
        supports_decrement: true,
        ..sample_verified_control("level-slider", "Level", Role::Slider)
    };
    let bad_controls = [
        VerifiedControl {
            numeric_value: Some(f64::NAN),
            ..base.clone()
        },
        VerifiedControl {
            numeric_value: Some(f64::INFINITY),
            ..base.clone()
        },
        VerifiedControl {
            min_numeric_value: Some(f64::NEG_INFINITY),
            ..base.clone()
        },
        VerifiedControl {
            min_numeric_value: Some(f64::NAN),
            ..base.clone()
        },
        VerifiedControl {
            max_numeric_value: Some(f64::INFINITY),
            ..base.clone()
        },
        VerifiedControl {
            max_numeric_value: Some(f64::NAN),
            ..base.clone()
        },
        VerifiedControl {
            min_numeric_value: Some(100.0),
            max_numeric_value: Some(0.0),
            ..base
        },
    ];
    for control in &bad_controls {
        for action in [
            ControlAction::SetValue(50.0),
            ControlAction::Increment,
            ControlAction::Decrement,
        ] {
            assert_eq!(
                decide_control_action(control, &action),
                Err(ErrorCode::InvalidArgument),
                "action={action:?} control={control:?}"
            );
        }
    }
}

struct ProtectedPanel;

impl ShellComponent for ProtectedPanel {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec::bar("protected", BarEdge::Top, 32.0)
    }

    fn is_protected(&self) -> bool {
        true
    }

    fn on_context(&mut self, _: &SurfaceContext) {}

    fn view(&self, _: &SurfaceContext, _: &mut Cx<ComponentHost>) -> El {
        el().key("allow")
            .role("button")
            .label("Allow")
            .w(60.0)
            .h(24.0)
    }
}

#[test]
fn rune_control_actions_reject_hidden_protected_locked_and_revoked_panels() {
    let model = Rc::new(RefCell::new(ControlsModel::default()));
    let (mut host, records) = mount_controls_host(Rc::clone(&model));
    let tree = observe_panel(&mut host, &records);
    let req = control_request(target_for(&tree, "Apply"), ControlAction::Click);
    let revoked = ActionAuthority {
        granted: &[Capability::SemanticAct],
        allowed: false,
    };

    assert_eq!(
        host.dispatch_panel_control_action(revoked, &req)
            .expect_err("revoked")
            .code,
        ErrorCode::Revoked
    );

    host.wayland.push_event(WaylandEvent::LockStateChanged {
        locked: true,
        secure: true,
    });
    host.process_wayland_events();
    assert_eq!(
        host.dispatch_panel_control_action(CONTROL_AUTH, &req)
            .expect_err("locked")
            .code,
        ErrorCode::SessionLocked
    );
    host.wayland.push_event(WaylandEvent::LockStateChanged {
        locked: false,
        secure: false,
    });
    host.process_wayland_events();

    host.set_panel_visibility("launcher", false);
    assert_eq!(
        host.dispatch_panel_control_action(CONTROL_AUTH, &req)
            .expect_err("hidden")
            .code,
        ErrorCode::StaleTarget
    );
    host.set_panel_visibility("launcher", true);

    let ctx = SurfaceContext::new(
        "protected",
        Arc::new(host.hub.snapshot()),
        None,
        (200.0, 40.0),
        1.0,
        true,
    );
    let mut protected_driver =
        ComponentPanelDriver::new(Box::new(ProtectedPanel), ctx, ShellDispatcher::noop())
            .expect("protected driver");
    protected_driver.set_visible(true);
    host.mount_panel(Box::new(protected_driver), None)
        .expect("mount protected");
    assert_eq!(
        host.dispatch_panel_control_action(CONTROL_AUTH, &req)
            .expect_err("protected")
            .code,
        ErrorCode::ProtectedSurface
    );

    assert_eq!(model.borrow().clicks, 0);
    let recorded = records.lock().expect("records");
    assert_eq!((recorded.quit_session_calls, recorded.lock_calls), (0, 0));
}

#[test]
fn rune_control_actions_fail_closed_after_observation_revocation() {
    let model = Rc::new(RefCell::new(ControlsModel::default()));
    let (mut host, records) = mount_controls_host(Rc::clone(&model));
    let tree = observe_panel(&mut host, &records);
    host.panels
        .get_mut("launcher")
        .expect("launcher")
        .driver
        .revoke_observation();
    let req = control_request(target_for(&tree, "Apply"), ControlAction::Click);
    assert_eq!(
        host.dispatch_panel_control_action(CONTROL_AUTH, &req)
            .expect_err("revoked observation")
            .code,
        ErrorCode::StaleFrame
    );
    assert_eq!(model.borrow().clicks, 0);
}

#[test]
fn cpu_panel_runtime_verify_rejects_secure_input_node() {
    let mut runtime = CpuPanelRuntime::new(
        "secret-panel",
        (),
        |_, _| {
            el().w(200.0)
                .h(60.0)
                .child(el().key("pw").role("password").w(160.0).h(28.0))
        },
        (200.0, 60.0),
        1.0,
    )
    .expect("runtime");
    let mut obs = PanelObservation::new();
    obs.request(&mut runtime, 7, true);
    let frame = obs
        .step(
            &mut runtime,
            0.0,
            kylver_protocol::shm_ring::PanelGlassSpec::default(),
        )
        .expect("step")
        .expect("commit");
    let tree = obs.get(&runtime, 7, frame.frame_seq).expect("tree");
    let pw_node = runtime
        .runtime()
        .accessibility_tree()
        .nodes
        .into_iter()
        .find(|(_, node)| node.author_id() == Some("pw"))
        .map(|(id, _)| id)
        .unwrap_or(NodeId(0));
    assert_ne!(pw_node, NodeId(0));

    let target = ControlTarget {
        wl_surface_id: 7,
        frame_seq: frame.frame_seq,
        semantic_revision: tree.semantic_revision,
        node_id: pw_node.0,
    };
    let err = obs
        .verify_and_dispatch(&mut runtime, target, &mut |_| {
            Ok(Some((rune::rune_a11y::Action::Click, None)))
        })
        .expect_err("secure input rejected");
    assert!(matches!(
        err,
        ErrorCode::ProtectedSurface | ErrorCode::StaleTarget
    ));
}
