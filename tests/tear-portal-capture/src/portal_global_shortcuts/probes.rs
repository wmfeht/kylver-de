// SPDX-License-Identifier: MIT

use std::{
    os::{
        fd::AsFd,
        unix::net::{UnixListener, UnixStream},
    },
    time::Duration,
};

use kylver_compositor::{
    hotkeys::{BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_TASK},
    security_context::SecurityContextHost,
};
use kylver_protocol::wayland::client::xx_hotkey_v1::{DenyReason as XxDenyReason, Modifier};
use smithay::input::keyboard::xkb;
use tempfile::TempDir;
use wayland_client::{Connection, EventQueue, backend::protocol::ProtocolError};

use super::clients::{CompositorServer, RegistryOnlyData, XxPeer};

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
        .get("kylver_portal_bridge_manager_v1")
        .is_none_or(|&v| v < 3)
    {
        return Err((
            "missing-bridge-v3".to_owned(),
            format!(
                "host missing kylver_portal_bridge_manager_v1 >= v3: {:?}",
                host.data.globals
            ),
        ));
    }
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
    let mut sbx_q: EventQueue<RegistryOnlyData> = sbx_conn.new_event_queue();
    let _reg = sbx_conn.display().get_registry(&sbx_q.handle(), ());
    let mut sbx_data = RegistryOnlyData::default();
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
