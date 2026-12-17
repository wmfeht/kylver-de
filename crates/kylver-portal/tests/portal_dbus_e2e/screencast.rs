// SPDX-License-Identifier: MIT

use super::*;

const APP_ID: &str = "com.obsproject.Studio";
type Options = HashMap<String, OwnedValue>;

struct Picker {
    calls_count: Arc<AtomicUsize>,
    calls: mpsc::UnboundedReceiver<IncomingPickerCall>,
    cancellations: mpsc::UnboundedReceiver<String>,
}

pub(super) async fn run(tmp: &IsolatedTempDir, bus: &PrivateDbusDaemon) {
    // 1. Export org.kylver.Shell.PortalPicker on a dedicated shell connection.
    let shell_conn = bus.connect().await;
    let mut picker = export_picker(&shell_conn).await;

    // 2. Register real ScreenCastBackend + real DbusPickerClient + on-disk RestoreTokenStore.
    let portal_conn = bus.connect().await;
    let requests = RequestRegistry::new();
    let sessions = SessionRegistry::new();
    let media = Arc::new(MockMediaBackend::sample());
    let restore_store_path = tmp
        .state_dir
        .join("kylver")
        .join("portal-restore-tokens.json");
    let restore_store =
        RestoreTokenStore::load_from_path(restore_store_path.clone(), current_unix_ms());
    let thumb_root = tmp.runtime_dir.join("kylver-portal-thumbs");

    let screencast = ScreenCastBackend::with_components(
        requests.clone(),
        sessions.clone(),
        restore_store,
        Arc::clone(&media) as Arc<dyn ScreenCastMediaBackend>,
        Arc::new(DbusPickerClient::new(portal_conn.clone())),
    )
    .with_thumbnail_root(thumb_root.clone());

    screencast
        .register(&portal_conn)
        .await
        .expect("register ScreenCastBackend");
    claim_name(&portal_conn, PORTAL_BUS_NAME).await;
    let session_watcher = sessions.spawn_owner_disconnect_watcher(portal_conn.clone());

    // 3. Connect portal client and verify ScreenCast v5 properties.
    let client_conn = bus.connect().await;
    let sc_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_SCREENCAST_INTERFACE,
    )
    .await;

    check_properties(&sc_proxy).await;
    let (sess1, empty_opts) = select_first_session(&sc_proxy).await;
    cancel_first_start(&sc_proxy, &sess1, empty_opts, &mut picker).await;
    // 6. Retry Start on same session -> user CONFIRMS monitor:DP-1 with persist = true.
    let sess1_proxy = session_proxy(&client_conn, &sess1).await;
    let mut sess1_closed_stream = sess1_proxy
        .receive_signal("Closed")
        .await
        .expect("subscribe Session.Closed");

    let start_res = confirm_monitor(&sc_proxy, &sess1, &mut picker).await;
    let token_1 = check_persistence(&start_res, &restore_store_path);
    // 7. Trigger compositor target-closed -> Session.Closed signal emitted over private bus.
    media.trigger_last_target_closed();
    let closed_msg = timeout(RPC_TIMEOUT, sess1_closed_stream.next())
        .await
        .expect("Session.Closed signal timeout")
        .expect("Session.Closed message");
    let _closed_details: HashMap<String, OwnedValue> = closed_msg
        .body()
        .deserialize()
        .expect("deserialize Session.Closed");
    assert_eq!(media.stopped_count.load(Ordering::SeqCst), 1);

    check_restore_sequence(&sc_proxy, &client_conn, &mut picker, token_1).await;
    // Clean shutdown of sessions & watcher.
    sessions.close_all().await;
    session_watcher.shutdown().await;
    assert!(
        !thumb_root.exists() || fs::read_dir(&thumb_root).map_or(true, |mut d| d.next().is_none()),
        "no ephemeral thumbnail directories should remain after sessions settle"
    );
}

async fn export_picker(shell_conn: &Connection) -> Picker {
    let picker_calls_count = Arc::new(AtomicUsize::new(0));
    let (picker_tx, picker_rx) = mpsc::unbounded_channel::<IncomingPickerCall>();
    let (cancel_pick_tx, cancel_pick_rx) = mpsc::unbounded_channel::<String>();
    shell_conn
        .object_server()
        .at(
            PORTAL_PICKER_OBJECT_PATH,
            TestPortalPickerInterface {
                calls_count: Arc::clone(&picker_calls_count),
                incoming_tx: picker_tx,
                cancelled_tx: cancel_pick_tx,
                pending_cancel: Arc::new(Mutex::new(HashMap::new())),
            },
        )
        .await
        .expect("export org.kylver.Shell.PortalPicker");
    claim_name(shell_conn, PORTAL_PICKER_BUS_NAME).await;
    Picker {
        calls_count: picker_calls_count,
        calls: picker_rx,
        cancellations: cancel_pick_rx,
    }
}

async fn check_properties(sc_proxy: &Proxy<'static>) {
    let version: u32 = sc_proxy.get_property("version").await.expect("version");
    let avail_types: u32 = sc_proxy
        .get_property("AvailableSourceTypes")
        .await
        .expect("AvailableSourceTypes");
    let avail_cursors: u32 = sc_proxy
        .get_property("AvailableCursorModes")
        .await
        .expect("AvailableCursorModes");
    assert_eq!(version, SCREENCAST_VERSION);
    assert_eq!(avail_types, AVAILABLE_SOURCE_TYPES);
    assert_eq!(avail_cursors, AVAILABLE_CURSOR_MODES);
}

async fn select_first_session(sc_proxy: &Proxy<'static>) -> (OwnedObjectPath, Options) {
    let sess1 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/sc/s1").expect("s1");
    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();

    // 4. CreateSession + SelectSources (persist_mode = 2).
    let req_create =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/create1")
            .expect("req_create");
    let (create_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "CreateSession",
            &(req_create, sess1.clone(), APP_ID, &empty_opts),
        ),
    )
    .await
    .expect("CreateSession timeout")
    .expect("CreateSession RPC");
    assert_eq!(create_code, PORTAL_RESPONSE_SUCCESS);

    let sel_opts = selection_options();
    let req_select =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/select1")
            .expect("req_select");
    let (sel_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "SelectSources",
            &(req_select, sess1.clone(), APP_ID, &sel_opts),
        ),
    )
    .await
    .expect("SelectSources timeout")
    .expect("SelectSources RPC");
    assert_eq!(sel_code, PORTAL_RESPONSE_SUCCESS);
    (sess1, empty_opts)
}

fn selection_options() -> Options {
    let mut sel_opts = HashMap::new();
    sel_opts.insert("types".to_owned(), OwnedValue::from(3_u32));
    sel_opts.insert("multiple".to_owned(), OwnedValue::from(false));
    sel_opts.insert("cursor_mode".to_owned(), OwnedValue::from(2_u32));
    sel_opts.insert("persist_mode".to_owned(), OwnedValue::from(2_u32));
    sel_opts
}

async fn cancel_first_start(
    sc_proxy: &Proxy<'static>,
    sess1: &OwnedObjectPath,
    empty_opts: Options,
    picker: &mut Picker,
) {
    // 5. First Start -> picker arrives with candidates + 0o600 thumbnails -> user CANCELS.
    let req_cancel =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/start_cancel")
            .expect("req_cancel");
    let sc_proxy_cancel = sc_proxy.clone();
    let sess1_for_cancel = sess1.clone();
    let start_cancel_task = tokio::spawn(async move {
        sc_proxy_cancel
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Start",
                &(req_cancel, sess1_for_cancel, APP_ID, "", &empty_opts),
            )
            .await
    });

    let call1 = timeout(RPC_TIMEOUT, picker.calls.recv())
        .await
        .expect("picker call 1 timeout")
        .expect("picker call 1");
    assert_eq!(call1.app_id, APP_ID);
    assert!(call1.options.allow_monitors);
    assert!(call1.options.allow_windows);
    assert!(call1.options.allow_persist);
    assert_eq!(call1.candidates.len(), 3);
    let dp1_cand = call1
        .candidates
        .iter()
        .find(|c| c.id == "monitor:DP-1")
        .expect("monitor:DP-1 candidate");
    let thumb_path = PathBuf::from(
        dp1_cand
            .thumbnail_path
            .as_deref()
            .expect("thumbnail_path populated"),
    );
    assert!(
        thumb_path.exists(),
        "ephemeral thumbnail must exist while picker is open"
    );
    let thumb_mode = fs::metadata(&thumb_path)
        .expect("thumb metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(thumb_mode, 0o600, "thumbnail PNG must have mode 0o600");

    // User clicks Cancel.
    call1
        .reply_tx
        .send((false, "[]".to_owned(), false))
        .expect("send cancel reply");
    let (cancel_code, _) = timeout(RPC_TIMEOUT, start_cancel_task)
        .await
        .expect("start_cancel join timeout")
        .expect("start_cancel join")
        .expect("start_cancel RPC");
    assert_eq!(cancel_code, PORTAL_RESPONSE_CANCELLED);
    assert!(
        !thumb_path.exists(),
        "ephemeral thumbnail must be deleted immediately after picker settles"
    );
}

async fn confirm_monitor(
    sc_proxy: &Proxy<'static>,
    sess1: &OwnedObjectPath,
    picker: &mut Picker,
) -> Options {
    let req_confirm =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/start_confirm")
            .expect("req_confirm");
    let sc_proxy_confirm = sc_proxy.clone();
    let sess1_for_confirm = sess1.clone();
    let start_confirm_task = tokio::spawn(async move {
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        sc_proxy_confirm
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Start",
                &(req_confirm, sess1_for_confirm, APP_ID, "", &empty),
            )
            .await
    });

    let call2 = timeout(RPC_TIMEOUT, picker.calls.recv())
        .await
        .expect("picker call 2 timeout")
        .expect("picker call 2");
    call2
        .reply_tx
        .send((true, "[\"monitor:DP-1\"]".to_owned(), true))
        .expect("send confirm reply");

    let (start_code, start_res) = timeout(RPC_TIMEOUT, start_confirm_task)
        .await
        .expect("start_confirm join timeout")
        .expect("start_confirm join")
        .expect("start_confirm RPC");
    assert_eq!(start_code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(picker.calls_count.load(Ordering::SeqCst), 2);
    start_res
}

fn check_persistence(start_res: &Options, restore_store_path: &Path) -> String {
    let streams: Vec<(u32, HashMap<String, OwnedValue>)> = start_res
        .get("streams")
        .expect("streams key")
        .clone()
        .try_into()
        .expect("decode streams a(ua{sv})");
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].0, 100);
    let stream_id: &str = streams[0]
        .1
        .get("id")
        .expect("stream id")
        .try_into()
        .expect("stream id str");
    assert_eq!(stream_id, "monitor:DP-1");
    let source_type: u32 = streams[0]
        .1
        .get("source_type")
        .expect("source_type")
        .try_into()
        .expect("source_type u32");
    assert_eq!(source_type, SOURCE_TYPE_MONITOR);

    let token_1: String = start_res
        .get("restore_token")
        .expect("restore_token persisted")
        .clone()
        .try_into()
        .expect("token_1 string");
    assert!(!token_1.is_empty());

    // Verify atomic 0o600 on-disk persistence inside isolated XDG_STATE_HOME.
    assert!(
        restore_store_path.exists(),
        "restore token file must exist at {}",
        restore_store_path.display()
    );
    let store_mode = fs::metadata(restore_store_path)
        .expect("store metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(store_mode, 0o600, "restore token store must be mode 0o600");
    token_1
}

async fn check_restore_sequence(
    sc_proxy: &Proxy<'static>,
    client_conn: &Connection,
    picker: &mut Picker,
    token_1: String,
) {
    // 8. Second session with token_1 -> auto-matches WITHOUT picker AND rotates token_1 -> token_2.
    let sess2 = create_session(sc_proxy, 2, APP_ID).await;
    let sel_opts_restore = restore_options(&token_1);
    select_sources(sc_proxy, &sess2, APP_ID, &sel_opts_restore).await;
    let st2_res = start_restored(sc_proxy, &sess2, 2).await;
    assert_eq!(
        picker.calls_count.load(Ordering::SeqCst),
        2,
        "restore token auto-match must NOT open the interactive picker"
    );
    let token_2: String = st2_res
        .get("restore_token")
        .expect("rotated restore_token")
        .clone()
        .try_into()
        .expect("token_2 string");
    assert_ne!(
        token_1, token_2,
        "redeeming a restore token must rotate it to a fresh single-use token"
    );
    // 9. Replaying the old single-use token_1 MUST fall back to interactive picker, and
    //    invoking Request.Close() mid-flight MUST cancel Start and notify CancelPick.
    let sess3 = create_session(sc_proxy, 3, APP_ID).await;
    select_sources(sc_proxy, &sess3, APP_ID, &sel_opts_restore).await;
    close_replayed_request(sc_proxy, &sess3, client_conn, picker).await;
    // 10. Cross-app isolation: another app_id attempting to redeem token_2 MUST fall back to the
    //     picker without revoking the rightful owner's token.
    let other_app = "org.example.UntrustedApp";
    let sess4 = create_session(sc_proxy, 4, other_app).await;
    let sel_opts_token2 = restore_options(&token_2);
    select_sources(sc_proxy, &sess4, other_app, &sel_opts_token2).await;
    reject_cross_app(sc_proxy, &sess4, other_app, picker).await;
    // 11. Rightful owner (`com.obsproject.Studio`) MUST still be able to redeem token_2 without
    //     opening the picker, proving the cross-app rejection did not revoke the owner's grant.
    let sess5 = create_session(sc_proxy, 5, APP_ID).await;
    select_sources(sc_proxy, &sess5, APP_ID, &sel_opts_token2).await;
    let st5_res = start_restored(sc_proxy, &sess5, 5).await;
    assert_eq!(
        picker.calls_count.load(Ordering::SeqCst),
        4,
        "rightful owner redemption of token_2 must auto-match without opening the picker"
    );
    let token_3: String = st5_res
        .get("restore_token")
        .expect("rotated token_3")
        .clone()
        .try_into()
        .expect("token_3 string");
    assert_ne!(
        token_2, token_3,
        "rightful owner redemption must rotate token_2 to a fresh token_3"
    );
}

fn restore_options(token: &str) -> Options {
    let mut options = selection_options();
    options.insert(
        "restore_token".to_owned(),
        OwnedValue::from(Str::from(token.to_owned())),
    );
    options
}

async fn create_session(sc_proxy: &Proxy<'static>, number: u8, app_id: &str) -> OwnedObjectPath {
    let session = OwnedObjectPath::try_from(format!(
        "/org/freedesktop/portal/desktop/session/sc/s{number}"
    ))
    .expect("session path");
    let request = OwnedObjectPath::try_from(format!(
        "/org/freedesktop/portal/desktop/request/sc/c{number}"
    ))
    .expect("create path");
    let (code, _): (u32, Options) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "CreateSession",
            &(request, session.clone(), app_id, &Options::new()),
        ),
    )
    .await
    .unwrap_or_else(|e| panic!("CreateSession {number} timeout: {e:?}"))
    .unwrap_or_else(|e| panic!("CreateSession {number} RPC: {e:?}"));
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    session
}

async fn select_sources(
    sc_proxy: &Proxy<'static>,
    session: &OwnedObjectPath,
    app_id: &str,
    options: &Options,
) {
    let name = session.as_str().rsplit('/').next().expect("session name");
    let request =
        OwnedObjectPath::try_from(format!("/org/freedesktop/portal/desktop/request/sc/{name}"))
            .expect("select path");
    let (code, _): (u32, Options) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "SelectSources",
            &(request, session.clone(), app_id, options),
        ),
    )
    .await
    .unwrap_or_else(|e| panic!("SelectSources {name} timeout: {e:?}"))
    .unwrap_or_else(|e| panic!("SelectSources {name} RPC: {e:?}"));
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
}

async fn start_restored(
    sc_proxy: &Proxy<'static>,
    session: &OwnedObjectPath,
    number: u8,
) -> Options {
    let request = OwnedObjectPath::try_from(format!(
        "/org/freedesktop/portal/desktop/request/sc/st{number}"
    ))
    .expect("start path");
    let (code, results): (u32, Options) = timeout(
        RPC_TIMEOUT,
        sc_proxy.call(
            "Start",
            &(request, session.clone(), APP_ID, "", &Options::new()),
        ),
    )
    .await
    .unwrap_or_else(|e| panic!("Start {number} timeout: {e:?}"))
    .unwrap_or_else(|e| panic!("Start {number} RPC: {e:?}"));
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    results
}

async fn close_replayed_request(
    sc_proxy: &Proxy<'static>,
    sess3: &OwnedObjectPath,
    client_conn: &Connection,
    picker: &mut Picker,
) {
    let req_close_handle =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/st3_close")
            .expect("req_close_handle");
    let sc_proxy_3 = sc_proxy.clone();
    let req_for_start3 = req_close_handle.clone();
    let sess3_for_start = sess3.clone();
    let start3_task = tokio::spawn(async move {
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        sc_proxy_3
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Start",
                &(req_for_start3, sess3_for_start, APP_ID, "", &empty),
            )
            .await
    });

    // Old single-use token_1 was rejected, so picker opens (call #3).
    let call3 = timeout(RPC_TIMEOUT, picker.calls.recv())
        .await
        .expect("picker call 3 timeout (old rotated token must fall back to picker)")
        .expect("picker call 3");
    assert_eq!(picker.calls_count.load(Ordering::SeqCst), 3);

    // Invoke org.freedesktop.impl.portal.Request.Close() mid-flight!
    let req_proxy = request_proxy(client_conn, req_close_handle.clone())
        .await
        .expect("Request proxy");
    let (): () = timeout(RPC_TIMEOUT, req_proxy.call("Close", &()))
        .await
        .expect("Request.Close timeout")
        .expect("Request.Close RPC");

    let cancelled_req_id = timeout(RPC_TIMEOUT, picker.cancellations.recv())
        .await
        .expect("CancelPick timeout")
        .expect("CancelPick req_id");
    assert_eq!(cancelled_req_id, call3.request_id);

    let (st3_code, _) = timeout(RPC_TIMEOUT, start3_task)
        .await
        .expect("start3 join timeout")
        .expect("start3 join")
        .expect("start3 RPC");
    assert_eq!(st3_code, PORTAL_RESPONSE_CANCELLED);
}

async fn reject_cross_app(
    sc_proxy: &Proxy<'static>,
    sess4: &OwnedObjectPath,
    other_app: &'static str,
    picker: &mut Picker,
) {
    let req_st4 =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/sc/st4").expect("st4");
    let sc_proxy_4 = sc_proxy.clone();
    let sess4_for_start = sess4.clone();
    let start4_task = tokio::spawn(async move {
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        sc_proxy_4
            .call::<_, _, (u32, HashMap<String, OwnedValue>)>(
                "Start",
                &(req_st4, sess4_for_start, other_app, "", &empty),
            )
            .await
    });

    let call4 = timeout(RPC_TIMEOUT, picker.calls.recv())
        .await
        .expect("picker call 4 timeout (cross-app restore token must be rejected)")
        .expect("picker call 4");
    assert_eq!(call4.app_id, other_app);
    assert_eq!(picker.calls_count.load(Ordering::SeqCst), 4);
    call4
        .reply_tx
        .send((false, "[]".to_owned(), false))
        .expect("cancel cross-app picker");
    let (st4_code, _) = timeout(RPC_TIMEOUT, start4_task)
        .await
        .expect("start4 join timeout")
        .expect("start4 join")
        .expect("start4 RPC");
    assert_eq!(st4_code, PORTAL_RESPONSE_CANCELLED);
}
