// SPDX-License-Identifier: MIT

#[path = "live_session/atspi.rs"]
mod atspi;
#[path = "live_session/mock.rs"]
mod mock;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kylver_broker::images::{ImageStore, ReadContext};
use kylver_broker::live_session::{LiveEndpoints, LiveError, LiveOpenRequest, LiveSession};
use kylver_protocol::automation::command::{
    Act, Action, AudioScope, Desired, DesktopAction, Event as InputEvent, ImageRead, Input,
    Inspect, Predicate, Recipient, Scope, Screenshot, Sequence, Snapshot, Step, Subject, Wait,
    WindowAction, Zoom,
};
use kylver_protocol::automation::{Delivery, ErrorCode, TargetRef};
use serde_json::json;

use mock::{AudioState, CompositorMode, MockAudio, PrivateDir, spawn_mock_compositor};

fn endpoints_for(dir: &PrivateDir, comp_path: PathBuf) -> LiveEndpoints {
    let exe = std::env::current_exe().expect("exe");
    LiveEndpoints {
        dbus_address: dir.address.clone(),
        compositor_socket: comp_path,
        compositor_exe: Some(exe),
    }
}

fn open_session(
    (endpoints, client): (&LiveEndpoints, &std::os::unix::net::UnixStream),
    session_id: &str,
    caps: &[&str],
    audio: Arc<Mutex<AudioState>>,
) -> Option<LiveSession> {
    let capabilities: Vec<String> = caps.iter().map(|s| (*s).to_owned()).collect();
    LiveSession::open(
        endpoints,
        LiveOpenRequest {
            client,
            session_id,
            isolation: "local-unconfined",
            capabilities: &capabilities,
            deadline: Instant::now() + Duration::from_secs(10),
            audio: Some(Box::new(MockAudio(audio))),
        },
    )
}

fn sample_mute_act() -> Act {
    Act {
        target: TargetRef::Bound {
            target: "d1".into(),
        },
        expected_revision: None,
        preconditions: None,
        action: Action::SetMuted,
        value: Some(Desired::Toggle(true)),
    }
}

fn sample_input() -> Input {
    Input {
        recipient: Recipient::Control(TargetRef::Bound {
            target: "w1".into(),
        }),
        route: None,
        expected_revision: None,
        expect_focus: Some("w1".into()),
        events: vec![InputEvent::Text {
            text: "hello".into(),
        }],
    }
}

fn exercise_reads_and_audio(live: &mut LiveSession) {
    let snap = live
        .desktop_snapshot(&Snapshot {
            scope: None,
            changes_since: None,
            max_items: None,
        })
        .expect("snapshot");
    assert_eq!(snap["focused_window"], "w1");
    assert_eq!(snap["outputs"][0]["ref"], "o1");
    let audio = live
        .ui_inspect(&Inspect {
            subject: Subject::Scope {
                scope: Scope::Audio(AudioScope::DefaultOutput),
            },
            max_items: None,
            depth: None,
            cursor: None,
            include_non_actionable: false,
        })
        .expect("audio");
    assert_eq!(audio["ref"], "d1");
    assert_eq!(audio["muted"], false);
    assert_eq!(audio["volume_pct"], 65);
    let first = live.act_set_muted(&sample_mute_act()).expect("mute");
    assert!(first.changed && first.muted);
    let second = live.act_set_muted(&sample_mute_act()).expect("mute again");
    assert!(!second.changed && second.muted);
}

fn exercise_mutations_and_waits(live: &mut LiveSession) {
    let wm = live
        .window_manage(&WindowAction::Focus {
            window: "w1".into(),
        })
        .expect("window manage");
    assert_eq!(wm["window"], "w1");
    let dm = live
        .desktop_manage(&DesktopAction::OverviewOpen {})
        .expect("desktop manage");
    assert_eq!(dm["overview_active"], true);
    let input_res = live.input_perform(&sample_input()).expect("input");
    assert_eq!(input_res["delivered_events"], 1);
    let waited = live
        .ui_wait(&Wait {
            request_id: None,
            until: Some(Predicate::Surface {
                surface: "w1".into(),
                stable_ms: 50,
            }),
            timeout_ms: Some(1000),
        })
        .expect("wait");
    assert_eq!(waited["settled"], true);
    let seq = live
        .run_sequence(&Sequence {
            window: Some("w1".into()),
            steps: vec![
                Step::UiAct(sample_mute_act()),
                Step::InputPerform(sample_input()),
            ],
        })
        .expect("sequence");
    assert_eq!(seq["completed_steps"], 2);
}

fn screenshot_req(delivery: Delivery, window: Option<&str>) -> Screenshot {
    Screenshot {
        surface: None,
        window: window.map(str::to_owned),
        region_px: None,
        max_width_px: None,
        annotate: None,
        delivery,
        dry_run: false,
    }
}

fn exercise_captures(live: &mut LiveSession, images: &mut ImageStore) -> PathBuf {
    let shot_handle = live
        .ui_screenshot(&screenshot_req(Delivery::Handle, Some("w1")), images)
        .expect("handle shot");
    let handle = shot_handle["image"]["handle"].as_str().expect("handle");
    let read = images
        .read(
            &ImageRead {
                handle: handle.to_owned(),
                offset: 0,
                max_bytes: None,
            },
            ReadContext {
                now: Instant::now(),
                alive: true,
            },
            || Ok(()),
        )
        .expect("image read");
    assert!(read["bytes"].as_u64().expect("bytes") > 0);
    let shot_inline = live
        .ui_screenshot(&screenshot_req(Delivery::Inline, Some("w1")), images)
        .expect("inline shot");
    assert_eq!(shot_inline["image"]["encoding"], "base64");
    let shot_file = live
        .ui_screenshot(&screenshot_req(Delivery::File, Some("w1")), images)
        .expect("file shot");
    let file_path = PathBuf::from(shot_file["image"]["path"].as_str().expect("path"));
    assert!(file_path.exists());
    let zoomed = live
        .ui_zoom(
            &Zoom {
                capture: shot_handle["capture"].as_str().expect("cap").into(),
                region_px: [0, 0, 2, 2],
                annotate: None,
                delivery: Delivery::Inline,
                dry_run: false,
            },
            images,
        )
        .expect("zoom");
    assert_eq!(
        (zoomed["width"].clone(), zoomed["height"].clone()),
        (json!(2), json!(2))
    );
    file_path
}

#[test]
fn live_session_exercises_all_capabilities() {
    let state = Arc::new(Mutex::new(AudioState {
        muted: false,
        volume_pct: 65,
        device_id: "alsa_output.test".into(),
        revoked: false,
    }));
    let dir = PrivateDir::new();
    let comp_path = dir.dir.path().join("control.broker.live");
    let comp = spawn_mock_compositor(comp_path.clone(), CompositorMode::Normal);
    let (client_sock, _peer) = dir.client_socket("client.sock");
    let endpoints = endpoints_for(&dir, comp_path);
    let caps = [
        "inspect",
        "capture",
        "window_manage",
        "desktop_manage",
        "foreground_input",
        "audio.inspect",
        "audio.set_muted",
    ];
    let mut live =
        open_session((&endpoints, &client_sock), "sess-1", &caps, state.clone()).expect("live");
    assert_eq!(
        live.delivery_modes(),
        vec![Delivery::Handle, Delivery::Inline, Delivery::File]
    );
    let mut images = ImageStore::with_export_dir(live.export_dir_path().expect("export").into());
    exercise_reads_and_audio(&mut live);
    let export_path = exercise_captures(&mut live, &mut images);
    exercise_mutations_and_waits(&mut live);
    drop(live);
    images.purge();
    assert!(!export_path.exists());
    assert!(state.lock().expect("state").revoked);
    let _ = comp.join();
}

#[test]
fn failed_compositor_activation_fails_closed_and_revokes_audio() {
    let state = Arc::new(Mutex::new(AudioState::default()));
    let dir = PrivateDir::new();
    let comp_path = dir.dir.path().join("control.broker.live");
    let comp = spawn_mock_compositor(comp_path.clone(), CompositorMode::FailPresent);
    let (client_sock, _peer) = dir.client_socket("client.sock");
    let endpoints = endpoints_for(&dir, comp_path);
    assert!(
        open_session(
            (&endpoints, &client_sock),
            "sess-fail-present",
            &["inspect"],
            state.clone()
        )
        .is_none()
    );
    assert!(state.lock().expect("state").revoked);
    let _ = comp.join();
}

#[test]
fn compositor_revoked_event_purges_exports_and_revokes_audio() {
    let state = Arc::new(Mutex::new(AudioState {
        muted: false,
        volume_pct: 50,
        device_id: "alsa_output.rev".into(),
        revoked: false,
    }));
    let dir = PrivateDir::new();
    let comp_path = dir.dir.path().join("control.broker.live");
    let comp = spawn_mock_compositor(comp_path.clone(), CompositorMode::RevokeAfterCapture);
    let (client_sock, _peer) = dir.client_socket("client.sock");
    let endpoints = endpoints_for(&dir, comp_path);
    let caps = ["inspect", "capture", "audio.set_muted"];
    let mut live =
        open_session((&endpoints, &client_sock), "sess-rev", &caps, state.clone()).expect("live");
    let mut images = ImageStore::with_export_dir(live.export_dir_path().expect("export").into());
    let shot = live
        .ui_screenshot(&screenshot_req(Delivery::File, None), &mut images)
        .expect("shot");
    let export_path = PathBuf::from(shot["image"]["path"].as_str().expect("path"));
    assert!(export_path.exists());
    thread::sleep(Duration::from_millis(50));
    assert_eq!(live.check_alive(), Err(LiveError::Revoked));
    assert_eq!(
        live.desktop_snapshot(&Snapshot {
            scope: None,
            changes_since: None,
            max_items: None,
        }),
        Err(LiveError::Revoked)
    );
    images.purge();
    assert!(!export_path.exists());
    drop(live);
    assert!(state.lock().expect("state").revoked);
    let _ = comp.join();
}

fn bind_audio_ref(live: &mut LiveSession) {
    live.ui_inspect(&Inspect {
        subject: Subject::Scope {
            scope: Scope::Audio(AudioScope::DefaultOutput),
        },
        max_items: None,
        depth: None,
        cursor: None,
        include_non_actionable: false,
    })
    .expect("audio");
}

#[test]
fn preflight_sequence_rejects_missing_step_capability() {
    let state = Arc::new(Mutex::new(AudioState {
        muted: false,
        volume_pct: 40,
        device_id: "alsa_output.seq".into(),
        revoked: false,
    }));
    let dir = PrivateDir::new();
    let comp_path = dir.dir.path().join("control.broker.live");
    let comp = spawn_mock_compositor(comp_path.clone(), CompositorMode::Normal);
    let (client_sock, _peer) = dir.client_socket("client.sock");
    let endpoints = endpoints_for(&dir, comp_path);
    let caps = ["audio.inspect", "audio.set_muted"];
    let mut live =
        open_session((&endpoints, &client_sock), "sess-preflight", &caps, state).expect("live");
    bind_audio_ref(&mut live);
    let seq = Sequence {
        window: Some("w1".into()),
        steps: vec![
            Step::UiAct(sample_mute_act()),
            Step::InputPerform(sample_input()),
        ],
    };
    assert_eq!(
        live.preflight_sequence(&seq),
        Err(LiveError::Code(ErrorCode::Denied))
    );
    drop(live);
    let _ = comp.join();
}

#[test]
fn wait_timeout_preserves_live_session() {
    let state = Arc::new(Mutex::new(AudioState::default()));
    let dir = PrivateDir::new();
    let comp_path = dir.dir.path().join("control.broker.live");
    let comp = spawn_mock_compositor(comp_path.clone(), CompositorMode::IgnoreWaitSettled);
    let (client_sock, _peer) = dir.client_socket("client.sock");
    let endpoints = endpoints_for(&dir, comp_path);
    let mut live =
        open_session((&endpoints, &client_sock), "sess-wait", &["inspect"], state).expect("live");
    let err = live
        .ui_wait(&Wait {
            request_id: None,
            until: Some(Predicate::Scene { settled: true }),
            timeout_ms: Some(50),
        })
        .expect_err("timeout expected");
    assert_eq!(err, LiveError::Code(ErrorCode::Timeout));
    let snap = live
        .desktop_snapshot(&Snapshot {
            scope: None,
            changes_since: None,
            max_items: None,
        })
        .expect("session stays alive after wait timeout");
    assert_eq!(snap["focused_window"], "w1");
    drop(live);
    let _ = comp.join();
}

#[test]
fn sequence_reports_completed_prefix_on_mid_sequence_revocation() {
    let state = Arc::new(Mutex::new(AudioState {
        muted: false,
        volume_pct: 40,
        device_id: "alsa_output.mid".into(),
        revoked: false,
    }));
    let dir = PrivateDir::new();
    let comp_path = dir.dir.path().join("control.broker.live");
    let comp = spawn_mock_compositor(comp_path.clone(), CompositorMode::RevokeAfterInput);
    let (client_sock, _peer) = dir.client_socket("client.sock");
    let endpoints = endpoints_for(&dir, comp_path);
    let caps = [
        "inspect",
        "foreground_input",
        "audio.inspect",
        "audio.set_muted",
    ];
    let mut live =
        open_session((&endpoints, &client_sock), "sess-mid", &caps, state.clone()).expect("live");
    live.desktop_snapshot(&Snapshot {
        scope: None,
        changes_since: None,
        max_items: None,
    })
    .expect("snapshot");
    bind_audio_ref(&mut live);
    let seq = Sequence {
        window: Some("w1".into()),
        steps: vec![
            Step::InputPerform(sample_input()),
            Step::UiAct(sample_mute_act()),
        ],
    };
    assert_eq!(live.run_sequence(&seq), Err((LiveError::Revoked, 1)));
    drop(live);
    assert!(state.lock().expect("state").revoked);
    let _ = comp.join();
}

#[test]
fn capture_rejects_unsealed_memfd_and_oversized_byte_len() {
    for (idx, mode) in [
        CompositorMode::UnsealedCapture,
        CompositorMode::OversizedCapture,
    ]
    .into_iter()
    .enumerate()
    {
        let state = Arc::new(Mutex::new(AudioState::default()));
        let dir = PrivateDir::new();
        let comp_path = dir.dir.path().join("control.broker.live");
        let comp = spawn_mock_compositor(comp_path.clone(), mode);
        let (client_sock, _peer) = dir.client_socket("client.sock");
        let endpoints = endpoints_for(&dir, comp_path);
        let mut live = open_session(
            (&endpoints, &client_sock),
            &format!("sess-cap-{idx}"),
            &["inspect", "capture"],
            state,
        )
        .expect("live");
        let mut images =
            ImageStore::with_export_dir(live.export_dir_path().expect("export").into());
        let err = live
            .ui_screenshot(&screenshot_req(Delivery::Handle, None), &mut images)
            .expect_err("must reject invalid capture");
        assert_eq!(err, LiveError::Code(ErrorCode::Unavailable));
        drop(live);
        let _ = comp.join();
    }
}

#[test]
fn cross_session_and_post_invalidation_refs_are_rejected() {
    let state_a = Arc::new(Mutex::new(AudioState::default()));
    let dir_a = PrivateDir::new();
    let comp_a = dir_a.dir.path().join("control.broker.live");
    let handle_a = spawn_mock_compositor(comp_a.clone(), CompositorMode::EmptySecondSnapshot);
    let (sock_a, _peer_a) = dir_a.client_socket("a.sock");
    let mut live_a = open_session(
        (&endpoints_for(&dir_a, comp_a), &sock_a),
        "sess-a",
        &["inspect", "window_manage"],
        state_a,
    )
    .expect("live a");
    live_a
        .desktop_snapshot(&Snapshot {
            scope: None,
            changes_since: None,
            max_items: None,
        })
        .expect("snapshot a1");

    let state_b = Arc::new(Mutex::new(AudioState::default()));
    let dir_b = PrivateDir::new();
    let comp_b = dir_b.dir.path().join("control.broker.live");
    let handle_b = spawn_mock_compositor(comp_b.clone(), CompositorMode::Normal);
    let (sock_b, _peer_b) = dir_b.client_socket("b.sock");
    let mut live_b = open_session(
        (&endpoints_for(&dir_b, comp_b), &sock_b),
        "sess-b",
        &["inspect", "window_manage"],
        state_b,
    )
    .expect("live b");
    assert_eq!(
        live_b.window_manage(&WindowAction::Focus {
            window: "w1".into(),
        }),
        Err(LiveError::Code(ErrorCode::StaleTarget))
    );

    live_a
        .desktop_snapshot(&Snapshot {
            scope: None,
            changes_since: None,
            max_items: None,
        })
        .expect("snapshot a2 clears window");
    assert_eq!(
        live_a.window_manage(&WindowAction::Focus {
            window: "w1".into(),
        }),
        Err(LiveError::Code(ErrorCode::StaleTarget))
    );
    drop(live_a);
    drop(live_b);
    let _ = handle_a.join();
    let _ = handle_b.join();
}
