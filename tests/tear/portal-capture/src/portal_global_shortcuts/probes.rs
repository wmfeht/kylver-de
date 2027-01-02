// SPDX-License-Identifier: MIT

use std::{
    os::{
        fd::AsFd,
        unix::net::{UnixListener, UnixStream},
    },
    sync::{Arc, Mutex},
    time::Duration,
};

use kylver_compositor::{
    hotkeys::{BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_TASK},
    portal_bridge::MAX_PORTAL_HOTKEY_SESSIONS,
    security_context::SecurityContextHost,
    state::ClientState,
};
use kylver_protocol::wayland::client::{
    kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
    kylver_portal_hotkey_session_v1::{
        self, DenyReason as PortalDenyReason, KylverPortalHotkeySessionV1,
    },
    xx_hotkey_v1::{DenyReason as XxDenyReason, Modifier},
};
use smithay::input::keyboard::xkb;
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, backend::protocol::ProtocolError,
    delegate_noop, protocol::wl_registry,
};

use kylver_tear_support::portal::CompositorServer;
use kylver_tear_support::wayland::RegistryOnlyClient;

use super::clients::XxPeer;

fn has_deny(events: &[(u32, String)], expected: XxDenyReason) -> bool {
    events.iter().any(|(code, _)| *code == expected as u32)
}

fn pump_peer(server: &mut CompositorServer, peer: &mut XxPeer) -> Result<(), String> {
    for _ in 0..4 {
        peer.flush_out();
        server.pump_once()?;
        peer.read_in();
    }
    Ok(())
}

pub fn probe_security_context_gating(
    server: &mut CompositorServer,
) -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("sandbox-tmp".to_owned(), e.to_string()))?;
    let sandbox_sock = dir.path().join("sandbox.sock");
    let listener = UnixListener::bind(&sandbox_sock)
        .map_err(|e| ("sandbox-bind".to_owned(), e.to_string()))?;
    let (close_read, close_write) =
        std::io::pipe().map_err(|e| ("sandbox-pipe".to_owned(), e.to_string()))?;
    let mut sec_host =
        SecurityContextHost::new().map_err(|e| ("sec-ctx-host".to_owned(), e.to_string()))?;
    let mut host =
        XxPeer::connect(server, "org.tear.Host").map_err(|e| ("sandbox-host".to_owned(), e))?;
    if host.data.globals.get("xx_hotkey_manager_v1") != Some(&1) {
        return Err((
            "missing-xx-hotkey".to_owned(),
            format!(
                "host missing xx_hotkey_manager_v1 v1: {:?}",
                host.data.globals
            ),
        ));
    }
    if host
        .data
        .globals
        .contains_key("kylver_portal_bridge_manager_v1")
    {
        return Err((
            "non-portal-saw-bridge".to_owned(),
            format!(
                "ordinary XxPeer must not see kylver_portal_bridge_manager_v1: {:?}",
                host.data.globals
            ),
        ));
    }
    let (global_name, global_version) = kylver_tear_support::portal::find_portal_bridge_global(
        &mut server.display,
        &mut server.state,
    )?;
    if global_version < 3 {
        return Err((
            "missing-bridge-v3".to_owned(),
            format!(
                "trusted_portal missing kylver_portal_bridge_manager_v1 >= v3: got v{global_version}"
            ),
        ));
    }
    kylver_tear_support::portal::assert_client_cannot_see_or_bind_portal_bridge(
        &mut server.display,
        &mut server.state,
        ClientState::default(),
        "unsandboxed-non-portal",
        global_name,
        global_version,
    )?;
    kylver_tear_support::portal::assert_client_cannot_see_or_bind_portal_bridge(
        &mut server.display,
        &mut server.state,
        ClientState::trusted_shell(),
        "trusted-shell-non-portal",
        global_name,
        global_version,
    )?;
    let sec_mgr = host.data.sec_ctx_mgr.clone().ok_or_else(|| {
        (
            "missing-sec-ctx".to_owned(),
            "no wp_security_context_manager_v1".to_owned(),
        )
    })?;
    let ctx = sec_mgr.create_listener(listener.as_fd(), close_read.as_fd(), &host.qh, ());
    ctx.set_sandbox_engine("flatpak".to_owned());
    ctx.set_app_id("org.example.Sandboxed".to_owned());
    ctx.set_instance_id("tear-880".to_owned());
    ctx.commit();
    ctx.destroy();
    drop(listener);
    drop(close_read);

    pump_peer(server, &mut host).map_err(|e| ("sandbox-commit".to_owned(), e))?;
    let dh = server.display.handle();
    sec_host.poll(&mut server.state, &dh);

    let sbx_stream = UnixStream::connect(&sandbox_sock)
        .map_err(|e| ("sandbox-conn".to_owned(), e.to_string()))?;
    let sbx_conn = Connection::from_socket(sbx_stream)
        .map_err(|e| ("sandbox-wl".to_owned(), e.to_string()))?;
    let mut sbx_q: EventQueue<RegistryOnlyClient> = sbx_conn.new_event_queue();
    let _reg = sbx_conn.display().get_registry(&sbx_q.handle(), ());
    let mut sbx_data = RegistryOnlyClient::default();
    let _ = sbx_conn.flush();
    for _ in 0..8 {
        sec_host.poll(&mut server.state, &dh);
        let _ = server.pump_once();
        let _ = sbx_q.dispatch_pending(&mut sbx_data);
        if let Some(guard) = sbx_q.prepare_read() {
            let _ = guard.read();
        }
        let _ = sbx_q.dispatch_pending(&mut sbx_data);
    }

    if !sbx_data.globals.contains("wl_compositor") {
        return Err((
            "sandbox-missing-wl".to_owned(),
            format!("sandbox missing wl_compositor: {:?}", sbx_data.globals),
        ));
    }
    if sbx_data.globals.contains("xx_hotkey_manager_v1")
        || sbx_data.globals.contains("kylver_portal_bridge_manager_v1")
    {
        return Err((
            "sandbox-leak".to_owned(),
            format!(
                "sandboxed client must not see xx_hotkey_manager_v1 or kylver_portal_bridge_manager_v1: {:?}",
                sbx_data.globals
            ),
        ));
    }
    drop(sbx_conn);
    drop(close_write);
    sec_host.poll(&mut server.state, &dh);
    let _ = server.pump_once();
    Ok(())
}

pub fn probe_trigger_policy_matrix(server: &mut CompositorServer) -> Result<(), (String, String)> {
    let mut peer = XxPeer::connect(server, "org.tear.PolicyProbe")
        .map_err(|e| ("policy-connect".to_owned(), e))?;
    let mgr = peer.data.xx_mgr.clone().ok_or_else(|| {
        (
            "policy-no-mgr".to_owned(),
            "missing xx_hotkey_manager_v1".to_owned(),
        )
    })?;

    let denied_btns = [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, 0x118];
    for (idx, btn) in denied_btns.into_iter().enumerate() {
        let slot = u8::try_from(idx).unwrap_or(0);
        let hk = mgr.create_hotkey(&peer.qh, slot);
        hk.set_button_trigger(btn, if idx == 0 { Modifier::Ctrl as u32 } else { 0 });
        pump_peer(server, &mut peer).map_err(|e| ("policy-btn-pump".to_owned(), e))?;
        let ev = peer.drain_slot(slot);
        if !has_deny(&ev.revoked, XxDenyReason::NotPermitted) {
            return Err((
                "unsafe-button-allowed".to_owned(),
                format!(
                    "button {btn:#x} must be denied with not_permitted, got {:?}",
                    ev.revoked
                ),
            ));
        }
        hk.destroy();
    }

    let denied_keys: &[(u32, u32, XxDenyReason)] = &[
        (b'a' as u32, 0, XxDenyReason::NotPermitted),
        (
            b'a' as u32,
            Modifier::Shift as u32,
            XxDenyReason::NotPermitted,
        ),
        (xkb::keysyms::KEY_space, 0, XxDenyReason::NotPermitted),
        (0xfe51, 0, XxDenyReason::NotPermitted),
        (
            0xfe51,
            Modifier::Ctrl as u32 | Modifier::Alt as u32,
            XxDenyReason::NotPermitted,
        ),
        (0, Modifier::Ctrl as u32, XxDenyReason::Unknown),
    ];
    for (idx, &(sym, mods, expected)) in denied_keys.iter().enumerate() {
        let slot = u8::try_from(10 + idx).unwrap_or(10);
        let hk = mgr.create_hotkey(&peer.qh, slot);
        hk.set_key_trigger(sym, mods);
        pump_peer(server, &mut peer).map_err(|e| ("policy-key-pump".to_owned(), e))?;
        let ev = peer.drain_slot(slot);
        if !has_deny(&ev.revoked, expected) {
            return Err((
                "unsafe-key-allowed".to_owned(),
                format!(
                    "key sym={sym:#x} mods={mods} expected {expected:?}, got {:?}",
                    ev.revoked
                ),
            ));
        }
        hk.destroy();
    }

    let allowed_btns = [BTN_FORWARD, BTN_BACK, BTN_TASK];
    let allowed_keys = [
        (xkb::keysyms::KEY_F24, 0),
        (xkb::keysyms::KEY_KP_Enter, 0),
        (xkb::keysyms::KEY_XF86Launch5, 0),
        (xkb::keysyms::KEY_Home, 0),
    ];
    let base_count = server.state.hotkeys.len();
    let mut created = Vec::new();
    for (idx, btn) in allowed_btns.into_iter().enumerate() {
        let slot = u8::try_from(30 + idx).unwrap_or(30);
        let hk = mgr.create_hotkey(&peer.qh, slot);
        hk.set_button_trigger(btn, 0);
        created.push((slot, hk));
    }
    for (idx, &(sym, mods)) in allowed_keys.iter().enumerate() {
        let slot = u8::try_from(40 + idx).unwrap_or(40);
        let hk = mgr.create_hotkey(&peer.qh, slot);
        hk.set_key_trigger(sym, mods);
        created.push((slot, hk));
    }
    let hk_media_conflict = mgr.create_hotkey(&peer.qh, 49);
    hk_media_conflict.set_key_trigger(xkb::keysyms::KEY_XF86AudioMute, 0);
    pump_peer(server, &mut peer).map_err(|e| ("policy-allow-pump".to_owned(), e))?;
    let media_ev = peer.drain_slot(49);
    if !has_deny(&media_ev.revoked, XxDenyReason::AlreadyBound) {
        return Err((
            "compositor-media-bind-allowed".to_owned(),
            format!(
                "bundled XF86AudioMute must return already_bound, got {:?}",
                media_ev.revoked
            ),
        ));
    }
    hk_media_conflict.destroy();
    let expected_total = base_count + created.len();
    if server.state.hotkeys.len() != expected_total {
        let revoked: Vec<_> = created
            .iter()
            .map(|(s, _)| (*s, peer.drain_slot(*s).revoked))
            .collect();
        return Err((
            "safe-trigger-denied".to_owned(),
            format!(
                "expected {expected_total} hotkeys, got {}; revoked={revoked:?}",
                server.state.hotkeys.len()
            ),
        ));
    }
    for (_, hk) in created {
        hk.destroy();
    }
    pump_peer(server, &mut peer).map_err(|e| ("policy-cleanup".to_owned(), e))?;

    // Invalid app_id containing control char must raise invalid_app_id protocol error.
    let mut bad_peer =
        XxPeer::connect(server, "org.tear.Bad").map_err(|e| ("bad-app-connect".to_owned(), e))?;
    let bad_mgr = bad_peer.data.xx_mgr.clone().expect("xx_mgr");
    bad_mgr.set_app_id("bad\napp".to_owned());
    let _ = bad_peer.conn.flush();
    for _ in 0..4 {
        let _ = server.pump_once();
        bad_peer.read_in();
        if bad_peer.conn.protocol_error().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    match bad_peer.conn.protocol_error() {
        Some(ProtocolError {
            code: 1,
            object_interface,
            ..
        }) if object_interface == "xx_hotkey_manager_v1" => Ok(()),
        other => Err((
            "bad-app-id-error".to_owned(),
            format!("expected invalid_app_id (code 1), got {other:?}"),
        )),
    }
}

#[derive(Default)]
struct PortalCapClient {
    mgr: Option<KylverPortalBridgeManagerV1>,
    bind_failures: Arc<Mutex<Vec<(String, u32)>>>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for PortalCapClient {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "kylver_portal_bridge_manager_v1"
            && state.mgr.is_none()
        {
            state.mgr = Some(registry.bind(name, version.min(3), qh, ()));
        }
    }
}

impl Dispatch<KylverPortalHotkeySessionV1, ()> for PortalCapClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverPortalHotkeySessionV1,
        event: kylver_portal_hotkey_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let kylver_portal_hotkey_session_v1::Event::BindFailed {
            shortcut_id,
            reason,
            ..
        } = event
        {
            let raw = match reason {
                WEnum::Value(val) => val as u32,
                WEnum::Unknown(raw) => raw,
            };
            state
                .bind_failures
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((shortcut_id, raw));
        }
    }
}

delegate_noop!(PortalCapClient: ignore KylverPortalBridgeManagerV1);

pub fn probe_bridge_limits_and_cleanup(
    server: &mut CompositorServer,
) -> Result<(), (String, String)> {
    let base_sessions = server.state.portal_bridge.hotkey_session_count();
    let conn = kylver_tear_support::wayland::connect_pair(
        &mut server.display,
        ClientState::trusted_portal(),
    )
    .map_err(|e| ("cap-connect".to_owned(), e))?;
    let mut queue = conn.new_event_queue::<PortalCapClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut cli = PortalCapClient::default();
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut server.display, &mut server.state),
    )
    .map_err(|e| ("cap-reg-pump".to_owned(), e))?;
    let mgr = cli.mgr.clone().ok_or_else(|| {
        (
            "cap-no-mgr".to_owned(),
            "trusted_portal missing bridge mgr".to_owned(),
        )
    })?;
    let remaining = MAX_PORTAL_HOTKEY_SESSIONS.saturating_sub(base_sessions);
    let mut handles = Vec::with_capacity(remaining);
    for idx in 0..remaining {
        handles.push(mgr.create_hotkey_session(format!("org.tear.Cap{idx}"), &qh, ()));
    }
    let overflow = mgr.create_hotkey_session("org.tear.Overflow".to_owned(), &qh, ());
    overflow.bind_shortcut(
        "overflow_sc".to_owned(),
        "Overflow".to_owned(),
        "F24".to_owned(),
    );
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut server.display, &mut server.state),
    )
    .map_err(|e| ("cap-fill-pump".to_owned(), e))?;
    if let Some(err) = conn.protocol_error() {
        return Err((
            "cap-fatal-error".to_owned(),
            format!("hotkey session limit must be non-fatal, got protocol error: {err:?}"),
        ));
    }
    let failures = cli
        .bind_failures
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if !failures
        .iter()
        .any(|(id, code)| id == "overflow_sc" && *code == PortalDenyReason::LimitExceeded as u32)
    {
        return Err((
            "cap-missing-limit-exceeded".to_owned(),
            format!("expected bind_failed LimitExceeded for overflow session, got {failures:?}"),
        ));
    }
    drop(overflow);
    drop(handles);
    drop(mgr);
    drop(cli);
    drop(queue);
    drop(conn);
    for _ in 0..8 {
        let _ = server.pump_once();
        if server.state.portal_bridge.hotkey_session_count() == base_sessions {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if server.state.portal_bridge.hotkey_session_count() != base_sessions {
        return Err((
            "cap-session-leak".to_owned(),
            format!(
                "hotkey sessions leaked: got {} want {base_sessions}",
                server.state.portal_bridge.hotkey_session_count()
            ),
        ));
    }

    // Dead xx_hotkey_v1 record pruning: disconnect owner, then allocate a new handle and rebind.
    let mut p1 =
        XxPeer::connect(server, "org.tear.Prune1").map_err(|e| ("prune-p1".to_owned(), e))?;
    let m1 = p1.data.xx_mgr.clone().expect("xx_mgr");
    let hk1 = m1.create_hotkey(&p1.qh, 1);
    hk1.set_key_trigger(
        xkb::keysyms::KEY_F23,
        Modifier::Ctrl as u32 | Modifier::Alt as u32,
    );
    pump_peer(server, &mut p1).map_err(|e| ("prune-p1-pump".to_owned(), e))?;
    drop(hk1);
    drop(p1);
    let mut p2 =
        XxPeer::connect(server, "org.tear.Prune2").map_err(|e| ("prune-p2".to_owned(), e))?;
    let m2 = p2.data.xx_mgr.clone().expect("xx_mgr");
    let hk2 = m2.create_hotkey(&p2.qh, 2);
    hk2.set_key_trigger(
        xkb::keysyms::KEY_F23,
        Modifier::Ctrl as u32 | Modifier::Alt as u32,
    );
    pump_peer(server, &mut p2).map_err(|e| ("prune-p2-pump".to_owned(), e))?;
    let ev2 = p2.drain_slot(2);
    if !ev2.revoked.is_empty() {
        return Err((
            "prune-stale-record".to_owned(),
            format!(
                "rebind after dead xx_hotkey_v1 was denied: {:?}",
                ev2.revoked
            ),
        ));
    }
    hk2.destroy();
    pump_peer(server, &mut p2).map_err(|e| ("prune-cleanup".to_owned(), e))?;
    Ok(())
}
