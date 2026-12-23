// SPDX-License-Identifier: MIT

use std::{num::NonZeroU32, time::Instant};

use kylver_broker::{
    grants::{Caller, Grants},
    references::References,
    window::WindowInspection,
};
use kylver_core::WindowId;
use kylver_protocol::{
    automation::{ErrorCode, Isolation},
    ipc::broker::{
        TrustedExecutable,
        scene::{InspectWindow, VERSION, path},
    },
};
use serde_json::{Value, json};
use smithay::{
    backend::input::KeyState, input::pointer::MotionEvent, reexports::wayland_server::Display,
    utils::SERIAL_COUNTER,
};
use wayland_client::{Connection, EventQueue};

use super::super::hdr::{HdrShellClient, MappedApp, map_wayland_toplevel};
use super::*;
use crate::focus::FocusTarget;

const TTL: Duration = Duration::from_secs(5);

struct Scene {
    _dir: tempfile::TempDir,
    server: IpcServer,
    state: KylverState,
    display: Display<KylverState>,
    shell: (Connection, EventQueue<HdrShellClient>, HdrShellClient),
    scope: InspectWindow,
}

fn settle(state: &mut KylverState) {
    let now = state.last_tick;
    for frame in 1..=120 {
        state.tick_animations_at(now + Duration::from_millis(16 * frame));
    }
}

impl Scene {
    fn new() -> (Self, MappedApp) {
        let (dir, mut display, mut state, ..) = make_hdr_state("broker-window");
        let server = trusted_server(dir.path());
        let shell = connect_client(&mut display, &mut state, 14);
        let app = map_wayland_toplevel(&mut display, &mut state, "fixture.private", "Secret title");
        state.dispatch(Action::FocusWindow { id: app.window_id });
        settle(&mut state);
        let scope = InspectWindow {
            version: VERSION,
            grant: 1_654_987_321_456_987_123_u64.try_into().expect("nonzero"),
            window: app.window_id.0,
        };
        let scene = Self {
            _dir: dir,
            server,
            state,
            display,
            shell,
            scope,
        };
        (scene, app)
    }

    fn launcher(&mut self) -> FocusTarget {
        let (conn, queue, client) = &mut self.shell;
        let panel = mount_panel(
            client,
            &queue.handle(),
            "private-launcher",
            PanelRole::Launcher,
            PanelLayer::Overlay,
        );
        panel.set_geometry(800, 300, 320, 240);
        panel.set_visible(1);
        pump(
            (&mut self.display, &mut self.state),
            (conn, queue, client),
            4,
        );
        let launcher = self
            .state
            .shell
            .panels()
            .find(|p| p.panel_key == "private-launcher")
            .expect("launcher");
        FocusTarget::ShellPanel(launcher.surface.clone())
    }

    fn target(&self) -> FocusTarget {
        let window = &self.state.windows[&WindowId(self.scope.window)];
        FocusTarget::Wayland(window.wl_surface().expect("native surface"))
    }

    fn keyboard(&mut self, target: FocusTarget) {
        self.state.keyboard.clone().set_focus(
            &mut self.state,
            Some(target),
            SERIAL_COUNTER.next_serial(),
        );
    }

    fn pointer(&mut self, target: FocusTarget) {
        let pointer = self.state.pointer.clone();
        pointer.motion(
            &mut self.state,
            Some((target, (0., 0.).into())),
            &MotionEvent {
                location: (220., 340.).into(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 10,
            },
        );
        pointer.frame(&mut self.state);
    }

    async fn open(&mut self) -> Option<WindowInspection> {
        let binary = env::current_exe().expect("test binary");
        let compositor = TrustedExecutable::sibling("kylver", Some(&binary)).expect("compositor");
        let socket = path(self.server.socket_path());
        let open = WindowInspection::open(&socket, compositor, self.scope, Instant::now() + TTL);
        tokio::pin!(open);
        loop {
            tokio::select! {
                biased;
                result = &mut open => return result,
                () = tokio::task::yield_now() => { self.server.poll(&mut self.state); }
            }
        }
    }

    async fn authorize(&mut self) -> Session {
        self.server
            .grant_window_for_test(&self.state, self.scope, Instant::now() + TTL);
        let window = self.open().await.expect("authorized native window");
        Session::new(window)
    }

    async fn assert_revoked(&mut self, session: &mut Session) {
        self.server.poll(&mut self.state);
        assert_eq!(session.snapshot().await, Err(ErrorCode::Revoked));
        assert_eq!(session.snapshot().await, Err(ErrorCode::Denied));
        assert!(self.open().await.is_none());
    }
}

struct Session {
    caller: Caller,
    refs: References,
    window: WindowInspection,
}

impl Session {
    fn new(window: WindowInspection) -> Self {
        let caller = Caller {
            uid: 1000,
            pid: NonZeroU32::MIN,
            process_generation: 1,
            session: "offline-window".into(),
            isolation: Isolation::Sandboxed,
        };
        let now = Instant::now();
        let deadline = now + TTL;
        let mut refs = References::new(Grants::new(caller.clone(), deadline).expect("grants"));
        let consent = refs
            .request(&caller, window.access(), 8, deadline, now)
            .expect("request");
        refs.decide(&caller, consent, true, now)
            .expect("test grant");
        Self {
            caller,
            refs,
            window,
        }
    }

    async fn query(&mut self, request: Value) -> Result<Value, ErrorCode> {
        let request = serde_json::from_value(request).expect("request");
        let reply = self
            .window
            .query(&mut self.refs, &self.caller, request)
            .await?;
        assert!(reply.ok);
        Ok(Value::Object(reply.fields))
    }

    async fn snapshot(&mut self) -> Result<Value, ErrorCode> {
        self.query(json!({"id":3,"op":"desktop.snapshot","scope":self.window.surface()}))
            .await
    }
}

#[tokio::test]
async fn broker_window_redacts_launcher_keyboard_while_pointer_and_focus_stay_on_window() {
    let (mut scene, app) = Scene::new();
    let launcher = scene.launcher();
    scene.keyboard(launcher.clone());
    scene.pointer(scene.target());
    assert_eq!(scene.state.core.focused_window(), Some(app.window_id));
    let mut session = scene.authorize().await;
    let fields = session.snapshot().await.expect("snapshot");
    let surface = session.window.surface();
    let window = fields["window"].as_str().expect("opaque window");
    assert!(window.starts_with('w'));
    assert_ne!(window, format!("w{}", app.window_id.0));
    assert_ne!(window, surface);
    assert!(fields["cursor"].is_u64());
    let bounds = fields["bounds_logical"].as_array().expect("bounds");
    assert_eq!(bounds.len(), 4);
    assert!(bounds[2].as_u64().is_some_and(|w| w > 0));
    assert!(bounds[3].as_u64().is_some_and(|h| h > 0));
    assert_eq!(
        fields,
        json!({
            "surface": surface, "cursor": fields["cursor"], "bounds_logical": bounds, "scale_120": 120,
            "structural_revision": scene.state.structural_revision,
            "window": window, "focused_window": window, "keyboard_owner": null,
            "pointer_target": {"kind":"window","ref":window,"surface":surface},
            "blocking_modal": null, "selected_item": null,
        })
    );
    let text = fields.to_string();
    for secret in [
        "fixture.private",
        "Secret title",
        "private-launcher",
        "1654987321456987123",
    ] {
        assert!(!text.contains(secret));
    }
    scene.pointer(launcher);
    scene.assert_revoked(&mut session).await;
}

async fn check_focused(session: &mut Session, modal: bool) {
    let fields = session.snapshot().await.expect("focused snapshot");
    let window = fields["window"].as_str().expect("window");
    assert_eq!(fields["focused_window"], window);
    assert_eq!(
        fields["keyboard_owner"],
        json!({"kind":"window", "ref":window, "surface":session.window.surface()})
    );
    let expected = if modal {
        json!({"ref":window,"protected":false})
    } else {
        Value::Null
    };
    assert_eq!(fields.get("blocking_modal"), Some(&expected));
    let text = fields.to_string();
    for secret in ["Private dialog", "Secret title", "fixture.private"] {
        assert!(!text.contains(secret));
    }
}

#[tokio::test]
async fn broker_window_parent_snapshot_redacts_the_focused_xdg_dialog() {
    let (mut scene, mut app) = Scene::new();
    let _modal = app.open_modal((&mut scene.display, &mut scene.state));
    settle(&mut scene.state);
    let child = scene
        .state
        .topmost_modal_descendant(app.window_id)
        .expect("modal child");
    assert_eq!(scene.state.core.focused_window(), Some(child));
    let mut session = scene.authorize().await;
    let fields = session.snapshot().await.expect("parent snapshot");
    assert!(fields["window"].is_string());
    for field in ["focused_window", "keyboard_owner", "blocking_modal"] {
        assert_eq!(fields.get(field), Some(&Value::Null), "{field}");
    }
    assert!(!fields.to_string().contains("Private dialog"));
}

#[tokio::test]
async fn broker_window_xdg_dialog_requires_separate_grants_on_open_and_close() {
    let (mut scene, mut app) = Scene::new();
    let mut parent = scene.authorize().await;
    check_focused(&mut parent, false).await;

    let modal = app.open_modal((&mut scene.display, &mut scene.state));
    settle(&mut scene.state);
    let child = scene
        .state
        .topmost_modal_descendant(app.window_id)
        .expect("modal child");
    assert_eq!(scene.state.core.focused_window(), Some(child));
    scene.assert_revoked(&mut parent).await;
    scene.scope.window = child.0;
    assert!(scene.open().await.is_none());
    let mut dialog = scene.authorize().await;
    check_focused(&mut dialog, true).await;

    app.close_modal((&mut scene.display, &mut scene.state), modal);
    settle(&mut scene.state);
    assert!(!scene.state.windows.contains_key(&child));
    assert_eq!(scene.state.core.focused_window(), Some(app.window_id));
    scene.assert_revoked(&mut dialog).await;
    scene.scope.window = app.window_id.0;
    assert!(scene.open().await.is_none());
    assert_eq!(parent.snapshot().await, Err(ErrorCode::Denied));
    let mut restored = scene.authorize().await;
    check_focused(&mut restored, false).await;
}

#[tokio::test]
async fn broker_window_modal_owns_keyboard_but_not_pointer() {
    let (mut scene, app) = Scene::new();
    let launcher = scene.launcher();
    scene.state.modal_windows.insert(app.window_id);
    scene.keyboard(scene.target());
    scene.pointer(launcher);
    let mut session = scene.authorize().await;
    let fields = session.snapshot().await.expect("snapshot");
    let window = &fields["window"];
    assert_eq!(
        fields["keyboard_owner"],
        json!({"kind":"window","ref":window,"surface":session.window.surface()})
    );
    assert_eq!(
        fields["blocking_modal"],
        json!({"ref":window,"protected":false})
    );
    assert_eq!(fields.get("pointer_target"), Some(&Value::Null));
}

#[tokio::test]
async fn broker_window_requires_grant_and_rejects_reuse_and_unscoped_queries() {
    let (mut scene, _app) = Scene::new();
    assert!(scene.open().await.is_none());
    let mut session = scene.authorize().await;
    let wrong_scope = json!({"id":1,"op":"desktop.snapshot","scope":"other"});
    assert_eq!(session.query(wrong_scope).await, Err(ErrorCode::Denied));
    let inspect = json!({"id":2,"op":"ui.inspect","scope":session.window.surface()});
    assert_eq!(session.query(inspect).await, Err(ErrorCode::Unsupported));
    session.snapshot().await.expect("scoped snapshot");
    drop(session);
    scene.server.poll(&mut scene.state);
    assert!(scene.open().await.is_none());
}

#[tokio::test]
async fn broker_window_stop_revokes_inspection() {
    let (mut scene, _app) = Scene::new();
    let mut session = scene.authorize().await;
    session.snapshot().await.expect("live");
    for code in [125_u32, 1] {
        scene.server.intercept_broker_key(
            &scene.state,
            (code + 8).into(),
            KeyState::Pressed,
            || "keyboard".to_owned(),
        );
    }
    scene.assert_revoked(&mut session).await;
}

#[tokio::test]
async fn broker_window_lock_revokes_inspection() {
    let (mut scene, _app) = Scene::new();
    let mut session = scene.authorize().await;
    session.snapshot().await.expect("live");
    scene.state.dispatch(Action::LockSession);
    scene.assert_revoked(&mut session).await;
}

#[tokio::test]
async fn broker_window_disconnect_revokes_inspection() {
    let (mut scene, app) = Scene::new();
    let mut session = scene.authorize().await;
    session.snapshot().await.expect("live");
    let id = app.window_id;
    drop(app);
    scene
        .display
        .dispatch_clients(&mut scene.state)
        .expect("disconnect");
    assert!(!scene.state.windows.contains_key(&id));
    scene.assert_revoked(&mut session).await;
}

impl Scene {
    async fn hover_stop(&mut self) -> Session {
        self.pointer(self.target());
        let mut session = self.authorize().await;
        let fields = session.snapshot().await.expect("live");
        assert_eq!(fields["pointer_target"]["ref"], fields["window"]);
        let epoch = self.state.broker_badge_epoch().expect("badge");
        self.state.record_broker_badge_frames(|_| Some(epoch));
        assert!(self.state.broker_badge_presented());
        let output = self.state.primary_output().expect("output");
        let rect = output.logical_rect;
        let badge = self
            .state
            .broker_badge_rect(output.id, [rect.width, rect.height]);
        let center = (
            f64::from(rect.x + badge.x + badge.width * 0.5),
            f64::from(rect.y + badge.y + badge.height * 0.5),
        );
        self.state.apply_pointer_motion(center.into(), 20);
        assert!(
            self.state
                .broker_badge_contains(self.state.pointer_location)
        );
        assert!(self.state.pointer.current_focus().is_none());
        self.server.poll(&mut self.state);
        session
    }

    fn primary(&mut self, button: smithay::backend::input::ButtonState) -> bool {
        self.server
            .intercept_broker_primary(&self.state, button, || "mouse".into())
    }
}

#[tokio::test]
async fn broker_window_hover_stop_revokes_data_but_consumes_the_full_click() {
    use smithay::backend::input::ButtonState::{Pressed, Released};

    let (mut scene, _app) = Scene::new();
    let mut session = scene.hover_stop().await;
    scene.assert_revoked(&mut session).await;
    assert!(scene.state.broker_badge_presented());
    assert!(scene.primary(Pressed));
    scene.server.poll(&mut scene.state);
    assert!(!scene.state.broker_activity);
    assert!(scene.primary(Released));
    assert!(!scene.primary(Pressed));
    assert!(!scene.primary(Released));
}

#[tokio::test]
async fn broker_window_hover_stop_clears_on_leave_lock_or_suspension() {
    use smithay::backend::input::ButtonState::Pressed;

    for event in ["leave", "lock", "presentation", "suspend"] {
        let (mut scene, _app) = Scene::new();
        let _session = scene.hover_stop().await;
        assert!(scene.state.broker_badge_presented());
        match event {
            "leave" => scene.state.apply_pointer_motion((220., 340.).into(), 30),
            "presentation" => scene.state.record_broker_badge_frames(|_| None),
            "lock" => {
                scene.state.dispatch(Action::LockSession);
            }
            _ => scene.server.suspend_broker(&scene.state),
        }
        scene.server.poll(&mut scene.state);
        assert!(!scene.state.broker_activity);
        assert!(!scene.primary(Pressed));
    }
}
