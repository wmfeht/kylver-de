// SPDX-License-Identifier: MIT

use std::{collections::HashMap, sync::Arc};

use kylver_compositor::{
    hotkeys::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_SIDE},
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Size};
use kylver_portal::{
    GlobalShortcutsBackend, RequestRegistry, SessionRegistry,
    global_shortcuts::{
        AppShortcutsStore, GLOBAL_SHORTCUTS_VERSION, GlobalShortcutsBridge,
        GlobalShortcutsPromptClient, PromptFuture, ShortcutApprovalDecision, ShortcutApprovalItem,
        ShortcutDescriptor, ShortcutsPromptError, UnavailableShortcutsPromptClient,
    },
    request::{
        PORTAL_RESPONSE_CANCELLED, PORTAL_RESPONSE_SUCCESS, PortalCallContext, RequestCancelToken,
        validate_object_path,
    },
};
use kylver_protocol::wayland::client::xx_hotkey_v1::{DenyReason as XxDenyReason, Modifier};
use kylver_tokens::AppShortcutsConfig;
use serde::{Deserialize, Serialize};
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    reexports::wayland_server::Display,
    wayland::security_context::SecurityContext,
};
use tear_host::Failure;
use zbus::zvariant::{OwnedValue, Str};

use super::{
    actions::GlobalShortcutsAction,
    clients::{ConnectedClient, has_deny_reason},
};

const EV_A: u32 = 30;
const EV_M: u32 = 50;
const EV_LEFTCTRL: u32 = 29;
const EV_LEFTALT: u32 = 56;
const EV_LEFTSHIFT: u32 = 42;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortalGlobalShortcutsSnap {
    pub active_hotkeys: usize,
    pub portal_sessions: usize,
    pub has_error: bool,
}

pub struct PortalGlobalShortcutsApp {
    display: Display<KylverState>,
    state: KylverState,
    rt: tokio::runtime::Runtime,
    pub err: Option<(String, String)>,
}

impl PortalGlobalShortcutsApp {
    pub fn open() -> Result<Self, Failure> {
        let display = Display::new().map_err(|e| Failure::assert("display-init", e.to_string()))?;
        let state = KylverState::new(
            display.handle(),
            "tear-portal-global-shortcuts".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .map_err(|e| Failure::assert("compositor-init", e.to_string()))?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", e.to_string()))?;
        Ok(Self {
            display,
            state,
            rt,
            err: None,
        })
    }

    pub fn snapshot(&self) -> PortalGlobalShortcutsSnap {
        PortalGlobalShortcutsSnap {
            active_hotkeys: self.state.hotkeys.len(),
            portal_sessions: self.state.portal_bridge.hotkey_session_count(),
            has_error: self.err.is_some(),
        }
    }

    fn fail(&mut self, name: &str, msg: impl Into<String>) {
        if self.err.is_none() {
            self.err = Some((name.to_owned(), msg.into()));
        }
    }

    pub fn step(&mut self, action: GlobalShortcutsAction) {
        if self.err.is_some() {
            return;
        }
        let res = match action {
            GlobalShortcutsAction::CheckSecurityContextGating => self.check_security_context(),
            GlobalShortcutsAction::DenyUnsafeTriggers => self.check_unsafe_triggers(),
            GlobalShortcutsAction::BindXxKeyAndTrigger => self.check_xx_key_trigger(),
            GlobalShortcutsAction::EnforceExclusivityAndCompositorWins => {
                self.check_exclusivity_and_compositor()
            }
            GlobalShortcutsAction::LoneModifierTapAndTaint => self.check_lone_modifier_tap(),
            GlobalShortcutsAction::ButtonHotkeyRespectsLock => self.check_button_lock(),
            GlobalShortcutsAction::PortalSessionMultiplexingAndDisconnect => {
                self.check_portal_multiplexing()
            }
            GlobalShortcutsAction::PortalDbusV2Lifecycle => self.check_portal_dbus_v2(),
        };
        if let Err((name, msg)) = res {
            self.fail(&name, msg);
        }
    }

    fn check_security_context(&mut self) -> Result<(), (String, String)> {
        let regular = ConnectedClient::connect(
            &mut self.display,
            &mut self.state,
            Arc::new(ClientState::default()),
        )
        .map_err(|e| ("connect-regular".to_owned(), e))?;
        if !regular
            .data
            .globals
            .iter()
            .any(|(g, v)| g == "xx_hotkey_manager_v1" && *v == 1)
        {
            return Err((
                "missing-xx-hotkey".to_owned(),
                "non-sandboxed client must see xx_hotkey_manager_v1 v1".to_owned(),
            ));
        }
        if !regular
            .data
            .globals
            .iter()
            .any(|(g, v)| g == "kylver_portal_bridge_manager_v1" && *v == 3)
        {
            return Err((
                "missing-bridge-v3".to_owned(),
                "non-sandboxed client must see kylver_portal_bridge_manager_v1 v3".to_owned(),
            ));
        }

        let creator_id = regular._server_client.id();
        let ctx = SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.example.Sandboxed".to_owned()),
            instance_id: Some("tear".to_owned()),
            creator_client_id: creator_id,
        };
        let sandboxed = ConnectedClient::connect(
            &mut self.display,
            &mut self.state,
            Arc::new(ClientState::sandboxed(ctx)),
        )
        .map_err(|e| ("connect-sandbox".to_owned(), e))?;
        if sandboxed
            .data
            .globals
            .iter()
            .any(|(g, _)| g == "xx_hotkey_manager_v1" || g == "kylver_portal_bridge_manager_v1")
        {
            return Err((
                "sandbox-leak".to_owned(),
                format!(
                    "sandboxed client must not see hotkey or portal bridge globals: {:?}",
                    sandboxed.data.globals
                ),
            ));
        }
        Ok(())
    }

    fn check_unsafe_triggers(&mut self) -> Result<(), (String, String)> {
        let mut client = ConnectedClient::connect(
            &mut self.display,
            &mut self.state,
            Arc::new(ClientState::default()),
        )
        .map_err(|e| ("connect".to_owned(), e))?;
        let mgr = client.data.xx_mgr.clone().expect("xx_mgr");
        mgr.set_app_id("org.example.Unsafe".to_owned());

        for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
            client.clear_events();
            let hk = mgr.create_hotkey(&client.qh, ());
            hk.set_button_trigger(btn, 0);
            client.pump(&mut self.display, &mut self.state);
            if !has_deny_reason(&client.data.revoked, XxDenyReason::NotPermitted) {
                return Err((
                    "primary-button-allowed".to_owned(),
                    format!("button {btn:#x} must be denied with not_permitted"),
                ));
            }
            hk.destroy();
        }
        for sym in [b'a' as u32, 0xfe51 /* dead_acute */] {
            client.clear_events();
            let hk = mgr.create_hotkey(&client.qh, ());
            hk.set_key_trigger(sym, 0);
            client.pump(&mut self.display, &mut self.state);
            if !has_deny_reason(&client.data.revoked, XxDenyReason::NotPermitted) {
                return Err((
                    "unsafe-keysym-allowed".to_owned(),
                    format!("keysym {sym:#x} must be denied with not_permitted"),
                ));
            }
            hk.destroy();
        }
        client.pump(&mut self.display, &mut self.state);
        Ok(())
    }

    fn check_xx_key_trigger(&mut self) -> Result<(), (String, String)> {
        let mut client = ConnectedClient::connect(
            &mut self.display,
            &mut self.state,
            Arc::new(ClientState::default()),
        )
        .map_err(|e| ("connect".to_owned(), e))?;
        let mgr = client.data.xx_mgr.clone().expect("xx_mgr");
        mgr.set_app_id("com.discordapp.Discord".to_owned());
        let hk = mgr.create_hotkey(&client.qh, ());
        hk.set_key_trigger(b'm' as u32, Modifier::Ctrl as u32 | Modifier::Alt as u32);
        client.pump(&mut self.display, &mut self.state);

        self.state
            .handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Pressed, 100);
        self.state
            .handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Pressed, 101);
        self.state
            .handle_key_event(Keycode::new(EV_M + 8), KeyState::Pressed, 102);
        self.state
            .handle_key_event(Keycode::new(EV_M + 8), KeyState::Released, 110);
        self.state
            .handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Released, 111);
        self.state
            .handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Released, 112);
        client.pump(&mut self.display, &mut self.state);

        let triggered_ok = client.data.triggered.len() == 1
            && client.data.triggered[0].0 == 102
            && !client.data.triggered[0].1.is_empty();
        if !triggered_ok || client.data.released != vec![110] {
            return Err((
                "xx-key-trigger-mismatch".to_owned(),
                format!(
                    "unexpected triggered={:?} released={:?}",
                    client.data.triggered, client.data.released
                ),
            ));
        }
        hk.destroy();
        client.pump(&mut self.display, &mut self.state);
        Ok(())
    }

    fn check_exclusivity_and_compositor(&mut self) -> Result<(), (String, String)> {
        let mut c1 = ConnectedClient::connect(
            &mut self.display,
            &mut self.state,
            Arc::new(ClientState::default()),
        )
        .map_err(|e| ("connect-c1".to_owned(), e))?;
        let mut c2 = ConnectedClient::connect(
            &mut self.display,
            &mut self.state,
            Arc::new(ClientState::default()),
        )
        .map_err(|e| ("connect-c2".to_owned(), e))?;
        let mgr1 = c1.data.xx_mgr.clone().expect("xx_mgr1");
        let mgr2 = c2.data.xx_mgr.clone().expect("xx_mgr2");
        let hk1 = mgr1.create_hotkey(&c1.qh, ());
        hk1.set_key_trigger(b'k' as u32, Modifier::Ctrl as u32 | Modifier::Alt as u32);
        c1.pump(&mut self.display, &mut self.state);

        let hk2 = mgr2.create_hotkey(&c2.qh, ());
        hk2.set_key_trigger(b'k' as u32, Modifier::Ctrl as u32 | Modifier::Alt as u32);
        c2.pump(&mut self.display, &mut self.state);
        if !has_deny_reason(&c2.data.revoked, XxDenyReason::AlreadyBound) {
            return Err((
                "exclusivity-broken".to_owned(),
                format!(
                    "second client must get already_bound, got {:?}",
                    c2.data.revoked
                ),
            ));
        }
        hk1.destroy();
        hk2.destroy();
        c1.pump(&mut self.display, &mut self.state);
        c2.pump(&mut self.display, &mut self.state);
        Ok(())
    }

    fn check_lone_modifier_tap(&mut self) -> Result<(), (String, String)> {
        let mut client = ConnectedClient::connect(
            &mut self.display,
            &mut self.state,
            Arc::new(ClientState::default()),
        )
        .map_err(|e| ("connect".to_owned(), e))?;
        let mgr = client.data.xx_mgr.clone().expect("xx_mgr");
        let hk = mgr.create_hotkey(&client.qh, ());
        hk.set_key_trigger(smithay::input::keyboard::xkb::keysyms::KEY_Shift_L, 0);
        client.pump(&mut self.display, &mut self.state);

        self.state
            .handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 200);
        self.state
            .handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 210);
        client.pump(&mut self.display, &mut self.state);
        if client.data.triggered.len() != 1 || client.data.released != vec![210] {
            return Err((
                "lone-mod-missed".to_owned(),
                format!(
                    "expected lone Shift_L tap, got triggered={:?} released={:?}",
                    client.data.triggered, client.data.released
                ),
            ));
        }

        client.clear_events();
        self.state
            .handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Pressed, 220);
        self.state
            .handle_key_event(Keycode::new(EV_A + 8), KeyState::Pressed, 225);
        self.state
            .handle_key_event(Keycode::new(EV_A + 8), KeyState::Released, 226);
        self.state
            .handle_key_event(Keycode::new(EV_LEFTSHIFT + 8), KeyState::Released, 230);
        client.pump(&mut self.display, &mut self.state);
        if !client.data.triggered.is_empty() || !client.data.released.is_empty() {
            return Err((
                "tainted-lone-mod-fired".to_owned(),
                "tainted lone modifier tap must not trigger".to_owned(),
            ));
        }
        hk.destroy();
        client.pump(&mut self.display, &mut self.state);
        Ok(())
    }

    fn check_button_lock(&mut self) -> Result<(), (String, String)> {
        let mut client = ConnectedClient::connect(
            &mut self.display,
            &mut self.state,
            Arc::new(ClientState::default()),
        )
        .map_err(|e| ("connect".to_owned(), e))?;
        let mgr = client.data.xx_mgr.clone().expect("xx_mgr");
        let hk = mgr.create_hotkey(&client.qh, ());
        hk.set_button_trigger(BTN_SIDE, 0);
        client.pump(&mut self.display, &mut self.state);

        self.state
            .apply_pointer_button(BTN_SIDE, ButtonState::Pressed, 300);
        self.state.dispatch(Action::LockSession);
        self.state
            .apply_pointer_button(BTN_SIDE, ButtonState::Pressed, 310);
        self.state
            .apply_pointer_button(BTN_SIDE, ButtonState::Released, 320);
        client.pump(&mut self.display, &mut self.state);

        if client.data.triggered.len() != 1 || client.data.released.len() != 1 {
            return Err((
                "button-lock-mismatch".to_owned(),
                format!(
                    "expected 1 trigger + 1 lock release, got triggered={:?} released={:?}",
                    client.data.triggered, client.data.released
                ),
            ));
        }
        self.state.dispatch(Action::SessionUnlocked);
        hk.destroy();
        client.pump(&mut self.display, &mut self.state);
        Ok(())
    }

    fn check_portal_multiplexing(&mut self) -> Result<(), (String, String)> {
        let mut client = ConnectedClient::connect(
            &mut self.display,
            &mut self.state,
            Arc::new(ClientState::default()),
        )
        .map_err(|e| ("connect".to_owned(), e))?;
        let mgr = client.data.bridge_mgr.clone().expect("bridge_mgr v3");
        let s1 = mgr.create_hotkey_session("app.one".to_owned(), &client.qh, ());
        let s2 = mgr.create_hotkey_session("app.two".to_owned(), &client.qh, ());
        s1.bind_shortcut("ptt".to_owned(), "PTT".to_owned(), "BTN_SIDE".to_owned());
        s2.bind_shortcut("dup".to_owned(), "Dup".to_owned(), "BTN_SIDE".to_owned());
        client.pump(&mut self.display, &mut self.state);

        if client.data.portal_bound != vec![("ptt".to_owned(), "BTN_SIDE".to_owned())] {
            return Err((
                "portal-bind-failed".to_owned(),
                format!("unexpected portal_bound: {:?}", client.data.portal_bound),
            ));
        }
        if client.data.portal_failed.len() != 1 || client.data.portal_failed[0].1 != 1 {
            return Err((
                "portal-dup-not-rejected".to_owned(),
                format!(
                    "expected already_bound (1), got {:?}",
                    client.data.portal_failed
                ),
            ));
        }
        s1.destroy();
        s2.destroy();
        client.pump(&mut self.display, &mut self.state);
        if !self.state.hotkeys.is_empty() {
            return Err((
                "portal-destroy-leak".to_owned(),
                "destroying portal hotkey sessions must clear engine entries".to_owned(),
            ));
        }
        Ok(())
    }

    fn check_portal_dbus_v2(&mut self) -> Result<(), (String, String)> {
        struct NoopBridge;
        impl GlobalShortcutsBridge for NoopBridge {
            fn on_shortcuts_bound(&self, _: &str, _: &str, _: &[ShortcutDescriptor]) {}
            fn on_session_closed(&self, _: &str, _: &str) {}
        }
        struct ApproveAllPrompt;
        impl GlobalShortcutsPromptClient for ApproveAllPrompt {
            fn prompt_shortcuts<'a>(
                &'a self,
                _: &'a str,
                _: &'a str,
                _: bool,
                items: &'a [ShortcutApprovalItem],
                _: &'a RequestCancelToken,
            ) -> PromptFuture<'a, Result<Option<Vec<ShortcutApprovalDecision>>, ShortcutsPromptError>>
            {
                let decs = items
                    .iter()
                    .map(|item| ShortcutApprovalDecision {
                        id: item.id.clone(),
                        trigger: item.trigger.clone(),
                        enabled: item.enabled,
                    })
                    .collect();
                Box::pin(async move { Ok(Some(decs)) })
            }
        }
        if GLOBAL_SHORTCUTS_VERSION != 2 {
            return Err((
                "wrong-gs-version".to_owned(),
                format!("expected GLOBAL_SHORTCUTS_VERSION == 2, got {GLOBAL_SHORTCUTS_VERSION}"),
            ));
        }
        let store = AppShortcutsStore::in_memory(AppShortcutsConfig::default());
        let fail_backend = GlobalShortcutsBackend::with_deps(
            RequestRegistry::new(),
            SessionRegistry::new(),
            Arc::new(NoopBridge),
            store.clone(),
            Arc::new(UnavailableShortcutsPromptClient),
        );
        let h1 = validate_object_path("/org/freedesktop/portal/desktop/request/1/t1")
            .expect("valid request path h1");
        let s1 = validate_object_path("/org/freedesktop/portal/desktop/session/1/t1")
            .expect("valid session path s1");
        let mut opts = HashMap::new();
        opts.insert(
            "preferred_trigger".to_owned(),
            OwnedValue::from(Str::from("CTRL+ALT+v".to_owned())),
        );
        let code = self.rt.block_on(async {
            let _ = fail_backend
                .create_session(
                    None,
                    Some(":1.1".to_owned()),
                    h1.clone(),
                    s1.clone(),
                    "org.t".to_owned(),
                    HashMap::new(),
                )
                .await;
            fail_backend
                .bind_shortcuts(
                    PortalCallContext::local_caller(":1.1"),
                    h1,
                    s1,
                    vec![("ptt".to_owned(), opts.clone())],
                    String::new(),
                    HashMap::new(),
                )
                .await
                .0
        });
        if code != PORTAL_RESPONSE_CANCELLED {
            return Err((
                "prompt-not-fail-closed".to_owned(),
                format!("expected CANCELLED when prompt unavailable, got {code}"),
            ));
        }
        let ok_backend = GlobalShortcutsBackend::with_deps(
            RequestRegistry::new(),
            SessionRegistry::new(),
            Arc::new(NoopBridge),
            store,
            Arc::new(ApproveAllPrompt),
        );
        let h2 = validate_object_path("/org/freedesktop/portal/desktop/request/1/t2")
            .expect("valid request path h2");
        let s2 = validate_object_path("/org/freedesktop/portal/desktop/session/1/t2")
            .expect("valid session path s2");
        let ok_code = self.rt.block_on(async {
            let _ = ok_backend
                .create_session(
                    None,
                    Some(":1.2".to_owned()),
                    h2.clone(),
                    s2.clone(),
                    "org.t".to_owned(),
                    HashMap::new(),
                )
                .await;
            ok_backend
                .bind_shortcuts(
                    PortalCallContext::local_caller(":1.2"),
                    h2,
                    s2,
                    vec![("ptt".to_owned(), opts)],
                    String::new(),
                    HashMap::new(),
                )
                .await
                .0
        });
        if ok_code != PORTAL_RESPONSE_SUCCESS {
            return Err((
                "bind-failed".to_owned(),
                format!("expected SUCCESS when prompt approves, got {ok_code}"),
            ));
        }
        Ok(())
    }
}
