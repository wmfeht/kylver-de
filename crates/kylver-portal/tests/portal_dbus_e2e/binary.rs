// SPDX-License-Identifier: MIT

use super::*;

// Mock org.kylver.Compositor (matching crates/kylver-compositor/src/dbus.rs)

mod mock_compositor {
    use std::sync::{Arc, Mutex};
    use zbus::object_server::SignalEmitter;

    pub(super) type AppearanceTuple = (u32, (f64, f64, f64), u32);

    pub(super) struct MockCompositorInterface {
        pub(super) appearance: Arc<Mutex<AppearanceTuple>>,
    }

    #[zbus::interface(name = "org.kylver.Compositor")]
    impl MockCompositorInterface {
        #[zbus(name = "GetAppearanceSettings")]
        pub(super) fn get_appearance_settings(&self) -> AppearanceTuple {
            *self
                .appearance
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        #[zbus(signal, name = "AppearanceChanged")]
        pub(super) async fn appearance_changed(
            emitter: &SignalEmitter<'_>,
            color_scheme: u32,
            accent_color: (f64, f64, f64),
            contrast: u32,
        ) -> zbus::Result<()>;
    }
}

use mock_compositor::MockCompositorInterface;

mod mock_picker {
    use kylver_portal::global_shortcuts::{ShortcutApprovalDecision, ShortcutApprovalItem};

    pub(super) struct MockPortalPickerInterface;

    #[zbus::interface(name = "org.kylver.Shell.PortalPicker")]
    impl MockPortalPickerInterface {
        #[zbus(name = "ConfigureShortcuts")]
        pub(super) fn configure_shortcuts(
            &self,
            _request_id: String,
            _app_id: String,
            _mode: String,
            shortcuts_json: String,
        ) -> (bool, String) {
            let items: Vec<ShortcutApprovalItem> =
                serde_json::from_str(&shortcuts_json).unwrap_or_default();
            let decisions: Vec<ShortcutApprovalDecision> = items
                .into_iter()
                .map(|item| ShortcutApprovalDecision {
                    id: item.id,
                    trigger: item.trigger,
                    enabled: item.enabled,
                })
                .collect();
            (
                true,
                serde_json::to_string(&decisions).unwrap_or_else(|_| "[]".to_owned()),
            )
        }
    }
}

use mock_picker::MockPortalPickerInterface;

fn spawn_kylver_portal_binary(
    tmp: &IsolatedTempDir,
    bus_address: &str,
    extra_args: &[&str],
) -> ChildGuard {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kylver-portal"));
    cmd.args(extra_args)
        .env("DBUS_SESSION_BUS_ADDRESS", bus_address)
        .env("XDG_RUNTIME_DIR", &tmp.runtime_dir)
        .env("XDG_STATE_HOME", &tmp.state_dir)
        .env("XDG_CONFIG_HOME", &tmp.config_dir)
        .env("XDG_CACHE_HOME", &tmp.cache_dir)
        .env("HOME", &tmp.root)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("PIPEWIRE_REMOTE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ChildGuard::new(cmd.spawn().expect("spawn kylver-portal binary"))
}

pub(super) async fn run(tmp: &IsolatedTempDir, bus: &PrivateDbusDaemon) {
    // 1. Export mock org.kylver.Compositor on the private bus.
    let comp_conn = bus.connect().await;
    let initial_appearance = (
        COLOR_SCHEME_PREFER_DARK,
        (0.4, 0.6, 0.8),
        CONTRAST_NO_PREFERENCE,
    );
    let appearance_state = Arc::new(Mutex::new(initial_appearance));
    comp_conn
        .object_server()
        .at(
            COMPOSITOR_OBJECT_PATH,
            MockCompositorInterface {
                appearance: Arc::clone(&appearance_state),
            },
        )
        .await
        .expect("export mock org.kylver.Compositor");
    claim_name(&comp_conn, COMPOSITOR_BUS_NAME).await;

    let picker_conn = bus.connect().await;
    picker_conn
        .object_server()
        .at(
            kylver_portal::picker_client::PORTAL_PICKER_OBJECT_PATH,
            MockPortalPickerInterface,
        )
        .await
        .expect("export mock org.kylver.Shell.PortalPicker");
    claim_name(
        &picker_conn,
        kylver_portal::picker_client::PORTAL_PICKER_BUS_NAME,
    )
    .await;

    // 2. Spawn the real kylver-portal binary connected to the private bus.
    let mut portal_proc = spawn_kylver_portal_binary(tmp, bus.address(), &[]);

    let client_conn = bus.connect().await;
    let first_owner = wait_for_bus_name(&client_conn, PORTAL_BUS_NAME, RPC_TIMEOUT).await;
    assert!(
        first_owner.starts_with(':'),
        "expected unique bus name owner, got {first_owner}"
    );

    check_interfaces(&client_conn).await;
    // 4. Verify org.freedesktop.impl.portal.Settings.{ReadAll, Read} synced from mock compositor.
    let settings_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_SETTINGS_INTERFACE,
    )
    .await;

    check_initial_settings(&settings_proxy).await;
    // 5. Subscribe to SettingChanged, emit mock Compositor.AppearanceChanged, and assert live signals.
    let mut setting_changed_stream = settings_proxy
        .receive_signal("SettingChanged")
        .await
        .expect("subscribe SettingChanged");

    change_appearance(&comp_conn, &appearance_state).await;
    check_changes(&mut setting_changed_stream).await;
    // 6. Exercise GlobalShortcuts.{CreateSession, BindShortcuts, ListShortcuts} against live binary.
    let gs_proxy = build_proxy(
        &client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        PORTAL_GLOBAL_SHORTCUTS_INTERFACE,
    )
    .await;
    let sess1 = bind_push_to_talk(&gs_proxy).await;
    check_shortcuts(&gs_proxy, &sess1).await;
    // 7. Verify --replace takes over cleanly and original process exits cleanly on NameLost.
    let mut replacement_proc = spawn_kylver_portal_binary(tmp, bus.address(), &["--replace"]);
    let first_exit = portal_proc.wait_for_exit(RPC_TIMEOUT).await;
    assert!(
        first_exit.success(),
        "replaced kylver-portal instance must exit cleanly on NameLost (status={first_exit})"
    );

    let second_owner = wait_for_bus_name(&client_conn, PORTAL_BUS_NAME, RPC_TIMEOUT).await;
    assert_ne!(
        first_owner, second_owner,
        "replacement kylver-portal must own a new unique bus name"
    );

    wait_for_replacement_sync(&settings_proxy).await;
    // 8. Verify SIGTERM triggers clean exit with status 0.
    replacement_proc.send_sigterm();
    let replacement_exit = replacement_proc.wait_for_exit(RPC_TIMEOUT).await;
    assert!(
        replacement_exit.success(),
        "kylver-portal must exit cleanly on SIGTERM (status={replacement_exit})"
    );
}

async fn check_interfaces(client_conn: &Connection) {
    // 3. Introspect /org/freedesktop/portal/desktop to verify all 8 backend interfaces.
    let introspect_proxy = build_proxy(
        client_conn,
        PORTAL_BUS_NAME,
        PORTAL_OBJECT_PATH,
        "org.freedesktop.DBus.Introspectable",
    )
    .await;
    let xml: String = timeout(RPC_TIMEOUT, introspect_proxy.call("Introspect", &()))
        .await
        .expect("Introspect timeout")
        .expect("Introspect RPC");
    for iface in PORTAL_INTERFACES {
        assert!(
            xml.contains(iface),
            "kylver-portal binary must export {iface} at {PORTAL_OBJECT_PATH}: {xml}"
        );
    }
}

fn initial_accent(r: f64, g: f64, b: f64) -> bool {
    (r - 0.4).abs() < 1e-6 && (g - 0.6).abs() < 1e-6 && (b - 0.8).abs() < 1e-6
}

async fn check_initial_settings(settings_proxy: &Proxy<'static>) {
    // Poll briefly until the background sync task has pulled initial settings from mock compositor.
    let sync_deadline = Instant::now() + RPC_TIMEOUT;
    loop {
        let accent: OwnedValue = timeout(
            RPC_TIMEOUT,
            settings_proxy.call("Read", &(APPEARANCE_NAMESPACE, ACCENT_COLOR_KEY)),
        )
        .await
        .expect("Settings.Read timeout")
        .expect("Settings.Read accent-color");
        let (r, g, b): (f64, f64, f64) = accent.try_into().expect("decode accent-color (ddd)");
        if initial_accent(r, g, b) {
            break;
        }
        assert!(
            Instant::now() < sync_deadline,
            "kylver-portal did not sync initial GetAppearanceSettings from mock compositor"
        );
        sleep(Duration::from_millis(25)).await;
    }

    let all: HashMap<String, HashMap<String, OwnedValue>> = timeout(
        RPC_TIMEOUT,
        settings_proxy.call("ReadAll", &(Vec::<String>::new(),)),
    )
    .await
    .expect("ReadAll timeout")
    .expect("ReadAll RPC");
    let appearance = all
        .get(APPEARANCE_NAMESPACE)
        .expect("org.freedesktop.appearance namespace");
    let scheme: u32 = appearance
        .get(COLOR_SCHEME_KEY)
        .expect("color-scheme key")
        .try_into()
        .expect("color-scheme u32");
    let contrast: u32 = appearance
        .get(CONTRAST_KEY)
        .expect("contrast key")
        .try_into()
        .expect("contrast u32");
    assert_eq!(scheme, COLOR_SCHEME_PREFER_DARK);
    assert_eq!(contrast, CONTRAST_NO_PREFERENCE);

    let missing_err = settings_proxy
        .call::<_, _, OwnedValue>("Read", &(APPEARANCE_NAMESPACE, "nonexistent-key"))
        .await
        .expect_err("unknown setting key must return NotFound error");
    assert!(
        missing_err.to_string().contains("NotFound"),
        "expected NotFound error, got {missing_err}"
    );
}

async fn change_appearance(
    comp_conn: &Connection,
    appearance_state: &Mutex<mock_compositor::AppearanceTuple>,
) {
    let updated_appearance = (
        COLOR_SCHEME_PREFER_LIGHT,
        (0.15, 0.55, 0.95),
        CONTRAST_HIGHER,
    );
    *appearance_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = updated_appearance;

    let comp_iface = comp_conn
        .object_server()
        .interface::<_, MockCompositorInterface>(COMPOSITOR_OBJECT_PATH)
        .await
        .expect("lookup mock compositor interface");
    MockCompositorInterface::appearance_changed(
        comp_iface.signal_emitter(),
        updated_appearance.0,
        updated_appearance.1,
        updated_appearance.2,
    )
    .await
    .expect("emit AppearanceChanged");
}

async fn check_changes(setting_changed_stream: &mut zbus::proxy::SignalStream<'_>) {
    let mut received_keys = HashMap::new();
    for _ in 0..3 {
        let msg = timeout(RPC_TIMEOUT, setting_changed_stream.next())
            .await
            .expect("SettingChanged signal timeout")
            .expect("SettingChanged signal message");
        let (ns, key, val): (String, String, OwnedValue) = msg
            .body()
            .deserialize()
            .expect("deserialize SettingChanged body");
        assert_eq!(ns, APPEARANCE_NAMESPACE);
        received_keys.insert(key, val);
    }

    assert_eq!(
        u32::try_from(
            received_keys
                .get(COLOR_SCHEME_KEY)
                .expect("color-scheme signal")
        )
        .expect("u32"),
        COLOR_SCHEME_PREFER_LIGHT
    );
    assert_eq!(
        u32::try_from(received_keys.get(CONTRAST_KEY).expect("contrast signal")).expect("u32"),
        CONTRAST_HIGHER
    );
    let (ur, ug, ub): (f64, f64, f64) = received_keys
        .get(ACCENT_COLOR_KEY)
        .expect("accent-color signal")
        .clone()
        .try_into()
        .expect("(ddd)");
    assert!((ur - 0.15).abs() < 1e-6);
    assert!((ug - 0.55).abs() < 1e-6);
    assert!((ub - 0.95).abs() < 1e-6);
}

async fn bind_push_to_talk(gs_proxy: &Proxy<'static>) -> OwnedObjectPath {
    let req1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/bin/gs_create")
        .expect("req1");
    let sess1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/bin/gs_sess1")
        .expect("sess1");
    let empty_opts: HashMap<String, OwnedValue> = HashMap::new();
    let (create_code, _): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call(
            "CreateSession",
            &(req1, sess1.clone(), "com.obsproject.Studio", &empty_opts),
        ),
    )
    .await
    .expect("CreateSession timeout")
    .expect("CreateSession RPC");
    assert_eq!(create_code, PORTAL_RESPONSE_SUCCESS);

    let mut sc_props = HashMap::new();
    sc_props.insert(
        "description".to_owned(),
        OwnedValue::from(Str::from("Push to Talk")),
    );
    sc_props.insert(
        "preferred_trigger".to_owned(),
        OwnedValue::from(Str::from("CTRL+SHIFT+m")),
    );
    let req2 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/bin/gs_bind")
        .expect("req2");
    let (bind_code, bind_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call(
            "BindShortcuts",
            &(
                req2,
                sess1.clone(),
                vec![("push-to-talk".to_owned(), sc_props)],
                "",
                &empty_opts,
            ),
        ),
    )
    .await
    .expect("BindShortcuts timeout")
    .expect("BindShortcuts RPC");
    assert_eq!(bind_code, PORTAL_RESPONSE_SUCCESS);
    let bound_list: Vec<(String, HashMap<String, OwnedValue>)> = bind_res
        .get("shortcuts")
        .expect("shortcuts key")
        .clone()
        .try_into()
        .expect("decode a(sa{sv})");
    assert_eq!(bound_list.len(), 1);
    assert_eq!(bound_list[0].0, "push-to-talk");
    sess1
}

async fn check_shortcuts(gs_proxy: &Proxy<'static>, sess1: &OwnedObjectPath) {
    let req3 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/bin/gs_list")
        .expect("req3");
    let (list_code, list_res): (u32, HashMap<String, OwnedValue>) = timeout(
        RPC_TIMEOUT,
        gs_proxy.call("ListShortcuts", &(req3, sess1.clone())),
    )
    .await
    .expect("ListShortcuts timeout")
    .expect("ListShortcuts RPC");
    assert_eq!(list_code, PORTAL_RESPONSE_SUCCESS);
    let listed: Vec<(String, HashMap<String, OwnedValue>)> = list_res
        .get("shortcuts")
        .expect("listed shortcuts")
        .clone()
        .try_into()
        .expect("decode listed shortcuts");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].0, "push-to-talk");
}

async fn wait_for_replacement_sync(settings_proxy: &Proxy<'static>) {
    // Poll until the replacement instance's async compositor sync task pulls COLOR_SCHEME_PREFER_LIGHT.
    let replace_sync_deadline = Instant::now() + RPC_TIMEOUT;
    loop {
        let latest_scheme: OwnedValue = timeout(
            RPC_TIMEOUT,
            settings_proxy.call("Read", &(APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY)),
        )
        .await
        .expect("replacement Settings.Read timeout")
        .expect("replacement Settings.Read");
        if u32::try_from(latest_scheme).expect("scheme u32") == COLOR_SCHEME_PREFER_LIGHT {
            break;
        }
        assert!(
            Instant::now() < replace_sync_deadline,
            "replacement kylver-portal did not sync COLOR_SCHEME_PREFER_LIGHT from mock compositor"
        );
        sleep(Duration::from_millis(25)).await;
    }
}
