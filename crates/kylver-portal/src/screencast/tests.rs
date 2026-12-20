// SPDX-License-Identifier: MIT

use super::mocks::{MockMediaBackend, MockPicker};
use crate::wayland_capture::{OutputCatalogEntry, ToplevelCatalogEntry};
use std::sync::atomic::Ordering;
use wayland_client::protocol::wl_output;
use zbus::zvariant::Str;

use super::*;
use crate::request::{PORTAL_RESPONSE_CANCELLED, validate_object_path};

fn sample_catalog() -> CaptureCatalog {
    let mut catalog = CaptureCatalog::new();
    catalog.upsert_output(OutputCatalogEntry {
        global_id: 1,
        connector_name: "DP-1".to_owned(),
        description: "Primary Display".to_owned(),
        logical_x: 1920,
        logical_y: 0,
        logical_width: 2560,
        logical_height: 1440,
        mode_width: 2560,
        mode_height: 1440,
        refresh_mhz: 144_000,
        scale: 1,
        transform: wl_output::Transform::Normal,
        wl_output: None,
    });
    catalog.upsert_toplevel(ToplevelCatalogEntry {
        identifier: "win-100".to_owned(),
        app_id: "org.mozilla.firefox".to_owned(),
        title: "Docs".to_owned(),
        handle: None,
    });
    catalog
}

#[tokio::test]
async fn full_screencast_lifecycle_stream_metadata_and_restore_token_auto_match() {
    let req_reg = RequestRegistry::new();
    let sess_reg = SessionRegistry::new();
    let media = Arc::new(MockMediaBackend::new(sample_catalog()));
    let picker = Arc::new(MockPicker::accepting(r#"["monitor:DP-1"]"#, true));
    let backend = ScreenCastBackend::with_components(
        req_reg.clone(),
        sess_reg.clone(),
        RestoreTokenStore::in_memory(),
        Arc::clone(&media) as Arc<dyn ScreenCastMediaBackend>,
        Arc::clone(&picker) as Arc<dyn PortalPickerTransport>,
    );

    let h1 = validate_object_path("/org/freedesktop/portal/desktop/request/1/c1").expect("h1");
    let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/s1").expect("s1");

    create_and_select(&backend, &h1, &s1).await;
    let start_res = start_monitor(&backend, &s1, &picker).await;
    assert_monitor_metadata(&start_res);
    let restore_token: String = start_res
        .get("restore_token")
        .expect("restore_token issued")
        .try_into()
        .map(str::to_owned)
        .expect("restore_token str");

    // Missing sender (None) when session has owner_bus_name = Some(":1.5") MUST fail closed!
    let (missing_sender_sel, _) =
        backend.select_sources(None, &h1, &s1, "com.obsproject.Studio", &HashMap::new());
    assert_eq!(missing_sender_sel, PORTAL_RESPONSE_OTHER);

    close_monitor(&backend, &sess_reg, &s1, &media).await;
    let sel_opts2 = restore_monitor(&backend, &h1, &s1, restore_token.clone()).await;
    assert_rotation(&backend, &s1, &picker, restore_token).await;
    replay_old_token(&backend, &h1, &picker, &sel_opts2).await;
}

async fn create_and_select(
    backend: &ScreenCastBackend,
    h1: &OwnedObjectPath,
    s1: &OwnedObjectPath,
) {
    // CreateSession
    let (code, _) = backend
        .create_session(
            None,
            Some(":1.5".to_owned()),
            h1.clone(),
            s1.clone(),
            "com.obsproject.Studio".to_owned(),
            HashMap::new(),
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        backend.session_phase(s1.as_str()),
        Some(ScreenCastPhase::Created)
    );

    // Start before SelectSources must fail cleanly.
    let (early_start, _) = backend
        .start(
            PortalCallContext::local_caller(":1.5"),
            h1.clone(),
            s1.clone(),
            "com.obsproject.Studio".to_owned(),
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(early_start, PORTAL_RESPONSE_OTHER);

    // Wrong app_id on SelectSources must fail cleanly.
    let (wrong_app, _) =
        backend.select_sources(Some(":1.5"), h1, s1, "org.other.App", &HashMap::new());
    assert_eq!(wrong_app, PORTAL_RESPONSE_OTHER);

    // Valid SelectSources with persist_mode=1 (in-memory) & cursor_mode=4 (Metadata).
    let mut sel_opts = HashMap::new();
    sel_opts.insert("types".to_owned(), OwnedValue::from(3_u32));
    sel_opts.insert("multiple".to_owned(), OwnedValue::from(false));
    sel_opts.insert("cursor_mode".to_owned(), OwnedValue::from(4_u32));
    sel_opts.insert("persist_mode".to_owned(), OwnedValue::from(1_u32));
    let (sel_code, _) =
        backend.select_sources(Some(":1.5"), h1, s1, "com.obsproject.Studio", &sel_opts);
    assert_eq!(sel_code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        backend.session_phase(s1.as_str()),
        Some(ScreenCastPhase::SourcesSelected)
    );

    // Duplicate SelectSources rejected.
    let (dup_sel, _) =
        backend.select_sources(Some(":1.5"), h1, s1, "com.obsproject.Studio", &sel_opts);
    assert_eq!(dup_sel, PORTAL_RESPONSE_OTHER);
}

async fn start_monitor(
    backend: &ScreenCastBackend,
    s1: &OwnedObjectPath,
    picker: &MockPicker,
) -> HashMap<String, OwnedValue> {
    // Start succeeds, returns stream dict + restore_token.
    let h2 = validate_object_path("/org/freedesktop/portal/desktop/request/1/st1").expect("h2");
    let (start_code, start_res) = backend
        .start(
            PortalCallContext::local_caller(":1.5"),
            h2,
            s1.clone(),
            "com.obsproject.Studio".to_owned(),
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(start_code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        backend.session_phase(s1.as_str()),
        Some(ScreenCastPhase::Started)
    );
    assert_eq!(picker.calls.load(Ordering::SeqCst), 1);

    start_res
}

fn assert_monitor_metadata(start_res: &HashMap<String, OwnedValue>) {
    let streams_val = start_res.get("streams").expect("streams key");
    let decoded_streams: Vec<(u32, HashMap<String, OwnedValue>)> =
        streams_val.clone().try_into().expect("decode a(ua{sv})");
    assert_eq!(decoded_streams.len(), 1);
    let (node_id, props) = &decoded_streams[0];
    assert_eq!(*node_id, 42);
    let id_str: &str = props.get("id").expect("id").try_into().expect("id str");
    assert_eq!(id_str, "monitor:DP-1");
    let source_type: u32 = props
        .get("source_type")
        .expect("source_type")
        .try_into()
        .expect("source_type u32");
    assert_eq!(source_type, SOURCE_TYPE_MONITOR);
    let mapping_id: &str = props
        .get("mapping_id")
        .expect("mapping_id")
        .try_into()
        .expect("mapping_id str");
    assert_eq!(mapping_id, "DP-1");
    let pos: (i32, i32) = props
        .get("position")
        .expect("position")
        .clone()
        .try_into()
        .expect("position (ii)");
    assert_eq!(pos, (1920, 0));
    let size: (i32, i32) = props
        .get("size")
        .expect("size")
        .clone()
        .try_into()
        .expect("size (ii)");
    assert_eq!(size, (2560, 1440));
}

async fn close_monitor(
    backend: &ScreenCastBackend,
    sess_reg: &SessionRegistry,
    s1: &OwnedObjectPath,
    media: &MockMediaBackend,
) {
    // Close session s1 -> media stream stopped deterministically and handle removed (reusable).
    assert!(
        sess_reg
            .close_session(s1.as_str(), false, HashMap::new())
            .await
    );
    assert_eq!(backend.session_phase(s1.as_str()), None);
    assert_eq!(media.stopped_count.load(Ordering::SeqCst), 1);
}

async fn restore_monitor(
    backend: &ScreenCastBackend,
    h1: &OwnedObjectPath,
    s1: &OwnedObjectPath,
    restore_token: String,
) -> HashMap<String, OwnedValue> {
    // Reusing closed handle s1 with the issued restore_token skips picker AND rotates token!
    let (c2, _) = backend
        .create_session(
            None,
            Some(":1.5".to_owned()),
            h1.clone(),
            s1.clone(),
            "com.obsproject.Studio".to_owned(),
            HashMap::new(),
        )
        .await;
    assert_eq!(c2, PORTAL_RESPONSE_SUCCESS);
    let mut sel_opts2 = HashMap::new();
    sel_opts2.insert("types".to_owned(), OwnedValue::from(1_u32));
    sel_opts2.insert("persist_mode".to_owned(), OwnedValue::from(1_u32));
    sel_opts2.insert(
        "restore_token".to_owned(),
        OwnedValue::from(Str::from(restore_token)),
    );
    let (sel2, _) =
        backend.select_sources(Some(":1.5"), h1, s1, "com.obsproject.Studio", &sel_opts2);
    assert_eq!(sel2, PORTAL_RESPONSE_SUCCESS);
    sel_opts2
}

async fn assert_rotation(
    backend: &ScreenCastBackend,
    s1: &OwnedObjectPath,
    picker: &MockPicker,
    restore_token: String,
) {
    let h3 = validate_object_path("/org/freedesktop/portal/desktop/request/1/st2").expect("h3");
    let (st2, res2) = backend
        .start(
            PortalCallContext::local_caller(":1.5"),
            h3,
            s1.clone(),
            "com.obsproject.Studio".to_owned(),
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(st2, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        picker.calls.load(Ordering::SeqCst),
        1,
        "restore token auto-match must skip interactive picker"
    );
    let rotated_token: String = res2
        .get("restore_token")
        .expect("rotated restore_token issued")
        .try_into()
        .map(str::to_owned)
        .expect("rotated token str");
    assert_ne!(rotated_token, restore_token);
}

async fn replay_old_token(
    backend: &ScreenCastBackend,
    h1: &OwnedObjectPath,
    picker: &MockPicker,
    sel_opts2: &HashMap<String, OwnedValue>,
) {
    // Old redeemed token was revoked on rotation; replaying it falls back to picker.
    let s3 = validate_object_path("/org/freedesktop/portal/desktop/session/1/s3").expect("s3");
    let (c3, _) = backend
        .create_session(
            None,
            Some(":1.5".to_owned()),
            h1.clone(),
            s3.clone(),
            "com.obsproject.Studio".to_owned(),
            HashMap::new(),
        )
        .await;
    assert_eq!(c3, PORTAL_RESPONSE_SUCCESS);
    let (sel3, _) =
        backend.select_sources(Some(":1.5"), h1, &s3, "com.obsproject.Studio", sel_opts2);
    assert_eq!(sel3, PORTAL_RESPONSE_SUCCESS);
    let h4 = validate_object_path("/org/freedesktop/portal/desktop/request/1/st3").expect("h4");
    let (st3, _) = backend
        .start(
            PortalCallContext::local_caller(":1.5"),
            h4,
            s3,
            "com.obsproject.Studio".to_owned(),
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(st3, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        picker.calls.load(Ordering::SeqCst),
        2,
        "revoked old token must not auto-match after rotation"
    );
}

#[tokio::test]
async fn request_close_and_session_close_cancel_in_flight_start_with_code_1() {
    let req_reg = RequestRegistry::new();
    let sess_reg = SessionRegistry::new();
    let media = Arc::new(MockMediaBackend::new(sample_catalog()));
    let picker = Arc::new(MockPicker::slow());
    let backend = ScreenCastBackend::with_components(
        req_reg.clone(),
        sess_reg.clone(),
        RestoreTokenStore::in_memory(),
        media,
        Arc::clone(&picker) as Arc<dyn PortalPickerTransport>,
    );

    let h_create =
        validate_object_path("/org/freedesktop/portal/desktop/request/1/cr").expect("cr");
    let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/sc").expect("sc");
    let (c, _) = backend
        .create_session(
            None,
            None,
            h_create.clone(),
            s1.clone(),
            "app.test".to_owned(),
            HashMap::new(),
        )
        .await;
    assert_eq!(c, PORTAL_RESPONSE_SUCCESS);
    let (sel, _) = backend.select_sources(None, &h_create, &s1, "app.test", &HashMap::new());
    assert_eq!(sel, PORTAL_RESPONSE_SUCCESS);

    cancel_request(&backend, &s1, &req_reg, &picker).await;
    close_during_start(&backend, &s1, &sess_reg, &picker).await;
}

fn assert_cancelled(code: u32, res: &HashMap<String, OwnedValue>) {
    assert_eq!(code, PORTAL_RESPONSE_CANCELLED);
    assert!(res.is_empty());
}

async fn cancel_request(
    backend: &ScreenCastBackend,
    s1: &OwnedObjectPath,
    req_reg: &RequestRegistry,
    picker: &MockPicker,
) {
    // 1. Request.Close() cancels Start and rolls back to SourcesSelected.
    let h_start =
        validate_object_path("/org/freedesktop/portal/desktop/request/1/start_cancel").expect("st");
    let req_reg_bg = req_reg.clone();
    let h_start_str = h_start.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let _ = req_reg_bg.cancel_by_path(&h_start_str);
    });

    let (code, res) = backend
        .start(
            PortalCallContext::local(),
            h_start,
            s1.clone(),
            "app.test".to_owned(),
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_cancelled(code, &res);
    assert_eq!(picker.cancels.load(Ordering::SeqCst), 1);
    assert_eq!(req_reg.active_count(), 0);
    assert_eq!(
        backend.session_phase(s1.as_str()),
        Some(ScreenCastPhase::SourcesSelected)
    );
}

async fn close_during_start(
    backend: &ScreenCastBackend,
    s1: &OwnedObjectPath,
    sess_reg: &SessionRegistry,
    picker: &MockPicker,
) {
    // 2. Session.Close() during in-flight Start cancels picker immediately and removes session.
    let h_start2 =
        validate_object_path("/org/freedesktop/portal/desktop/request/1/start_sess_close")
            .expect("st2");
    let sess_reg_bg = sess_reg.clone();
    let s1_str = s1.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let _ = sess_reg_bg
            .close_session(&s1_str, false, HashMap::new())
            .await;
    });

    let (code2, res2) = backend
        .start(
            PortalCallContext::local(),
            h_start2,
            s1.clone(),
            "app.test".to_owned(),
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_cancelled(code2, &res2);
    assert_eq!(picker.cancels.load(Ordering::SeqCst), 2);
    assert_eq!(backend.session_phase(s1.as_str()), None);
}

#[test]
fn dbus_interface_exposes_screencast_v5_contract_and_rejects_invalid_options() {
    use zbus::object_server::Interface;

    let backend = ScreenCastBackend::with_components(
        RequestRegistry::new(),
        SessionRegistry::new(),
        RestoreTokenStore::in_memory(),
        Arc::new(MockMediaBackend::new(sample_catalog())),
        Arc::new(MockPicker::accepting("[]", false)),
    );
    let iface = ScreenCastDbusInterface {
        backend,
        connection: None,
    };
    assert_eq!(
        ScreenCastDbusInterface::name(),
        crate::PORTAL_SCREENCAST_INTERFACE
    );
    assert_properties(&iface);
    let mut xml = String::new();
    iface.introspect_to_writer(&mut xml, 0);
    assert_methods(&xml);
    assert_property_signatures(&xml);

    // Verify wire signature of encoded streams value is strictly a(ua{sv}).
    let encoded = encode_streams_owned_value(&[ScreenCastStreamInfo {
        node_id: 99,
        id: "monitor:DP-1".to_owned(),
        position: (0, 0),
        size: (1920, 1080),
        source_type: SOURCE_TYPE_MONITOR,
        mapping_id: "DP-1".to_owned(),
    }])
    .expect("encode streams");
    assert_eq!(encoded.value_signature(), "a(ua{sv})");

    // Invalid SelectSources options are rejected cleanly.
    for (key, val) in [
        ("types", OwnedValue::from(0_u32)),
        ("types", OwnedValue::from(99_u32)),
        ("cursor_mode", OwnedValue::from(3_u32)),
        ("persist_mode", OwnedValue::from(5_u32)),
        ("restore_token", OwnedValue::from(Str::from(""))),
    ] {
        let mut opts = HashMap::new();
        opts.insert(key.to_owned(), val);
        assert!(
            parse_select_sources_options(&opts).is_err(),
            "expected invalid `{key}` to be rejected"
        );
    }
}

fn assert_properties(iface: &ScreenCastDbusInterface) {
    assert_eq!(iface.version(), SCREENCAST_VERSION);
    assert_eq!(iface.available_source_types(), AVAILABLE_SOURCE_TYPES);
    assert_eq!(iface.available_cursor_modes(), AVAILABLE_CURSOR_MODES);
}

fn assert_methods(xml: &str) {
    assert!(
        xml.contains("CreateSession"),
        "missing CreateSession: {xml}"
    );
    assert!(
        xml.contains("SelectSources"),
        "missing SelectSources: {xml}"
    );
    assert!(xml.contains("Start"), "missing Start: {xml}");
}

fn assert_property_signatures(xml: &str) {
    assert!(
        xml.contains("name=\"AvailableSourceTypes\" type=\"u\" access=\"read\""),
        "missing AvailableSourceTypes: {xml}"
    );
    assert!(
        xml.contains("name=\"AvailableCursorModes\" type=\"u\" access=\"read\""),
        "missing AvailableCursorModes: {xml}"
    );
    assert!(
        xml.contains("name=\"version\" type=\"u\" access=\"read\""),
        "missing version property: {xml}"
    );
}
