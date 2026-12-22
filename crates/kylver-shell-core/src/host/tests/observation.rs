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

fn request(host: &mut Host) -> UnixDatagram {
    let (rx, tx) = UnixDatagram::pair().expect("pair");
    rx.set_nonblocking(true).expect("nonblocking");
    host.request_observation(SurfaceKey::Mock(1), tx.into(), Instant::now() + HANDSHAKE);
    rx
}

fn acknowledge(host: &mut Host, frame: FrameCommitMeta) {
    host.wayland.push_event(WaylandEvent::PanelFrameDone {
        panel_id: "launcher".to_owned(),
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
