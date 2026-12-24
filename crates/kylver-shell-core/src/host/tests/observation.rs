// SPDX-License-Identifier: MIT

use std::io::ErrorKind;
use std::os::unix::net::UnixDatagram;

use kylver_protocol::automation::read_frame;
use kylver_protocol::ipc::broker::{
    panel::{PanelTree, TREE_BYTES},
    scene::HANDSHAKE,
};

use super::*;

type Host = HostRuntime<MockHostTransport>;

fn mounted() -> (Host, Arc<Mutex<MockRecords>>) {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    let mut spec = SurfaceSpec::launcher("launcher");
    spec.initially_visible = true;
    let panel = RunePanelComponent::new(spec, (), |_, _| {
        rune::row()
            .child(el().size(80., 32.).role("button").label("public"))
            .child(el().size(80., 32.).role("button").label("private").secure())
    })
    .expect("panel");
    host.mount_panel(Box::new(panel), None).expect("mount");
    (host, records)
}

fn only_panel(host: &Host) -> &MountedPanel {
    assert_eq!(host.panels.len(), 1);
    host.panels.values().next().expect("panel")
}

fn request(host: &mut Host) -> UnixDatagram {
    let (rx, tx) = UnixDatagram::pair().expect("pair");
    rx.set_nonblocking(true).expect("nonblocking");
    let key = only_panel(host).wayland.surface_key();
    host.request_observation(key, tx.into(), Instant::now() + HANDSHAKE);
    rx
}

fn acknowledge(host: &mut Host, frame: FrameCommitMeta) {
    host.wayland.push_event(WaylandEvent::PanelFrameDone {
        panel_id: only_panel(host).panel_id.clone(),
        slot_idx: frame.slot_idx,
        frame_seq: frame.frame_seq,
    });
    host.process_wayland_events();
}

fn empty(rx: &UnixDatagram) {
    assert_eq!(
        rx.recv(&mut [0]).expect_err("no reply").kind(),
        ErrorKind::WouldBlock
    );
}

#[test]
fn panel_observation_delivers_only_the_fresh_acknowledged_tree() {
    let (mut host, records) = mounted();
    host.commit_pending_frames();
    let first = records.lock().expect("records").commits[0].1;
    host.launcher_panel_id = "other".into();
    let busy = request(&mut host);
    acknowledge(&mut host, first);
    empty(&busy);
    let rx = request(&mut host);
    let duplicate = request(&mut host);
    host.commit_pending_frames();
    let frame = records.lock().expect("records").commits[1].1;
    assert_ne!(first.frame_seq, frame.frame_seq);
    acknowledge(&mut host, first);
    empty(&rx);
    acknowledge(&mut host, frame);
    empty(&duplicate);
    let mut buf = vec![0; TREE_BYTES + 1];
    let len = rx.recv(&mut buf).expect("reply");
    let mut bytes = &buf[..len];
    let tree: PanelTree = read_frame(&mut bytes, TREE_BYTES)
        .expect("valid")
        .expect("tree");
    assert!(bytes.is_empty());
    assert_eq!(tree.wl_surface_id, 1);
    assert_eq!(tree.frame_seq, frame.frame_seq);
    let json = std::str::from_utf8(&buf[..len]).expect("json");
    assert!(json.contains("public"));
    assert!(!json.contains("private"));
    acknowledge(&mut host, frame);
    empty(&rx);
}

#[test]
fn panel_observation_drops_hidden_protected_locked_expired_and_wrong_slot_replies() {
    let (mut host, records) = mounted();
    let rx = request(&mut host);
    host.commit_pending_frames();
    let frame = records.lock().expect("records").commits[0].1;
    host.set_panel_visibility("launcher", false);
    acknowledge(&mut host, frame);
    empty(&rx);
    let hidden = request(&mut host);
    assert!(host.observation.is_none());
    host.set_panel_visibility("launcher", true);
    empty(&hidden);

    for reason in ["protection", "lock", "expiry", "slot"] {
        let rx = request(&mut host);
        host.commit_pending_frames();
        assert!(host.observation.is_some());
        let mut frame = records
            .lock()
            .expect("records")
            .commits
            .last()
            .expect("frame")
            .1;
        assert!(
            only_panel(&host)
                .driver
                .panel_tree(1, frame.frame_seq)
                .is_some(),
            "{reason}"
        );
        match reason {
            "protection" => host.panels.get_mut("launcher").expect("panel").protected = true,
            "lock" => {
                for locked in [true, false] {
                    host.wayland.push_event(WaylandEvent::LockStateChanged {
                        locked,
                        secure: locked,
                    });
                }
            }
            "expiry" => host.tick_timers_at(Instant::now() + HANDSHAKE),
            _ => frame.slot_idx += 1,
        }
        acknowledge(&mut host, frame);
        empty(&rx);
        assert!(host.observation.is_none());
        host.panels.get_mut("launcher").expect("panel").protected = false;
        assert!(
            only_panel(&host)
                .driver
                .panel_tree(1, frame.frame_seq)
                .is_none(),
            "{reason}"
        );
    }
}

#[cfg(debug_assertions)]
fn read_tree(rx: &UnixDatagram) -> PanelTree {
    let mut buf = vec![0; TREE_BYTES + 1];
    let len = rx.recv(&mut buf).expect("fresh tree");
    read_frame(&mut &buf[..len], TREE_BYTES)
        .expect("valid")
        .expect("tree")
}

#[cfg(debug_assertions)]
fn busy_bar() -> (Host, Arc<Mutex<MockRecords>>, FrameCommitMeta) {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        1, "DP-1", 800.0, 600.0, 1.0, 60_000,
    )));
    host.commit_pending_frames();
    let first = records.lock().expect("records").commits[0].1;
    (host, records, first)
}

#[cfg(debug_assertions)]
#[test]
fn panel_observation_waits_for_busy_bar_then_observes_a_fresh_acknowledged_frame() {
    let (host, records, first) = busy_bar();
    check_busy_panel(host, &records, first);
}

#[cfg(debug_assertions)]
#[test]
fn panel_observation_waits_for_busy_launcher_then_observes_a_fresh_acknowledged_frame() {
    let (mut host, records) = mounted();
    host.commit_pending_frames();
    let first = records.lock().expect("records").commits[0].1;
    check_busy_panel(host, &records, first);
}

#[cfg(debug_assertions)]
fn check_busy_panel(mut host: Host, records: &Mutex<MockRecords>, first: FrameCommitMeta) {
    let rx = request(&mut host);
    let deadline = host.observation.as_ref().expect("deferred").deadline;
    let duplicate = request(&mut host);
    host.commit_pending_frames();
    assert_eq!(records.lock().expect("records").commits.len(), 1);
    let mut stale = first;
    stale.frame_seq = first.frame_seq.wrapping_sub(1);
    acknowledge(&mut host, stale);
    host.commit_pending_frames();
    assert_eq!(records.lock().expect("records").commits.len(), 1);
    acknowledge(&mut host, first);
    empty(&rx);
    assert_eq!(
        host.observation.as_ref().expect("requested").deadline,
        deadline
    );
    host.commit_pending_frames();
    let fresh = records.lock().expect("records").commits[1].1;
    assert_ne!(first.frame_seq, fresh.frame_seq);
    empty(&rx);
    acknowledge(&mut host, fresh);
    empty(&duplicate);
    let tree = read_tree(&rx);
    assert_eq!(tree.frame_seq, fresh.frame_seq);
    assert!(host.observation.is_none());
}

#[cfg(debug_assertions)]
#[test]
fn panel_observation_discards_deferred_bar_after_revocation_or_invalid_ack() {
    for reason in ["lock", "hidden", "protected", "expired", "slot", "reset"] {
        let (mut host, _, mut first) = busy_bar();
        let rx = request(&mut host);
        assert!(host.observation.is_some());
        match reason {
            "lock" => {
                for locked in [true, false] {
                    host.wayland.push_event(WaylandEvent::LockStateChanged {
                        locked,
                        secure: locked,
                    });
                }
            }
            "hidden" => host.set_panel_visibility("bar:DP-1", false),
            "protected" => host.panels.get_mut("bar:DP-1").expect("bar").protected = true,
            "expired" => host.tick_timers_at(Instant::now() + HANDSHAKE),
            "slot" => first.slot_idx += 1,
            _ => host.wayland.push_event(WaylandEvent::GpuReset),
        }
        acknowledge(&mut host, first);
        assert!(host.observation.is_none(), "{reason}");
        empty(&rx);
    }
}

#[cfg(debug_assertions)]
#[test]
fn panel_observation_releases_deferred_request_when_bar_is_unmounted() {
    for unplug in [false, true] {
        let (mut host, records, _) = busy_bar();
        let old = request(&mut host);
        assert!(host.observation.is_some());
        host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
            2, "DP-2", 800.0, 600.0, 1.0, 60_000,
        )));
        if unplug {
            host.handle_output_change(OutputChangeEvent::Removed {
                global_name: 1,
                connector_name: "DP-1".into(),
            });
        } else {
            let bar = &mut Arc::make_mut(&mut host.latest_snapshot).config.bar;
            bar.display_mode = BarDisplayMode::Output;
            bar.display_output = Some("DP-2".into());
            host.reconcile_bar_outputs();
        }
        assert!(!host.panels.contains_key("bar:DP-1"));
        assert!(host.observation.is_none(), "unplug={unplug}");

        let rx = request(&mut host);
        host.commit_pending_frames();
        let fresh = records.lock().expect("records").commits[1].1;
        acknowledge(&mut host, fresh);
        let tree = read_tree(&rx);
        assert_eq!(tree.wl_surface_id, 2);
        assert_eq!(tree.frame_seq, fresh.frame_seq);
        empty(&old);
    }
}

fn live_bar_host() -> (Host, Arc<Mutex<MockRecords>>) {
    let (mut host, records) = new_test_host(DisplayCutouts::empty());
    host.bar_factory = Some(Box::new(|out, _disp| {
        let spec = SurfaceSpec::bar(format!("bar:{}", out.connector_name), BarEdge::Top, 32.0);
        let panel = RunePanelComponent::new(spec, (), |_, _| {
            rune::row()
                .child(el().size(80., 24.).role("button").label("volume-public"))
                .child(
                    el().size(80., 24.)
                        .role("button")
                        .label("wifi-secret-btn")
                        .secure(),
                )
                .child(
                    el().size(80., 24.)
                        .key("bar-pw")
                        .role("passwordbox")
                        .label("passphrase-secret"),
                )
        })
        .expect("bar panel");
        Ok(Box::new(panel))
    }));
    host.handle_output_change(OutputChangeEvent::Added(OutputInfo::new(
        1, "DP-1", 800.0, 600.0, 1.0, 60_000,
    )));
    modals::mount_protected_modal(&mut host);
    (host, records)
}

fn request_bar(host: &mut Host) -> UnixDatagram {
    let key = host.panels["bar:DP-1"].wayland.surface_key();
    let (rx, tx) = UnixDatagram::pair().expect("pair");
    rx.set_nonblocking(true).expect("nonblocking");
    host.request_observation(key, tx.into(), Instant::now() + HANDSHAKE);
    rx
}

fn latest_commit(records: &Mutex<MockRecords>) -> FrameCommitMeta {
    records
        .lock()
        .expect("records")
        .commits
        .last()
        .expect("commit")
        .1
}

fn trigger_bar_revocation(host: &mut Host, reason: &str) {
    match reason {
        "polkit" | "portal_picker" => {
            let ext_id = if reason == "polkit" {
                POLKIT_MODAL_EXTENSION_ID
            } else {
                PORTAL_PICKER_MODAL_EXTENSION_ID
            };
            host.active_modal.set(crate::ActiveModal {
                ext_id: ext_id.to_owned(),
                args: serde_json::Value::Null,
                monitor: None,
                spec: kylver_luau::ModalSpec::default(),
            });
            host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);
        }
        "agent_consent" => {
            let (prompt, _) = kylver_services::ConsentPrompt::channel("agent".into());
            assert!(host.active_modal.open_agent_consent(prompt));
            host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);
        }
        "lock" => {
            host.wayland.push_event(WaylandEvent::LockStateChanged {
                locked: true,
                secure: true,
            });
            host.process_wayland_events();
        }
        "hide" => host.set_panel_visibility("bar:DP-1", false),
        "protect" => {
            host.panels.get_mut("bar:DP-1").expect("bar").protected = true;
            host.prune_observation(Instant::now());
        }
        _ => host.revoke_observation(),
    }
}

fn restore_bar_host(host: &mut Host) {
    host.active_modal.clear();
    host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, false);
    host.wayland.push_event(WaylandEvent::LockStateChanged {
        locked: false,
        secure: false,
    });
    host.process_wayland_events();
    host.set_panel_visibility("bar:DP-1", true);
    host.panels.get_mut("bar:DP-1").expect("bar").protected = false;
}

fn check_bar_revocation(host: &mut Host, records: &Mutex<MockRecords>, reason: &str) {
    let rx = request_bar(host);
    host.commit_pending_frames();
    let frame = latest_commit(records);
    assert!(host.observation.is_some(), "{reason}");
    assert!(
        host.panels["bar:DP-1"]
            .driver
            .panel_tree(1, frame.frame_seq)
            .is_some(),
        "{reason}"
    );
    trigger_bar_revocation(host, reason);
    assert!(host.observation.is_none(), "{reason}");
    assert!(
        host.panels["bar:DP-1"]
            .driver
            .panel_tree(1, frame.frame_seq)
            .is_none(),
        "{reason}"
    );
    host.wayland.push_event(WaylandEvent::PanelFrameDone {
        panel_id: "bar:DP-1".into(),
        slot_idx: frame.slot_idx,
        frame_seq: frame.frame_seq,
    });
    host.process_wayland_events();
    empty(&rx);
    restore_bar_host(host);
}

#[test]
fn status_bar_observation_redacts_secrets_and_revokes_on_protected_modals_lock_hide_and_revoke() {
    let (mut host, records) = live_bar_host();
    let rx = request_bar(&mut host);
    host.commit_pending_frames();
    let frame = latest_commit(&records);
    host.wayland.push_event(WaylandEvent::PanelFrameDone {
        panel_id: "bar:DP-1".into(),
        slot_idx: frame.slot_idx,
        frame_seq: frame.frame_seq,
    });
    host.process_wayland_events();
    let mut buf = vec![0; TREE_BYTES + 1];
    let len = rx.recv(&mut buf).expect("bar tree");
    let json = std::str::from_utf8(&buf[..len]).expect("utf8");
    assert!(json.contains("volume-public"));
    assert!(!json.contains("wifi-secret-btn"));
    assert!(!json.contains("passphrase-secret"));
    let tree: PanelTree = read_frame(&mut &buf[..len], TREE_BYTES)
        .expect("decode")
        .expect("tree");
    assert!(tree.nodes.iter().any(|n| n.role == "passwordinput"
        && n.name.is_none()
        && n.name_status == kylver_protocol::automation::NameStatus::Redacted
        && n.actions.is_empty()));

    for reason in [
        "polkit",
        "portal_picker",
        "agent_consent",
        "lock",
        "hide",
        "protect",
        "revoke",
    ] {
        check_bar_revocation(&mut host, &records, reason);
    }
}

fn set_test_audio(host: &TestHost, id: u32, volume_pct: u16, muted: bool) {
    use kylver_services::{AudioDevice, PipeWireSnapshot};

    host.hub.pipewire().set_snapshot(PipeWireSnapshot {
        available: true,
        sinks: vec![AudioDevice {
            id,
            name: "SECRET_DEVICE_NODE_NAME".to_owned(),
            description: "Alice Private AirPods".to_owned(),
            volume: f64::from(volume_pct) / 100.0,
            volume_pct,
            muted,
            is_default: true,
            active_port: Some("SECRET_PORT".to_owned()),
            profile: Some("SECRET_PROFILE".to_owned()),
            state: "running".to_owned(),
        }],
        default_sink_id: Some(id),
        ..PipeWireSnapshot::default()
    });
    host.hub.sync_service_snapshots();
}

fn assert_no_sensitive_service_fields(obs: &crate::host::ServiceObservation) {
    let serialized = serde_json::to_string(obs).expect("json");
    for secret in [
        "SECRET_DEVICE_NODE_NAME",
        "Alice Private AirPods",
        "SECRET_PORT",
        "SECRET_PROFILE",
        "clipboard",
        "password",
        "notification",
        "body",
    ] {
        assert!(
            !serialized.contains(secret),
            "leaked {secret}: {serialized}"
        );
    }
}

fn assert_service_blocked(
    host: &TestHost,
    allowed: bool,
    expected: crate::host::ObservationBlocker,
) {
    assert!(host.observe_service_state(allowed).is_none());
    let status = host.service_observation_status(allowed);
    assert_eq!(status.blocker, Some(expected));
    assert!(!status.audio_available);
    assert!(status.default_sink.is_none());
}

#[test]
fn bar_observation_rejected_while_standalone_protected_panel_visible() {
    let (mut host, records) = live_bar_host();
    assert!(!host.active_modal.is_protected());
    host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);
    assert_eq!(
        host.observation_blocker(),
        Some(crate::host::service_observation::ObservationBlocker::PanelProtected)
    );
    let rx = request_bar(&mut host);
    assert!(host.observation.is_none());
    host.commit_pending_frames();
    let frame = records
        .lock()
        .expect("records")
        .commits
        .iter()
        .rev()
        .find(|(id, _)| id == "bar:DP-1")
        .expect("bar commit")
        .1;
    assert!(
        host.panels["bar:DP-1"]
            .driver
            .panel_tree(1, frame.frame_seq)
            .is_none()
    );
    host.wayland.push_event(WaylandEvent::PanelFrameDone {
        panel_id: "bar:DP-1".into(),
        slot_idx: frame.slot_idx,
        frame_seq: frame.frame_seq,
    });
    host.process_wayland_events();
    empty(&rx);

    host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, false);
    assert_eq!(host.observation_blocker(), None);
    let rx = request_bar(&mut host);
    assert!(host.observation.is_some());
    host.commit_pending_frames();
    let frame = records
        .lock()
        .expect("records")
        .commits
        .iter()
        .rev()
        .find(|(id, _)| id == "bar:DP-1")
        .expect("bar commit")
        .1;
    host.wayland.push_event(WaylandEvent::PanelFrameDone {
        panel_id: "bar:DP-1".into(),
        slot_idx: frame.slot_idx,
        frame_seq: frame.frame_seq,
    });
    host.process_wayland_events();
    let mut buf = vec![0; TREE_BYTES + 1];
    assert!(rx.recv(&mut buf).is_ok());
}

#[test]
fn service_observation_projects_live_audio_and_tracks_revisions() {
    let (host, _) = new_test_host(DisplayCutouts::empty());
    set_test_audio(&host, 42, 65, false);
    let first = host.observe_service_state(true).expect("allowed");
    assert!(first.audio_available);
    assert_eq!(first.blocker, None);
    let sink = first.default_sink.as_ref().expect("default sink");
    assert_eq!(
        (sink.sink_ref.as_str(), sink.id, sink.volume_pct, sink.muted),
        ("sink:42", 42, 65, false)
    );
    assert_no_sensitive_service_fields(&first);

    set_test_audio(&host, 99, 25, true);
    let second = host.observe_service_state(true).expect("updated");
    assert!(second.revision > first.revision);
    assert!(second.audio_revision > first.audio_revision);
    let sink = second.default_sink.as_ref().expect("updated sink");
    assert_eq!(
        (sink.sink_ref.as_str(), sink.id, sink.volume_pct, sink.muted),
        ("sink:99", 99, 25, true)
    );
}

#[test]
fn service_observation_fails_closed_for_all_blockers() {
    use crate::host::service_observation::{
        ObservationBlocker, ObservationGate, project_service_observation,
        project_service_observation_status,
    };

    let (mut host, _) = new_test_host(DisplayCutouts::empty());
    modals::mount_protected_modal(&mut host);
    set_test_audio(&host, 42, 65, false);
    assert_service_blocked(&host, false, ObservationBlocker::Revoked);

    host.wayland.push_event(WaylandEvent::LockStateChanged {
        locked: true,
        secure: true,
    });
    host.process_wayland_events();
    assert_service_blocked(&host, true, ObservationBlocker::Locked);
    host.wayland.push_event(WaylandEvent::LockStateChanged {
        locked: false,
        secure: false,
    });
    host.process_wayland_events();

    for ext_id in [
        POLKIT_MODAL_EXTENSION_ID,
        PORTAL_PICKER_MODAL_EXTENSION_ID,
        "kylver.agent-consent",
    ] {
        host.active_modal.set(crate::ActiveModal {
            ext_id: ext_id.to_owned(),
            args: serde_json::Value::Null,
            monitor: None,
            spec: kylver_luau::ModalSpec::default(),
        });
        assert_service_blocked(&host, true, ObservationBlocker::ProtectedModal);
    }
    host.active_modal.clear();

    host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);
    assert_service_blocked(&host, true, ObservationBlocker::PanelProtected);
    host.set_panel_visibility(LUAU_MODAL_SURFACE_ID, false);

    let snap = host.hub.snapshot();
    let consent_gate = ObservationGate {
        locked: false,
        protected_modal: false,
        panel_consent: true,
        panel_protected: false,
        allowed: true,
    };
    assert!(project_service_observation(&snap, consent_gate).is_none());
    let status = project_service_observation_status(&snap, consent_gate);
    assert_eq!(status.blocker, Some(ObservationBlocker::PanelConsent));
    assert!(status.default_sink.is_none());
}
