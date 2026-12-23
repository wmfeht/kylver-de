// SPDX-License-Identifier: MIT

use std::num::{NonZeroU32, NonZeroU64};
use std::time::Duration;

use kylver_protocol::automation::{Isolation, read_frame};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use super::*;
use crate::grants::{Grants, Revocation};

const TTL: Duration = Duration::from_secs(5);

fn scene() -> WindowScene {
    WindowScene {
        scope: InspectWindow {
            version: VERSION,
            grant: NonZeroU64::MIN,
            window: 83,
        },
        structural_revision: 23,
        output_id: 9,
        output_epoch: 12,
        bounds_logical: [-24, 8, 1280, 720],
        scale_120: 150,
        focused: true,
        keyboard_owner: true,
        pointer_target: true,
        blocking_modal: true,
    }
}

async fn observe(event: Event) -> (Option<WindowInspection>, UnixStream) {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("scene");
    let listener = UnixListener::bind(&path).expect("listener");
    let executable = std::env::current_exe().expect("test binary");
    let trusted = TrustedExecutable::sibling("kylver", Some(&executable)).expect("trusted");
    let connect = WindowInspection::open(&path, trusted, scene().scope, Instant::now() + TTL);
    let serve = async {
        let (mut peer, _) = listener.accept().await.expect("connection");
        let mut bytes = Vec::new();
        BufReader::new(&mut peer)
            .read_until(b'\n', &mut bytes)
            .await
            .expect("request");
        assert_eq!(
            read_frame(&mut bytes.as_slice(), FRAME_BYTES).expect("scope"),
            Some(scene().scope)
        );
        bytes.clear();
        write_frame(&mut bytes, &event, FRAME_BYTES).expect("event");
        peer.write_all(&bytes).await.expect("response");
        peer
    };
    tokio::join!(connect, serve)
}

struct Session {
    inspection: WindowInspection,
    refs: References,
    caller: Caller,
    deadline: Instant,
}

impl Session {
    async fn new(scene: WindowScene, uses: u16) -> (Self, UnixStream) {
        let (inspection, peer) = observe(Event::Window(scene)).await;
        let caller = Caller {
            uid: 1000,
            pid: NonZeroU32::MIN,
            process_generation: 1,
            session: "session".into(),
            isolation: Isolation::Sandboxed,
        };
        let deadline = Instant::now() + TTL;
        let refs = References::new(Grants::new(caller.clone(), deadline).expect("grants"));
        let mut session = Self {
            inspection: inspection.expect("window"),
            refs,
            caller,
            deadline,
        };
        if uses > 0 {
            session.approve(uses);
        }
        (session, peer)
    }

    fn approve(&mut self, uses: u16) {
        let now = Instant::now();
        let consent = self
            .refs
            .request(
                &self.caller,
                self.inspection.access(),
                uses,
                self.deadline,
                now,
            )
            .expect("request");
        self.refs
            .decide(&self.caller, consent, true, now)
            .expect("approve");
    }

    fn snapshot(&self) -> Value {
        json!({"op":"desktop.snapshot","scope":self.inspection.surface()})
    }

    async fn query(&mut self, mut fields: Value) -> Result<Value, ErrorCode> {
        fields["id"] = json!(1);
        let request = serde_json::from_value(fields).expect("request");
        let reply = self
            .inspection
            .query(&mut self.refs, &self.caller, request)
            .await?;
        Ok(Value::Object(reply.fields))
    }
}

#[tokio::test]
async fn rejects_invalid_observations_and_mismatched_scopes() {
    for modify in [
        |s: &mut WindowScene| s.scope.version += 1,
        |s: &mut WindowScene| s.scope.grant = NonZeroU64::MAX,
        |s: &mut WindowScene| s.scope.window += 1,
        |s: &mut WindowScene| s.structural_revision = 0,
        |s: &mut WindowScene| s.bounds_logical[2] = -1,
        |s: &mut WindowScene| s.bounds_logical[3] = 0,
        |s: &mut WindowScene| s.scale_120 = 0,
    ] {
        let mut invalid = scene();
        modify(&mut invalid);
        assert!(observe(Event::Window(invalid)).await.0.is_none());
    }
    assert!(observe(Event::Revoked).await.0.is_none());
}

#[tokio::test]
async fn snapshot_only_exposes_one_opaque_window_and_its_routing() {
    let (mut s, _peer) = Session::new(scene(), 3).await;
    let snapshot = s.query(s.snapshot()).await.expect("snapshot");
    let surface = s.inspection.surface();
    let window = snapshot["window"].as_str().expect("window");
    let cursor = snapshot["cursor"].as_u64().expect("cursor");
    assert!(window.starts_with('w') && window != "w83");
    assert!(surface.starts_with('s') && surface != "s83");
    let target = json!({"kind":"window","ref":window,"surface":surface});
    assert_eq!(
        snapshot,
        json!({
            "surface":surface, "cursor":cursor, "structural_revision":23,
            "bounds_logical":[-24,8,1280,720], "scale_120":150, "window":window,
            "focused_window":window, "keyboard_owner":target, "pointer_target":target,
            "blocking_modal":{"ref":window,"protected":false}, "selected_item":null,
        })
    );
    let unchanged =
        json!({"surface":surface, "cursor":cursor, "structural_revision":23, "unchanged":true});
    assert_eq!(s.query(s.snapshot()).await, Ok(snapshot));
    let mut delta = s.snapshot();
    delta["changes_since"] = json!(cursor);
    assert_eq!(s.query(delta).await, Ok(unchanged));
    assert_eq!(s.query(s.snapshot()).await, Err(ErrorCode::Denied));
}

#[tokio::test]
async fn hides_unowned_routing_independently() {
    let scene = WindowScene {
        focused: false,
        keyboard_owner: false,
        blocking_modal: false,
        ..scene()
    };
    let (mut s, _peer) = Session::new(scene, 1).await;
    let snapshot = s.query(s.snapshot()).await.expect("snapshot");
    for key in ["focused_window", "keyboard_owner", "blocking_modal"] {
        assert_eq!(snapshot.get(key), Some(&Value::Null));
    }
    assert_eq!(snapshot["pointer_target"]["ref"], snapshot["window"]);
}

#[tokio::test]
async fn requires_an_exact_surface_and_spends_one_use_per_decoded_request() {
    let (mut s, _peer) = Session::new(scene(), 4).await;
    for args in [
        json!({"op":"desktop.snapshot"}),
        json!({"op":"desktop.snapshot","scope":"audio.default_output"}),
        json!({"op":"desktop.snapshot","scope":"different"}),
    ] {
        assert_eq!(s.query(args).await, Err(ErrorCode::Denied));
    }
    let inspect = json!({"op":"ui.inspect","scope":s.inspection.surface()});
    assert_eq!(s.query(inspect).await, Err(ErrorCode::Unsupported));
    assert_eq!(s.query(s.snapshot()).await, Err(ErrorCode::Denied));
}

#[tokio::test]
async fn rejects_unissued_and_foreign_cursors() {
    let (mut s, _peer) = Session::new(scene(), 3).await;
    let (mut other, _other_peer) = Session::new(scene(), 1).await;
    let foreign = other.query(other.snapshot()).await.expect("other window");
    let mut delta = s.snapshot();
    delta["changes_since"] = foreign["cursor"].clone();
    assert_eq!(s.query(delta.clone()).await, Err(ErrorCode::CursorExpired));
    let snapshot = s.query(s.snapshot()).await.expect("window");
    assert_ne!(snapshot["surface"], foreign["surface"]);
    assert_ne!(snapshot["window"], foreign["window"]);
    assert_eq!(s.query(delta).await, Err(ErrorCode::CursorExpired));
}

#[tokio::test]
async fn pins_the_first_permit_and_rejects_other_callers_and_replacement_grants() {
    let (mut s, _peer) = Session::new(scene(), 0).await;
    assert_eq!(s.query(s.snapshot()).await, Err(ErrorCode::Denied));
    s.approve(2);
    s.caller.process_generation += 1;
    assert_eq!(s.query(s.snapshot()).await, Err(ErrorCode::Denied));
    s.caller.process_generation -= 1;
    s.query(s.snapshot()).await.expect("permitted");
    s.approve(2);
    assert_eq!(s.query(s.snapshot()).await, Err(ErrorCode::Denied));
    assert!(matches!(
        s.refs
            .acquire(&s.caller, &s.inspection.access(), Instant::now()),
        Err(ErrorCode::Denied)
    ));
}

#[tokio::test]
async fn rejects_revoked_grants_and_retires_access_on_a_stale_watch() {
    let (mut s, _peer) = Session::new(scene(), 2).await;
    s.refs.revoke(Revocation::Stop);
    assert_eq!(s.query(s.snapshot()).await, Err(ErrorCode::Revoked));

    for disconnect in [true, false] {
        let (mut s, mut peer) = Session::new(scene(), 3).await;
        let snapshot = s.query(s.snapshot()).await.expect("snapshot");
        if disconnect {
            drop(peer);
        } else {
            peer.write_all(b"x").await.expect("unexpected update");
        }
        let mut delta = s.snapshot();
        delta["changes_since"] = snapshot["cursor"].clone();
        assert_eq!(s.query(delta).await, Err(ErrorCode::Revoked));
        assert_eq!(s.query(s.snapshot()).await, Err(ErrorCode::Denied));
    }
}

#[tokio::test]
async fn verifies_the_compositor_before_sending_the_window_scope() {
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("scene");
    let listener = UnixListener::bind(&path).expect("listener");
    let other = tempfile::NamedTempFile::new().expect("other executable");
    let trusted = TrustedExecutable::sibling("kylver", Some(other.path())).expect("identity");
    let connect = WindowInspection::open(&path, trusted, scene().scope, Instant::now() + TTL);
    let serve = async {
        let (peer, _) = listener.accept().await.expect("peer");
        let mut request = Vec::new();
        BufReader::new(peer)
            .read_until(b'\n', &mut request)
            .await
            .expect("read");
        assert!(request.is_empty());
    };
    let (inspection, ()) = tokio::join!(connect, serve);
    assert!(inspection.is_none());
}
