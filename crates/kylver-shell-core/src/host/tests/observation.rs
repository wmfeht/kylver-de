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
