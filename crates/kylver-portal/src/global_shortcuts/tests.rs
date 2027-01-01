// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use zbus::zvariant::Str;

struct TempDirGuard(std::path::PathBuf);
impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "kylver-gs-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("create test dir");
        Self(dir)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

use super::*;
use crate::request::validate_object_path;

struct RecordingBridge {
    opened_events: Mutex<Vec<(String, String)>>,
    bound_events: Mutex<Vec<(String, String, Vec<ShortcutDescriptor>)>>,
    unbound_events: Mutex<Vec<(String, String, String)>>,
    closed_events: Mutex<Vec<(String, String)>>,
    event_rxs: Mutex<HashMap<String, mpsc::UnboundedReceiver<PortalHotkeyEvent>>>,
}

impl RecordingBridge {
    fn new() -> Self {
        Self {
            opened_events: Mutex::new(Vec::new()),
            bound_events: Mutex::new(Vec::new()),
            unbound_events: Mutex::new(Vec::new()),
            closed_events: Mutex::new(Vec::new()),
            event_rxs: Mutex::new(HashMap::new()),
        }
    }

    fn insert_event_channel(
        &self,
        session_handle: &str,
    ) -> mpsc::UnboundedSender<PortalHotkeyEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.event_rxs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session_handle.to_owned(), rx);
        tx
    }
}

impl GlobalShortcutsBridge for RecordingBridge {
    fn on_session_opened(&self, session_handle: &str, app_id: &str) {
        self.opened_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((session_handle.to_owned(), app_id.to_owned()));
    }

    fn take_event_receiver(
        &self,
        session_handle: &str,
    ) -> Option<mpsc::UnboundedReceiver<PortalHotkeyEvent>> {
        self.event_rxs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_handle)
    }

    fn on_shortcuts_bound(
        &self,
        session_handle: &str,
        app_id: &str,
        shortcuts: &[ShortcutDescriptor],
    ) {
        self.bound_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((
                session_handle.to_owned(),
                app_id.to_owned(),
                shortcuts.to_vec(),
            ));
    }

    fn on_shortcut_unbound(&self, session_handle: &str, app_id: &str, shortcut_id: &str) {
        self.unbound_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((
                session_handle.to_owned(),
                app_id.to_owned(),
                shortcut_id.to_owned(),
            ));
    }

    fn on_session_closed(&self, session_handle: &str, app_id: &str) {
        self.closed_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((session_handle.to_owned(), app_id.to_owned()));
    }
}

struct MockPromptClient {
    calls: Mutex<Vec<(String, bool, Vec<ShortcutApprovalItem>)>>,
    next_decision: Mutex<Option<Vec<ShortcutApprovalDecision>>>,
    cancel: bool,
}

impl MockPromptClient {
    fn approving(decisions: Option<Vec<ShortcutApprovalDecision>>) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            next_decision: Mutex::new(decisions),
            cancel: false,
        }
    }

    fn cancelling() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            next_decision: Mutex::new(None),
            cancel: true,
        }
    }

    fn call_count(&self) -> usize {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

impl GlobalShortcutsPromptClient for MockPromptClient {
    fn prompt_shortcuts<'a>(
        &'a self,
        _request_id: &'a str,
        app_id: &'a str,
        configure_only: bool,
        items: &'a [ShortcutApprovalItem],
        _cancel_token: &'a RequestCancelToken,
    ) -> PromptFuture<'a, Result<Option<Vec<ShortcutApprovalDecision>>, ShortcutsPromptError>> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((app_id.to_owned(), configure_only, items.to_vec()));
        let cancel = self.cancel;
        let next = self
            .next_decision
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let fallback = items
            .iter()
            .map(|item| ShortcutApprovalDecision {
                id: item.id.clone(),
                trigger: item.trigger.clone(),
                enabled: item.enabled,
            })
            .collect();
        Box::pin(async move {
            if cancel {
                Ok(None)
            } else {
                Ok(Some(next.unwrap_or(fallback)))
            }
        })
    }
}

fn make_shortcut(
    id: &str,
    desc: &str,
    trigger: Option<&str>,
) -> (String, HashMap<String, OwnedValue>) {
    let mut opts = HashMap::new();
    opts.insert(
        "description".to_owned(),
        OwnedValue::from(Str::from(desc.to_owned())),
    );
    if let Some(t) = trigger {
        opts.insert(
            "preferred_trigger".to_owned(),
            OwnedValue::from(Str::from(t.to_owned())),
        );
    }
    (id.to_owned(), opts)
}

#[test]
fn validates_shortcut_descriptors_duplicates_and_session_cap() {
    let dup = vec![
        make_shortcut("mute", "Mute Mic", Some("CTRL+SHIFT+m")),
        make_shortcut("mute", "Duplicate", None),
    ];
    assert!(matches!(
        parse_bind_shortcuts(&dup),
        Err(GlobalShortcutsError::DuplicateId(_))
    ));

    let bad_id = vec![make_shortcut("   ", "Blank", None)];
    assert!(matches!(
        parse_bind_shortcuts(&bad_id),
        Err(GlobalShortcutsError::InvalidId(_))
    ));

    let bad_trig = vec![make_shortcut("ptt", "PTT", Some("CTRL++m"))];
    assert!(matches!(
        parse_bind_shortcuts(&bad_trig),
        Err(GlobalShortcutsError::InvalidTrigger { .. })
    ));

    let too_many: Vec<_> = (0..=MAX_SHORTCUTS_PER_SESSION)
        .map(|i| make_shortcut(&format!("sc-{i}"), "Desc", None))
        .collect();
    assert!(matches!(
        parse_bind_shortcuts(&too_many),
        Err(GlobalShortcutsError::TooManyShortcuts { .. })
    ));
}

#[tokio::test]
async fn bind_persists_auto_approves_saved_and_prompts_only_for_new_ids() {
    let tmp = TempDirGuard::new("persist");
    let store_path = tmp.path().join("app-shortcuts.toml");
    let req_reg = RequestRegistry::new();
    let sess_reg = SessionRegistry::new();
    let bridge = Arc::new(RecordingBridge::new());
    let prompt = Arc::new(MockPromptClient::approving(Some(vec![
        ShortcutApprovalDecision {
            id: "toggle-mute".to_owned(),
            trigger: "CTRL+ALT+m".to_owned(),
            enabled: true,
        },
        ShortcutApprovalDecision {
            id: "push-to-talk".to_owned(),
            trigger: "BTN_SIDE".to_owned(),
            enabled: true,
        },
    ])));
    let backend = GlobalShortcutsBackend::with_deps(
        req_reg,
        sess_reg.clone(),
        Arc::clone(&bridge) as Arc<dyn GlobalShortcutsBridge>,
        AppShortcutsStore::at_path(store_path.clone()),
        Arc::clone(&prompt) as Arc<dyn GlobalShortcutsPromptClient>,
    );

    let h1 = validate_object_path("/org/freedesktop/portal/desktop/request/1/gs1").expect("h1");
    let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/gs1").expect("s1");
    let (create_code, _) = backend
        .create_session(
            None,
            Some(":1.77".to_owned()),
            h1,
            s1.clone(),
            "com.discordapp.Discord".to_owned(),
            HashMap::new(),
        )
        .await;
    assert_eq!(create_code, PORTAL_RESPONSE_SUCCESS);

    let h2 = validate_object_path("/org/freedesktop/portal/desktop/request/1/gs2").expect("h2");
    let (bind_code, bind_res) = backend
        .bind_shortcuts(
            PortalCallContext::local_caller(":1.77"),
            h2,
            s1.clone(),
            vec![
                make_shortcut("toggle-mute", "Toggle Mute", Some("CTRL+SHIFT+m")),
                make_shortcut("push-to-talk", "Push to Talk", Some("ALT+v")),
            ],
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(bind_code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(prompt.call_count(), 1);
    let bound_wire: Vec<(String, HashMap<String, OwnedValue>)> = bind_res
        .get("shortcuts")
        .expect("shortcuts")
        .clone()
        .try_into()
        .expect("decode");
    let trig0: &str = (&bound_wire[0].1["trigger_description"])
        .try_into()
        .expect("str");
    let trig1: &str = (&bound_wire[1].1["trigger_description"])
        .try_into()
        .expect("str");
    assert_eq!(trig0, "CTRL+ALT+m");
    assert_eq!(trig1, "BTN_SIDE");

    let _ = sess_reg
        .close_session(s1.as_str(), false, HashMap::new())
        .await;

    let h3 = validate_object_path("/org/freedesktop/portal/desktop/request/1/gs3").expect("h3");
    let s2 = validate_object_path("/org/freedesktop/portal/desktop/session/1/gs2").expect("s2");
    let _ = backend
        .create_session(
            None,
            Some(":1.88".to_owned()),
            h3.clone(),
            s2.clone(),
            "com.discordapp.Discord".to_owned(),
            HashMap::new(),
        )
        .await;
    let (list_code, list_res) = backend.list_shortcuts(Some(":1.88"), &h3, &s2);
    assert_eq!(list_code, PORTAL_RESPONSE_SUCCESS);
    let listed: Vec<(String, HashMap<String, OwnedValue>)> = list_res["shortcuts"]
        .clone()
        .try_into()
        .expect("decode list");
    assert_eq!(listed.len(), 2);

    let h4 = validate_object_path("/org/freedesktop/portal/desktop/request/1/gs4").expect("h4");
    let (rebind_code, _) = backend
        .bind_shortcuts(
            PortalCallContext::local_caller(":1.88"),
            h4,
            s2.clone(),
            vec![
                make_shortcut("toggle-mute", "Toggle Mute", Some("CTRL+SHIFT+m")),
                make_shortcut("push-to-talk", "Push to Talk", Some("ALT+v")),
            ],
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(rebind_code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        prompt.call_count(),
        1,
        "already-saved shortcut IDs must auto-approve without prompting"
    );

    let h5 = validate_object_path("/org/freedesktop/portal/desktop/request/1/gs5").expect("h5");
    let _ = backend
        .bind_shortcuts(
            PortalCallContext::local_caller(":1.88"),
            h5,
            s2,
            vec![
                make_shortcut("toggle-mute", "Toggle Mute", Some("CTRL+SHIFT+m")),
                make_shortcut("overlay-lock", "Overlay Lock", Some("CTRL+ALT+o")),
            ],
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(
        prompt.call_count(),
        2,
        "newly introduced shortcut ID must trigger approval prompt"
    );
}

#[tokio::test]
async fn cancelled_and_unavailable_prompts_fail_closed() {
    let req_reg = RequestRegistry::new();
    let sess_reg = SessionRegistry::new();
    let bridge = Arc::new(RecordingBridge::new());
    let store = AppShortcutsStore::in_memory(AppShortcutsConfig::default());

    for prompt in [
        Arc::new(MockPromptClient::cancelling()) as Arc<dyn GlobalShortcutsPromptClient>,
        Arc::new(UnavailableShortcutsPromptClient) as Arc<dyn GlobalShortcutsPromptClient>,
    ] {
        let backend = GlobalShortcutsBackend::with_deps(
            req_reg.clone(),
            sess_reg.clone(),
            Arc::clone(&bridge) as Arc<dyn GlobalShortcutsBridge>,
            store.clone(),
            prompt,
        );
        let h1 = validate_object_path("/org/freedesktop/portal/desktop/request/1/fc1").expect("h1");
        let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/fc1").expect("s1");
        let _ = backend
            .create_session(
                None,
                Some(":1.42".to_owned()),
                h1,
                s1.clone(),
                "org.example.App".to_owned(),
                HashMap::new(),
            )
            .await;
        let h2 = validate_object_path("/org/freedesktop/portal/desktop/request/1/fc2").expect("h2");
        let (code, _) = backend
            .bind_shortcuts(
                PortalCallContext::local_caller(":1.42"),
                h2,
                s1.clone(),
                vec![make_shortcut("act", "Action", Some("CTRL+ALT+a"))],
                String::new(),
                HashMap::new(),
            )
            .await;
        assert_eq!(code, PORTAL_RESPONSE_CANCELLED);
        assert!(store.load().apps.is_empty());
        let _ = sess_reg
            .close_session(s1.as_str(), false, HashMap::new())
            .await;
    }
}

#[tokio::test]
async fn configure_shortcuts_and_revocation_update_store_and_session() {
    let req_reg = RequestRegistry::new();
    let sess_reg = SessionRegistry::new();
    let bridge = Arc::new(RecordingBridge::new());
    let store = AppShortcutsStore::in_memory(AppShortcutsConfig::default());
    let prompt = Arc::new(MockPromptClient::approving(Some(vec![
        ShortcutApprovalDecision {
            id: "ptt".to_owned(),
            trigger: "BTN_EXTRA".to_owned(),
            enabled: true,
        },
    ])));
    let backend = GlobalShortcutsBackend::with_deps(
        req_reg,
        sess_reg.clone(),
        Arc::clone(&bridge) as Arc<dyn GlobalShortcutsBridge>,
        store.clone(),
        Arc::clone(&prompt) as Arc<dyn GlobalShortcutsPromptClient>,
    );

    let h1 = validate_object_path("/org/freedesktop/portal/desktop/request/1/cf1").expect("h1");
    let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/cf1").expect("s1");
    let tx = bridge.insert_event_channel(s1.as_str());
    let _ = backend
        .create_session(
            None,
            Some(":1.50".to_owned()),
            h1,
            s1.clone(),
            "org.example.Voice".to_owned(),
            HashMap::new(),
        )
        .await;
    let h2 = validate_object_path("/org/freedesktop/portal/desktop/request/1/cf2").expect("h2");
    let _ = backend
        .bind_shortcuts(
            PortalCallContext::local_caller(":1.50"),
            h2,
            s1.clone(),
            vec![make_shortcut("ptt", "Push to Talk", Some("BTN_SIDE"))],
            String::new(),
            HashMap::new(),
        )
        .await;

    *prompt
        .next_decision
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(vec![ShortcutApprovalDecision {
            id: "ptt".to_owned(),
            trigger: "CTRL+ALT+v".to_owned(),
            enabled: true,
        }]);
    assert!(
        backend
            .configure_shortcuts_and_wait(
                PortalCallContext::local_caller(":1.50"),
                s1.clone(),
                String::new(),
                HashMap::new(),
            )
            .await
    );
    assert_eq!(
        backend
            .shortcuts_for_session(s1.as_str())
            .expect("session shortcuts present")[0]
            .trigger_description,
        "CTRL+ALT+v"
    );

    tx.send(PortalHotkeyEvent::Revoked {
        shortcut_id: "ptt".to_owned(),
        reason: PORTAL_DENY_REASON_REVOKED,
        message: "revoked by user".to_owned(),
    })
    .expect("send revoke");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        backend
            .shortcuts_for_session(s1.as_str())
            .expect("session shortcuts present")[0]
            .trigger_description,
        ""
    );
    assert!(
        !store
            .load()
            .get("org.example.Voice", "ptt")
            .expect("saved ptt shortcut present")
            .enabled
    );
    assert_eq!(
        *bridge
            .unbound_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec![(
            s1.to_string(),
            "org.example.Voice".to_owned(),
            "ptt".to_owned(),
        )]
    );
}

#[test]
fn dbus_interface_exposes_global_shortcuts_v2_contract() {
    use zbus::object_server::Interface;

    let iface = GlobalShortcutsDbusInterface {
        backend: GlobalShortcutsBackend::with_bridge(
            RequestRegistry::new(),
            SessionRegistry::new(),
            Arc::new(RecordingBridge::new()),
        ),
    };
    assert_eq!(
        GlobalShortcutsDbusInterface::name(),
        crate::PORTAL_GLOBAL_SHORTCUTS_INTERFACE
    );
    assert_eq!(iface.version(), 2);
    assert_eq!(iface.version(), GLOBAL_SHORTCUTS_VERSION);

    let mut xml = String::new();
    iface.introspect_to_writer(&mut xml, 0);
    for symbol in [
        "CreateSession",
        "ListShortcuts",
        "BindShortcuts",
        "ConfigureShortcuts",
        "Activated",
        "Deactivated",
        "ShortcutsChanged",
    ] {
        assert!(xml.contains(symbol), "missing `{symbol}` in XML: {xml}");
    }
    assert!(
        xml.contains("name=\"version\" type=\"u\" access=\"read\""),
        "missing version property in XML: {xml}"
    );
}

#[tokio::test]
async fn configure_shortcuts_reconciles_sibling_session_for_same_app() {
    let dir = TempDirGuard::new("sibling-reconcile");
    let store = AppShortcutsStore::at_path(dir.path().join("app-shortcuts.toml"));
    let bridge = Arc::new(RecordingBridge::new());
    let prompt = Arc::new(MockPromptClient::approving(Some(vec![
        ShortcutApprovalDecision {
            id: "overlay".to_owned(),
            trigger: "F9".to_owned(),
            enabled: true,
        },
    ])));
    let backend = GlobalShortcutsBackend::with_deps(
        RequestRegistry::new(),
        SessionRegistry::new(),
        Arc::clone(&bridge) as Arc<dyn GlobalShortcutsBridge>,
        store,
        Arc::clone(&prompt) as Arc<dyn GlobalShortcutsPromptClient>,
    );
    let h1 = validate_object_path("/org/freedesktop/portal/desktop/request/1/sr1").expect("h1");
    let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/sr1").expect("s1");
    let h2 = validate_object_path("/org/freedesktop/portal/desktop/request/1/sr2").expect("h2");
    let s2 = validate_object_path("/org/freedesktop/portal/desktop/session/1/sr2").expect("s2");
    let _ = backend
        .create_session(
            None,
            Some(":1.60".to_owned()),
            h1,
            s1.clone(),
            "org.example.Sibling".to_owned(),
            HashMap::new(),
        )
        .await;
    let _ = backend
        .create_session(
            None,
            Some(":1.61".to_owned()),
            h2.clone(),
            s2.clone(),
            "org.example.Sibling".to_owned(),
            HashMap::new(),
        )
        .await;
    let mut opts = HashMap::new();
    opts.insert(
        "preferred_trigger".to_owned(),
        OwnedValue::from(Str::from("F9".to_owned())),
    );
    let (code, _) = backend
        .bind_shortcuts(
            PortalCallContext::local_caller(":1.61"),
            h2,
            s2.clone(),
            vec![("overlay".to_owned(), opts)],
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    assert_eq!(
        backend.shortcuts_for_session(s2.as_str()).expect("s2")[0].trigger_description,
        "F9"
    );

    *prompt
        .next_decision
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(vec![ShortcutApprovalDecision {
            id: "overlay".to_owned(),
            trigger: "F9".to_owned(),
            enabled: false,
        }]);
    assert!(
        backend
            .configure_shortcuts_and_wait(
                PortalCallContext::local_caller(":1.60"),
                s1,
                String::new(),
                HashMap::new(),
            )
            .await
    );
    assert_eq!(
        backend.shortcuts_for_session(s2.as_str()).expect("s2")[0].trigger_description,
        "",
        "sibling session must be cleared when ConfigureShortcuts disables shared app shortcut"
    );
}

#[tokio::test]
async fn bind_failed_and_non_user_revoked_unbind_from_bridge() {
    let req_reg = RequestRegistry::new();
    let sess_reg = SessionRegistry::new();
    let bridge = Arc::new(RecordingBridge::new());
    let store = AppShortcutsStore::in_memory(AppShortcutsConfig::default());
    let prompt = Arc::new(MockPromptClient::approving(Some(vec![
        ShortcutApprovalDecision {
            id: "ptt".to_owned(),
            trigger: "BTN_SIDE".to_owned(),
            enabled: true,
        },
        ShortcutApprovalDecision {
            id: "ov".to_owned(),
            trigger: "BTN_EXTRA".to_owned(),
            enabled: true,
        },
    ])));
    let backend = GlobalShortcutsBackend::with_deps(
        req_reg,
        sess_reg,
        Arc::clone(&bridge) as Arc<dyn GlobalShortcutsBridge>,
        store.clone(),
        Arc::clone(&prompt) as Arc<dyn GlobalShortcutsPromptClient>,
    );
    let h1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/bf_1").expect("h1");
    let s1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/bf_1").expect("s1");
    let tx = bridge.insert_event_channel(s1.as_str());
    let (code, _) = backend
        .create_session(
            None,
            Some(":1.70".to_owned()),
            h1,
            s1.clone(),
            "org.example.BindFail".to_owned(),
            HashMap::new(),
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    let h2 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/bf_2").expect("h2");
    let mut o1 = HashMap::new();
    o1.insert(
        "preferred_trigger".to_owned(),
        OwnedValue::from(Str::from("BTN_SIDE".to_owned())),
    );
    let mut o2 = HashMap::new();
    o2.insert(
        "preferred_trigger".to_owned(),
        OwnedValue::from(Str::from("BTN_EXTRA".to_owned())),
    );
    let (code, _) = backend
        .bind_shortcuts(
            PortalCallContext::local_caller(":1.70"),
            h2,
            s1.clone(),
            vec![("ptt".to_owned(), o1), ("ov".to_owned(), o2)],
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    tx.send(PortalHotkeyEvent::BindFailed {
        shortcut_id: "ptt".to_owned(),
        reason: 1,
        message: "already bound".to_owned(),
    })
    .expect("send bind_failed");
    tx.send(PortalHotkeyEvent::Revoked {
        shortcut_id: "ov".to_owned(),
        reason: 0,
        message: "not permitted".to_owned(),
    })
    .expect("send revoked");
    tokio::time::sleep(Duration::from_millis(40)).await;

    let unbound = bridge
        .unbound_events
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert!(
        unbound
            .iter()
            .any(|(s, a, id)| s == s1.as_str() && a == "org.example.BindFail" && id == "ptt"),
        "BindFailed must unbind from bridge desired state: {unbound:?}"
    );
    assert!(
        unbound
            .iter()
            .any(|(s, a, id)| s == s1.as_str() && a == "org.example.BindFail" && id == "ov"),
        "non-user Revoked must unbind from bridge desired state: {unbound:?}"
    );
    assert!(
        store
            .load()
            .get("org.example.BindFail", "ov")
            .is_some_and(|e| e.enabled),
        "non-user Revoked must not persist enabled = false"
    );
}
