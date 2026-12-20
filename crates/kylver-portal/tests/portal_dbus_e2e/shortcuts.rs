// SPDX-License-Identifier: MIT

use super::*;

struct RecordingShortcutsBridge {
    events: Arc<Mutex<Vec<String>>>,
}

impl GlobalShortcutsBridge for RecordingShortcutsBridge {
    fn on_shortcuts_bound(
        &self,
        session_handle: &str,
        app_id: &str,
        shortcuts: &[ShortcutDescriptor],
    ) {
        let ids: Vec<&str> = shortcuts.iter().map(|s| s.id.as_str()).collect();
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(format!("bind:{session_handle}:{app_id}:{}", ids.join(",")));
    }

    fn on_session_closed(&self, session_handle: &str, app_id: &str) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(format!("unbind:{session_handle}:{app_id}"));
    }
}

pub(super) async fn run(bus: &PrivateDbusDaemon) {
    let portal_conn = bus.connect().await;
    let requests = RequestRegistry::new();
    let sessions = SessionRegistry::new();
    let bridge_events = Arc::new(Mutex::new(Vec::new()));
    let gs_backend = GlobalShortcutsBackend::with_bridge(
        requests,
        sessions.clone(),
        Arc::new(RecordingShortcutsBridge {
            events: Arc::clone(&bridge_events),
        }),
    );

    gs_backend
        .register(&portal_conn)
        .await
        .expect("register GlobalShortcutsBackend");
    claim_name(&portal_conn, PORTAL_BUS_NAME).await;
    let session_watcher = sessions.spawn_owner_disconnect_watcher(portal_conn.clone());

    let client_conn = bus.connect().await;
    let gs_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_GLOBAL_SHORTCUTS_INTERFACE,
    )
    .await;

    let mut changed_stream = gs_proxy
        .receive_signal("ShortcutsChanged")
        .await
        .expect("subscribe ShortcutsChanged");
    let mut activated_stream = gs_proxy
        .receive_signal("Activated")
        .await
        .expect("subscribe Activated");
    let mut deactivated_stream = gs_proxy
        .receive_signal("Deactivated")
        .await
        .expect("subscribe Deactivated");

    let sess = bind_mute(&gs_proxy).await;
    check_binding(&gs_proxy, &sess, &mut changed_stream).await;
    check_activation_cycle(
        &gs_backend,
        &portal_conn,
        &sess,
        (&mut activated_stream, &mut deactivated_stream),
    )
    .await;
    close_session(&client_conn, &sess, &gs_backend, &bridge_events).await;
    session_watcher.shutdown().await;
}

async fn bind_mute(gs_proxy: &Proxy<'static>) -> OwnedObjectPath {
    let sess =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/gs/s1").expect("sess");
    let req_create =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/gs/c1").expect("c1");
    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();
    let (create_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call(
            "CreateSession",
            &(
                req_create,
                sess.clone(),
                "com.discordapp.Discord",
                &empty_opts,
            ),
        ),
    )
    .await
    .expect("CreateSession timeout")
    .expect("CreateSession RPC");
    assert_eq!(create_code, PORTAL_RESPONSE_SUCCESS);

    let mut mute_props = HashMap::new();
    mute_props.insert(
        "description".to_owned(),
        OwnedValue::from(Str::from("Toggle Mute")),
    );
    mute_props.insert(
        "preferred_trigger".to_owned(),
        OwnedValue::from(Str::from("CTRL+ALT+m")),
    );
    let req_bind =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/gs/b1").expect("b1");
    let (bind_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call(
            "BindShortcuts",
            &(
                req_bind,
                sess.clone(),
                vec![("toggle-mute".to_owned(), mute_props)],
                "",
                &empty_opts,
            ),
        ),
    )
    .await
    .expect("BindShortcuts timeout")
    .expect("BindShortcuts RPC");
    assert_eq!(bind_code, PORTAL_RESPONSE_SUCCESS);
    sess
}

async fn check_binding(
    gs_proxy: &Proxy<'static>,
    sess: &OwnedObjectPath,
    changed_stream: &mut zbus::proxy::SignalStream<'_>,
) {
    let changed_msg = timeout(RPC_TIMEOUT, changed_stream.next())
        .await
        .expect("ShortcutsChanged timeout")
        .expect("ShortcutsChanged message");
    type WireShortcutList = Vec<(String, HashMap<String, OwnedValue>)>;
    let (sig_sess, sig_shortcuts): (OwnedObjectPath, WireShortcutList) = changed_msg
        .body()
        .deserialize()
        .expect("deserialize ShortcutsChanged");
    assert_eq!(&sig_sess, sess);
    assert_eq!(sig_shortcuts.len(), 1);
    assert_eq!(sig_shortcuts[0].0, "toggle-mute");

    let req_list =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/gs/l1").expect("l1");
    let (list_code, list_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call("ListShortcuts", &(req_list, sess.clone())),
    )
    .await
    .expect("ListShortcuts timeout")
    .expect("ListShortcuts RPC");
    assert_eq!(list_code, PORTAL_RESPONSE_SUCCESS);
    let listed: Vec<(String, HashMap<String, OwnedValue>)> = list_res
        .get("shortcuts")
        .expect("shortcuts key")
        .clone()
        .try_into()
        .expect("decode listed shortcuts");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "toggle-mute");
}

async fn check_activation_cycle(
    gs_backend: &GlobalShortcutsBackend,
    portal_conn: &Connection,
    sess: &OwnedObjectPath,
    (activated_stream, deactivated_stream): (
        &mut zbus::proxy::SignalStream<'_>,
        &mut zbus::proxy::SignalStream<'_>,
    ),
) {
    // Verify Activated & Deactivated signals flow cleanly over D-Bus.
    gs_backend
        .emit_activated(
            portal_conn,
            sess.clone(),
            "toggle-mute",
            12_345,
            HashMap::new(),
        )
        .await
        .expect("emit Activated");
    let act_msg = timeout(RPC_TIMEOUT, activated_stream.next())
        .await
        .expect("Activated timeout")
        .expect("Activated message");
    let (act_sess, act_id, act_ts, _): (OwnedObjectPath, String, u64, HashMap<String, Value<'_>>) =
        act_msg.body().deserialize().expect("deserialize Activated");
    assert_eq!(&act_sess, sess);
    assert_eq!(act_id, "toggle-mute");
    assert_eq!(act_ts, 12_345);

    gs_backend
        .emit_deactivated(
            portal_conn,
            sess.clone(),
            "toggle-mute",
            12_400,
            HashMap::new(),
        )
        .await
        .expect("emit Deactivated");
    let deact_msg = timeout(RPC_TIMEOUT, deactivated_stream.next())
        .await
        .expect("Deactivated timeout")
        .expect("Deactivated message");
    let (deact_sess, deact_id, deact_ts, _): (
        OwnedObjectPath,
        String,
        u64,
        HashMap<String, Value<'_>>,
    ) = deact_msg
        .body()
        .deserialize()
        .expect("deserialize Deactivated");
    assert_eq!(&deact_sess, sess);
    assert_eq!(deact_id, "toggle-mute");
    assert_eq!(deact_ts, 12_400);
}

async fn close_session(
    client_conn: &Connection,
    sess: &OwnedObjectPath,
    gs_backend: &GlobalShortcutsBackend,
    bridge_events: &Mutex<Vec<String>>,
) {
    // Close session via D-Bus Session.Close() and confirm bridge unbind fired.
    let sess_proxy = session_proxy(client_conn, sess).await;
    let (): () = timeout(RPC_TIMEOUT, sess_proxy.call("Close", &()))
        .await
        .expect("Session.Close timeout")
        .expect("Session.Close RPC");

    assert_eq!(gs_backend.active_session_count(), 0);
    let recorded = bridge_events
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(
        recorded,
        vec![
            format!("bind:{sess}:com.discordapp.Discord:toggle-mute"),
            format!("unbind:{sess}:com.discordapp.Discord"),
        ]
    );
}
