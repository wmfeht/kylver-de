// SPDX-License-Identifier: MIT

use std::num::{NonZeroU32, NonZeroU64};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener as StdUnixListener;
use std::time::Duration;

use kylver_protocol::automation::{Capability, write_frame};
use kylver_protocol::ipc::broker::scene::{
    Event, FRAME_BYTES, HANDSHAKE, InspectOutput, InspectPanel, InspectWindow, OutputScene,
    PanelScene, ShowActivity, VERSION, WindowScene,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use super::*;

const TTL: Duration = Duration::from_secs(10);

fn caller(session: &str) -> Caller {
    Caller {
        uid: 1000,
        pid: NonZeroU32::new(77).expect("pid"),
        process_generation: 3,
        session: session.into(),
        isolation: Isolation::Sandboxed,
    }
}

fn panel_scene(grant: u64, output_id: u64, output_epoch: u64) -> PanelScene {
    PanelScene {
        scope: InspectPanel {
            version: VERSION,
            grant: NonZeroU64::new(grant).expect("grant"),
            panel: NonZeroU64::new(2).expect("panel"),
        },
        structural_revision: 4,
        shell_generation: 8,
        wl_surface_id: 12,
        output_id,
        output_epoch,
        origin_logical: [0, 0],
        size_logical: [1920, 32],
        scale_120: 120,
        last_frame_seq: Some(5),
        routing: Default::default(),
    }
}

fn window_scene(grant: u64, output_id: u64, output_epoch: u64) -> WindowScene {
    WindowScene {
        scope: InspectWindow {
            version: VERSION,
            grant: NonZeroU64::new(grant).expect("grant"),
            window: 42,
        },
        structural_revision: 9,
        output_id,
        output_epoch,
        bounds_logical: [10, 40, 800, 600],
        scale_120: 120,
        focused: true,
        keyboard_owner: true,
        pointer_target: true,
        blocking_modal: false,
    }
}

fn output_scene(grant: u64, output_id: u64, output_epoch: u64) -> OutputScene {
    OutputScene {
        scope: InspectOutput {
            version: VERSION,
            grant: NonZeroU64::new(grant).expect("grant"),
            output: NonZeroU64::new(output_id).expect("output"),
        },
        structural_revision: 6,
        output_id,
        output_epoch,
        bounds_logical: [0, 0, 1920, 1080],
        usable_bounds_logical: [0, 32, 1920, 1048],
        exclusive_zones: [0, 32, 0, 0],
        scale_120: 120,
        transform: 0,
        active_workspace: 1,
    }
}

async fn mock_scene(scope: SceneScope, event: Event) -> (WatchedScene, UnixStream) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let control = dir.path().join("control.sock");
    let candidate = scene_path(&control);
    let listener = UnixListener::bind(&candidate).expect("listener");
    let exe = std::env::current_exe().expect("binary");
    let trusted = TrustedExecutable::sibling("kylver", Some(&exe)).expect("trusted");
    let endpoint = SceneEndpoint {
        control_socket: &control,
        candidate: &candidate,
    };
    let open = open_scene_endpoint(endpoint, trusted, scope, Instant::now() + HANDSHAKE);
    let serve = async {
        let (mut peer, _) = listener.accept().await.expect("peer");
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &event, FRAME_BYTES).expect("event");
        peer.write_all(&bytes).await.expect("write");
        peer
    };
    let (watched, peer) = tokio::join!(open, serve);
    (watched.expect("watched scene"), peer)
}

async fn mock_activity() -> (ActivityWatch, UnixStream) {
    let dir = tempfile::tempdir().expect("tempdir");
    let endpoint = dir.path().join("activity.scene");
    let listener = UnixListener::bind(&endpoint).expect("listener");
    let exe = std::env::current_exe().expect("binary");
    let trusted = TrustedExecutable::sibling("kylver", Some(&exe)).expect("trusted");
    let open = ActivityWatch::open(&endpoint, trusted, Instant::now() + HANDSHAKE);
    let serve = async {
        let (mut peer, _) = listener.accept().await.expect("peer");
        let mut line = Vec::new();
        BufReader::new(&mut peer)
            .read_until(b'\n', &mut line)
            .await
            .expect("request");
        let req: ShowActivity = serde_json::from_slice(&line).expect("activity req");
        let receipt = Event::Presented {
            activity: req.activity,
        };
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &receipt, FRAME_BYTES).expect("receipt");
        peer.write_all(&bytes).await.expect("write");
        peer
    };
    let (watch, peer) = tokio::join!(open, serve);
    (watch.expect("activity watch"), peer)
}

fn access(surface: &str, generation: u64) -> Access {
    Access {
        capability: Capability::Inspect,
        target: Target::Surface(surface.into()),
        generation,
    }
}

fn lease_req(
    target_access: Access,
    now: Instant,
    scene: WatchedScene,
    activity: ActivityWatch,
) -> LeaseRequest {
    LeaseRequest {
        access: target_access,
        uses: 2,
        now,
        until: now + TTL,
        scene,
        activity,
        protected: false,
    }
}

fn kind_label(kind: SceneKind) -> &'static str {
    match kind {
        SceneKind::Panel => "panel",
        SceneKind::Window => "window",
        SceneKind::Output => "output",
    }
}

async fn assert_scene_roundtrip(
    controller: &mut LiveAuthController,
    me: &Caller,
    (scope, event): (SceneScope, Event),
    (surface, generation, expected_kind): (&str, u64, SceneKind),
) -> (UnixStream, UnixStream) {
    let now = Instant::now();
    let (scene, scene_peer) = mock_scene(scope, event).await;
    let (activity, activity_peer) = mock_activity().await;
    let mut seen_kind = None;
    let req = lease_req(access(surface, generation), now, scene, activity);
    let lease = controller
        .open_lease(me, req, |summary| {
            seen_kind = Some(summary.scene_kind);
            PromptOutcome::Approved
        })
        .expect("lease");
    let snapshot = controller.check_lease(me, lease, now).expect("snapshot");
    let sanitized = sanitize_scene_snapshot(snapshot).expect("no protected bytes");
    assert_eq!(
        (seen_kind, sanitized["kind"].as_str()),
        (Some(expected_kind), Some(kind_label(expected_kind)))
    );
    let ticket = controller.acquire_lease(me, lease, now).expect("permit");
    controller.finish_lease(me, ticket, now).expect("finish");
    (scene_peer, activity_peer)
}

#[tokio::test]
async fn live_auth_covers_panel_window_and_output_with_zero_protected_bytes() {
    let now = Instant::now();
    let me = caller("live-s1");
    let mut controller = LiveAuthController::new(me.clone(), now + TTL * 2).expect("controller");
    let panel = panel_scene(1, 1, 2);
    let window = window_scene(2, 1, 2);
    let output = output_scene(3, 3, 5);
    let _p = assert_scene_roundtrip(
        &mut controller,
        &me,
        (SceneScope::Panel(panel.scope), Event::Panel(panel)),
        ("p1", panel.shell_generation, SceneKind::Panel),
    )
    .await;
    let _w = assert_scene_roundtrip(
        &mut controller,
        &me,
        (SceneScope::Window(window.scope), Event::Window(window)),
        ("w1", window.scope.grant.get(), SceneKind::Window),
    )
    .await;
    let _o = assert_scene_roundtrip(
        &mut controller,
        &me,
        (SceneScope::Output(output.scope), Event::Output(output)),
        ("o1", output.output_epoch, SceneKind::Output),
    )
    .await;
    assert_eq!(controller.active_lease_count(), 3);
}

#[tokio::test]
async fn live_auth_requires_stop_badge_and_scene_and_blocks_protected_surfaces() {
    let now = Instant::now();
    let me = caller("live-s2");
    let mut controller = LiveAuthController::new(me.clone(), now + TTL * 2).expect("controller");
    let panel = panel_scene(11, 1, 2);

    let (scene, _sp) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity, mut ap) = mock_activity().await;
    ap.write_all(b"x").await.expect("revoke badge");
    let err = controller
        .open_lease(
            &me,
            lease_req(access("p-no-badge", 8), now, scene, activity),
            |_| panic!("prompt must not run without STOP badge"),
        )
        .expect_err("denied without badge");
    assert_eq!(err, ErrorCode::Denied);

    let (scene, sp) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity, _ap) = mock_activity().await;
    drop(sp);
    let err = controller
        .open_lease(
            &me,
            lease_req(access("p-no-scene", 8), now, scene, activity),
            |_| panic!("prompt must not run without live scene"),
        )
        .expect_err("denied without scene");
    assert_eq!(err, ErrorCode::Denied);

    let (scene, _sp) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity, _ap) = mock_activity().await;
    let mut req = lease_req(access("p-protected", 8), now, scene, activity);
    req.protected = true;
    let err = controller
        .open_lease(&me, req, |_| panic!("must not prompt protected"))
        .expect_err("protected");
    assert_eq!(
        (err, controller.active_lease_count()),
        (ErrorCode::ProtectedSurface, 0)
    );
}

async fn open_lease_for_scene(
    (scope, event): (SceneScope, Event),
    (surface, generation): (&str, u64),
) -> (
    LiveAuthController,
    Caller,
    LeaseId,
    Instant,
    (UnixStream, UnixStream),
) {
    let now = Instant::now();
    let me = caller("live-cancel");
    let mut controller = LiveAuthController::new(me.clone(), now + TTL * 2).expect("controller");
    let (scene, sp) = mock_scene(scope, event).await;
    let (activity, ap) = mock_activity().await;
    let lease = controller
        .open_lease(
            &me,
            lease_req(access(surface, generation), now, scene, activity),
            |_| PromptOutcome::Approved,
        )
        .expect("lease");
    (controller, me, lease, now, (sp, ap))
}

async fn assert_cancel_event_revokes(event: CancelEvent, expected: Revocation) {
    let window = window_scene(5, 1, 10);
    let (mut controller, me, lease, now, _peers) = open_lease_for_scene(
        (SceneScope::Window(window.scope), Event::Window(window)),
        ("w1", 5),
    )
    .await;
    controller.handle_event(event);
    assert_eq!(
        (
            controller.revocation(),
            controller.active_lease_count(),
            controller
                .acquire_lease(&me, lease, now)
                .expect_err("lease must be revoked"),
        ),
        (Some(expected), 0, ErrorCode::Revoked)
    );
}

#[tokio::test]
async fn live_auth_revokes_immediately_on_all_cancel_events() {
    let cases = [
        (CancelEvent::Stop, Revocation::Stop),
        (CancelEvent::Lock, Revocation::Lock),
        (CancelEvent::Disconnect, Revocation::Disconnect),
        (CancelEvent::Timeout, Revocation::Timeout),
        (CancelEvent::Restart, Revocation::Restart),
        (CancelEvent::Denied, Revocation::Denied),
    ];
    for (event, expected) in cases {
        assert_cancel_event_revokes(event, expected).await;
    }
}

#[tokio::test]
async fn live_auth_revokes_immediately_on_output_epoch_change() {
    let output = output_scene(6, 9, 3);
    let (mut controller, me, lease, now, _peers) = open_lease_for_scene(
        (SceneScope::Output(output.scope), Event::Output(output)),
        ("o9", 3),
    )
    .await;
    controller.handle_event(CancelEvent::OutputEpochChanged {
        output_id: 9,
        new_epoch: 4,
    });
    assert_eq!(
        (
            controller.active_lease_count(),
            controller
                .check_lease(&me, lease, now)
                .expect_err("lease must be revoked"),
        ),
        (0, ErrorCode::Revoked)
    );
}

fn assert_endpoint_denied(control: &Path, candidate: &Path) {
    assert_eq!(
        validate_scene_endpoint(SceneEndpoint {
            control_socket: control,
            candidate,
        }),
        Err(ErrorCode::Denied)
    );
}

#[tokio::test]
async fn live_auth_rejects_ordinary_control_socket_symlinks_and_spoofed_endpoints() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let control = dir.path().join("control.sock");
    let _control_listener = StdUnixListener::bind(&control).expect("control sock");
    let exe = std::env::current_exe().expect("binary");
    let trusted = TrustedExecutable::sibling("kylver", Some(&exe)).expect("trusted");
    let panel = panel_scene(1, 1, 2);

    assert_endpoint_denied(&control, &control);
    let scene_sock = scene_path(&control);
    assert_endpoint_denied(Path::new("relative.sock"), &scene_sock);
    std::os::unix::fs::symlink(&control, &scene_sock).expect("symlink");
    assert_endpoint_denied(&control, &scene_sock);
    std::fs::remove_file(&scene_sock).expect("remove symlink");

    let listener = UnixListener::bind(&scene_sock).expect("spoofed listener");
    let endpoint = SceneEndpoint {
        control_socket: &control,
        candidate: &scene_sock,
    };
    let open = open_scene_endpoint(
        endpoint,
        trusted,
        SceneScope::Panel(panel.scope),
        Instant::now() + HANDSHAKE,
    );
    let spoof = async {
        let (mut peer, _) = listener.accept().await.expect("peer");
        let _ = peer
            .write_all(b"{\"ok\":true,\"title\":\"secret\"}\n")
            .await;
    };
    let (result, ()) = tokio::join!(open, spoof);
    assert!(matches!(result, Err(ErrorCode::Denied)));

    let wrong =
        TrustedExecutable::sibling("kylver", Some(Path::new("/usr/bin/false"))).expect("other");
    let open = open_scene_endpoint(
        endpoint,
        wrong,
        SceneScope::Panel(panel.scope),
        Instant::now() + HANDSHAKE,
    );
    let serve = async {
        let (mut peer, _) = listener.accept().await.expect("peer");
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &Event::Panel(panel), FRAME_BYTES).expect("event");
        let _ = peer.write_all(&bytes).await;
    };
    let (result, ()) = tokio::join!(open, serve);
    assert!(matches!(result, Err(ErrorCode::Denied)));
}

#[tokio::test]
async fn live_auth_denial_and_toctou_drop_during_prompt_revoke_cleanly() {
    let now = Instant::now();
    let me = caller("live-deny");
    let mut controller = LiveAuthController::new(me.clone(), now + TTL * 2).expect("controller");
    let panel = panel_scene(1, 1, 2);
    let (scene, _sp) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity, _ap) = mock_activity().await;
    let err = controller
        .open_lease(
            &me,
            lease_req(access("p-deny", 8), now, scene, activity),
            |_| PromptOutcome::Denied,
        )
        .expect_err("denied");
    assert_eq!(
        (err, controller.revocation()),
        (ErrorCode::Denied, Some(Revocation::Denied))
    );

    let mut controller = LiveAuthController::new(me.clone(), now + TTL * 2).expect("controller");
    let (scene, _sp) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity, activity_peer) = mock_activity().await;
    let err = controller
        .open_lease(
            &me,
            lease_req(access("p-toctou", 8), now, scene, activity),
            |_| {
                drop(activity_peer);
                PromptOutcome::Approved
            },
        )
        .expect_err("toctou revoked");
    assert_eq!(
        (
            err,
            controller.revocation(),
            controller.active_lease_count()
        ),
        (ErrorCode::Revoked, Some(Revocation::Stop), 0)
    );
}

#[test]
fn ensure_no_protected_keys_rejects_nested_protected_fields() {
    let bad = json!({"kind": "window", "nested": [{"title": "Passwords"}]});
    assert_eq!(
        ensure_no_protected_keys(&bad),
        Err(ErrorCode::ProtectedSurface)
    );
    let good = json!({"kind": "output", "output_id": 1, "output_epoch": 2});
    assert_eq!(ensure_no_protected_keys(&good), Ok(()));
}

async fn assert_prompt_expiry(surface: &str, advance: Duration) {
    let now = Instant::now();
    let me = caller("live-expiry");
    let panel = panel_scene(1, 1, 2);
    let mut controller = LiveAuthController::new(me.clone(), now + TTL * 2).expect("controller");
    let (scene, _sp) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity, _ap) = mock_activity().await;
    let err = controller
        .open_lease_with_clock(
            &me,
            lease_req(access(surface, 8), now, scene, activity),
            (|_| PromptOutcome::Approved, || now + advance),
        )
        .expect_err("expired during prompt");
    assert_eq!(
        (
            err,
            controller.revocation(),
            controller.active_lease_count()
        ),
        (ErrorCode::Revoked, Some(Revocation::Timeout), 0)
    );
}

#[tokio::test]
async fn live_auth_prompt_expiry_times_out_cleanly() {
    assert_prompt_expiry("p-expire-until", TTL).await;
    assert_prompt_expiry("p-expire-deadline", TTL * 2).await;
}

#[tokio::test]
async fn live_auth_denial_cleans_up_preexisting_leases() {
    let now = Instant::now();
    let me = caller("live-expiry");
    let panel = panel_scene(1, 1, 2);
    let mut controller = LiveAuthController::new(me.clone(), now + TTL * 2).expect("controller");
    let (scene1, _sp1) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity1, _ap1) = mock_activity().await;
    let existing = controller
        .open_lease(
            &me,
            lease_req(access("p-first", 8), now, scene1, activity1),
            |_| PromptOutcome::Approved,
        )
        .expect("existing lease");
    assert_eq!(controller.active_lease_count(), 1);

    let (scene2, _sp2) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity2, _ap2) = mock_activity().await;
    let err = controller
        .open_lease(
            &me,
            lease_req(access("p-second", 8), now, scene2, activity2),
            |_| PromptOutcome::Denied,
        )
        .expect_err("denied");
    assert_eq!(
        (
            err,
            controller.revocation(),
            controller.active_lease_count(),
            controller.revoked_leases.contains(&existing),
            controller
                .check_lease(&me, existing, now)
                .expect_err("prior lease revoked"),
        ),
        (
            ErrorCode::Denied,
            Some(Revocation::Denied),
            0,
            true,
            ErrorCode::Revoked,
        )
    );
}

#[tokio::test]
async fn live_auth_denial_after_lease_ttl_times_out_and_cleans_up_preexisting_leases() {
    let now = Instant::now();
    let me = caller("live-deny-ttl");
    let panel = panel_scene(1, 1, 2);
    let mut controller = LiveAuthController::new(me.clone(), now + TTL * 2).expect("controller");
    let (scene1, _sp1) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity1, _ap1) = mock_activity().await;
    let existing = controller
        .open_lease(
            &me,
            lease_req(access("p-first", 8), now, scene1, activity1),
            |_| PromptOutcome::Approved,
        )
        .expect("existing lease");
    assert_eq!(controller.active_lease_count(), 1);

    let (scene2, _sp2) = mock_scene(SceneScope::Panel(panel.scope), Event::Panel(panel)).await;
    let (activity2, _ap2) = mock_activity().await;
    let err = controller
        .open_lease_with_clock(
            &me,
            lease_req(access("p-second", 8), now, scene2, activity2),
            (|_| PromptOutcome::Denied, || now + TTL),
        )
        .expect_err("denied after lease ttl");
    assert_eq!(
        (
            err,
            controller.revocation(),
            controller.active_lease_count(),
            controller.revoked_leases.contains(&existing),
            controller
                .check_lease(&me, existing, now)
                .expect_err("prior lease revoked"),
        ),
        (
            ErrorCode::Revoked,
            Some(Revocation::Timeout),
            0,
            true,
            ErrorCode::Revoked,
        )
    );
}

#[test]
fn validate_scene_endpoint_rejects_traversal_symlink_parent_and_non_private_parent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let real_dir = dir.path().join("real");
    std::fs::create_dir(&real_dir).expect("create real dir");
    std::fs::set_permissions(&real_dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let control = real_dir.join("control.sock");
    let scene_sock = scene_path(&control);
    let _scene_listener = StdUnixListener::bind(&scene_sock).expect("scene sock");
    assert_eq!(
        validate_scene_endpoint(SceneEndpoint {
            control_socket: &control,
            candidate: &scene_sock,
        }),
        Ok(scene_sock.clone())
    );

    let dot_control = real_dir.join(".").join("control.sock");
    let dot_scene = scene_path(&dot_control);
    let parent_control = real_dir.join("..").join("real").join("control.sock");
    let parent_scene = scene_path(&parent_control);
    for (ctrl, cand) in [
        (dot_control.as_path(), scene_sock.as_path()),
        (control.as_path(), dot_scene.as_path()),
        (parent_control.as_path(), scene_sock.as_path()),
        (control.as_path(), parent_scene.as_path()),
    ] {
        assert_endpoint_denied(ctrl, cand);
    }

    let link_dir = dir.path().join("link");
    std::os::unix::fs::symlink(&real_dir, &link_dir).expect("symlink dir");
    let link_control = link_dir.join("control.sock");
    let link_scene = scene_path(&link_control);
    assert_endpoint_denied(&link_control, &link_scene);

    std::fs::set_permissions(&real_dir, std::fs::Permissions::from_mode(0o755)).expect("chmod 755");
    assert_endpoint_denied(&control, &scene_sock);
    std::fs::set_permissions(&real_dir, std::fs::Permissions::from_mode(0o750)).expect("chmod 750");
    assert_endpoint_denied(&control, &scene_sock);
}

#[test]
fn scene_baseline_checks_structural_revision_and_revoked_ids_evict_fifo() {
    let mut panel = panel_scene(1, 2, 3);
    let baseline = SceneBaseline::from_snapshot(SceneSnapshot::Panel(panel)).expect("baseline");
    assert!(baseline.matches(SceneSnapshot::Panel(panel)));
    panel.structural_revision += 1;
    assert!(!baseline.matches(SceneSnapshot::Panel(panel)));

    let now = Instant::now();
    let me = caller("live-fifo");
    let mut controller = LiveAuthController::new(me, now + TTL).expect("controller");
    for i in 1..=(MAX_REVOKED_IDS as u64 + 5) {
        controller.remember_revoked(LeaseId(i));
    }
    assert_eq!(controller.revoked_leases.len(), MAX_REVOKED_IDS);
    for old in 1..=5 {
        assert!(!controller.revoked_leases.contains(&LeaseId(old)));
    }
    for recent in 6..=(MAX_REVOKED_IDS as u64 + 5) {
        assert!(controller.revoked_leases.contains(&LeaseId(recent)));
    }
    controller.remember_revoked(LeaseId(MAX_REVOKED_IDS as u64 + 5));
    assert!(controller.revoked_leases.contains(&LeaseId(6)));
}
