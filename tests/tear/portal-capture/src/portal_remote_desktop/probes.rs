// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, HashMap},
    os::{
        fd::AsFd,
        unix::net::{UnixListener, UnixStream},
    },
    time::{Duration, Instant},
};

use kylver_compositor::security_context::SecurityContextHost;
use kylver_portal::{
    PORTAL_BUS_NAME, PORTAL_OBJECT_PATH, PORTAL_REMOTE_DESKTOP_INTERFACE,
    PORTAL_SCREENCAST_INTERFACE,
    portal_wayland::VirtualInputCommand,
    remote_desktop::{
        AVAILABLE_DEVICE_TYPES, DEVICE_TYPE_KEYBOARD, DEVICE_TYPE_POINTER, DEVICE_TYPE_TOUCHSCREEN,
        KeysymMapper, NormalizedInputEvent, REMOTE_DESKTOP_VERSION, RemoteDesktopBackend,
        RemoteInputTranslator, StreamRegion,
    },
    request::{PORTAL_RESPONSE_OTHER, PORTAL_RESPONSE_SUCCESS},
    restore_tokens::{
        MAX_STORE_FILE_BYTES, PERSIST_MODE_PERSISTENT, PersistMode, RestoreTargetKind,
        RestoreTargetSpec, RestoreTokenRecord, RestoreTokenStore,
    },
    screencast::match_restore_record_to_catalog,
    wayland_capture::{CaptureCatalog, CursorMode, OutputCatalogEntry},
};
use kylver_protocol::wayland::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::Error as VpError,
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
};
use reis::{ei, event::EiEvent};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::protocol::{Argument, Message},
    delegate_noop,
    protocol::{
        wl_output, wl_pointer,
        wl_registry::{self, WlRegistry},
    },
};
use zbus::{
    Connection as DbusConnection, Proxy as DbusProxy,
    zvariant::{OwnedObjectPath, OwnedValue},
};

use kylver_tear_support::portal::{CompositorServer, SurfacePeer};
use kylver_tear_support::wayland::RegistryOnlyClient;

use super::{
    actions::EV_LEFTSHIFT,
    clients::{DirectVpPeer, connect_and_focus, next_ei_event},
};

const SESSION_INTERFACE: &str = "org.freedesktop.impl.portal.Session";

#[derive(Default)]
struct RawGlobalRegistry {
    globals: BTreeMap<String, (u32, u32)>,
}

impl Dispatch<WlRegistry, ()> for RawGlobalRegistry {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.insert(interface, (name, version));
        }
    }
}

delegate_noop!(RawGlobalRegistry: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(RawGlobalRegistry: ignore ZwpVirtualKeyboardManagerV1);

fn pump_raw<T>(
    server: &mut CompositorServer,
    conn: &Connection,
    q: &mut EventQueue<T>,
    data: &mut T,
) {
    let _ = conn.flush();
    for _ in 0..6 {
        let _ = server.pump_once();
        let _ = q.dispatch_pending(data);
        if let Some(guard) = q.prepare_read() {
            let _ = guard.read();
        }
        let _ = q.dispatch_pending(data);
    }
}

fn assert_sandbox_cannot_bind(
    server: &mut CompositorServer,
    sec_host: &mut SecurityContextHost,
    sandbox_sock: &std::path::Path,
    iface_name: &str,
    global_name: u32,
    global_ver: u32,
) -> Result<(), (String, String)> {
    let sbx_stream = UnixStream::connect(sandbox_sock)
        .map_err(|e| ("sandbox-bind-conn".to_owned(), e.to_string()))?;
    let sbx_conn = Connection::from_socket(sbx_stream)
        .map_err(|e| ("sandbox-bind-wl".to_owned(), e.to_string()))?;
    let mut sbx_q: EventQueue<RawGlobalRegistry> = sbx_conn.new_event_queue();
    let qh = sbx_q.handle();
    let reg = sbx_conn.display().get_registry(&qh, ());
    let mut sbx_data = RawGlobalRegistry::default();
    let _ = sbx_conn.flush();
    let dh = server.display.handle();
    for _ in 0..6 {
        sec_host.poll(&mut server.state, &dh);
        let _ = server.pump_once();
        let _ = sbx_q.dispatch_pending(&mut sbx_data);
        if let Some(guard) = sbx_q.prepare_read() {
            let _ = guard.read();
        }
        let _ = sbx_q.dispatch_pending(&mut sbx_data);
    }
    match iface_name {
        "zwlr_virtual_pointer_manager_v1" => {
            let _: ZwlrVirtualPointerManagerV1 = reg.bind(global_name, global_ver.min(2), &qh, ());
        }
        "zwp_virtual_keyboard_manager_v1" => {
            let _: ZwpVirtualKeyboardManagerV1 = reg.bind(global_name, global_ver.min(1), &qh, ());
        }
        _ => {}
    }
    let _ = sbx_conn.flush();
    let mut proto_err = None;
    let mut other_err = None;
    for _ in 0..8 {
        sec_host.poll(&mut server.state, &dh);
        let _ = server.pump_once();
        let _ = sbx_q.dispatch_pending(&mut sbx_data);
        if let Some(guard) = sbx_q.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Protocol(err)) => {
                    proto_err = Some(err);
                    break;
                }
                Err(wayland_client::backend::WaylandError::Io(err))
                    if err.kind() == std::io::ErrorKind::WouldBlock => {}
                // libwayland-client maps wl_display.error(invalid_object) to EINVAL.
                Err(wayland_client::backend::WaylandError::Io(err))
                    if err.kind() == std::io::ErrorKind::InvalidInput =>
                {
                    other_err = Some("wl_display invalid_object (EINVAL)".to_owned());
                    break;
                }
                Err(err) => {
                    other_err = Some(format!("{err:?}"));
                    break;
                }
            }
        }
        let _ = sbx_q.dispatch_pending(&mut sbx_data);
    }
    let rejected = proto_err.is_some()
        || sbx_conn.protocol_error().is_some()
        || other_err.as_deref() == Some("wl_display invalid_object (EINVAL)");
    if !rejected {
        return Err((
            "sandbox-bind-allowed".to_owned(),
            format!(
                "sandboxed client did not receive protocol error binding {iface_name} (other_err={other_err:?}, last_error={:?})",
                sbx_conn.backend().last_error()
            ),
        ));
    }
    Ok(())
}

pub fn probe_security_context_gating(
    server: &mut CompositorServer,
) -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("sandbox-tmp".to_owned(), e.to_string()))?;
    let sandbox_sock = dir.path().join("sandbox-rd.sock");
    let listener = UnixListener::bind(&sandbox_sock)
        .map_err(|e| ("sandbox-bind".to_owned(), e.to_string()))?;
    let (close_read, _close_write) =
        std::io::pipe().map_err(|e| ("sandbox-pipe".to_owned(), e.to_string()))?;
    let mut sec_host =
        SecurityContextHost::new().map_err(|e| ("sec-ctx-host".to_owned(), e.to_string()))?;

    let host = DirectVpPeer::connect(server, false).map_err(|e| ("sandbox-host".to_owned(), e))?;
    if host.data.globals.get("zwlr_virtual_pointer_manager_v1") != Some(&2) {
        return Err((
            "missing-vp-mgr".to_owned(),
            format!(
                "host missing zwlr_virtual_pointer_manager_v1 v2: {:?}",
                host.data.globals
            ),
        ));
    }
    if host.data.globals.get("zwp_virtual_keyboard_manager_v1") != Some(&1) {
        return Err((
            "missing-vk-mgr".to_owned(),
            format!(
                "host missing zwp_virtual_keyboard_manager_v1 v1: {:?}",
                host.data.globals
            ),
        ));
    }

    let (host_stream, sbx_server_end) =
        UnixStream::pair().map_err(|e| ("host-raw-pair".to_owned(), e.to_string()))?;
    server
        .display
        .handle()
        .insert_client(
            sbx_server_end,
            std::sync::Arc::new(kylver_compositor::state::ClientState::default()),
        )
        .map_err(|e| ("host-raw-insert".to_owned(), e.to_string()))?;
    let raw_conn = Connection::from_socket(host_stream)
        .map_err(|e| ("host-raw-wl".to_owned(), e.to_string()))?;
    let mut raw_q: EventQueue<RawGlobalRegistry> = raw_conn.new_event_queue();
    let _raw_reg = raw_conn.display().get_registry(&raw_q.handle(), ());
    let mut raw_data = RawGlobalRegistry::default();
    pump_raw(server, &raw_conn, &mut raw_q, &mut raw_data);
    let vp_global = *raw_data
        .globals
        .get("zwlr_virtual_pointer_manager_v1")
        .ok_or_else(|| ("missing-vp-name".to_owned(), "no vp global name".to_owned()))?;
    let vk_global = *raw_data
        .globals
        .get("zwp_virtual_keyboard_manager_v1")
        .ok_or_else(|| ("missing-vk-name".to_owned(), "no vk global name".to_owned()))?;
    drop(raw_conn);

    let sec_mgr = host.data.sec_ctx_mgr.clone().ok_or_else(|| {
        (
            "missing-sec-ctx".to_owned(),
            "no wp_security_context_manager_v1".to_owned(),
        )
    })?;
    let ctx = sec_mgr.create_listener(listener.as_fd(), close_read.as_fd(), &host.qh, ());
    ctx.set_sandbox_engine("flatpak".to_owned());
    ctx.set_app_id("org.example.SandboxedRd".to_owned());
    ctx.set_instance_id("tear-882".to_owned());
    ctx.commit();
    ctx.destroy();
    drop(listener);
    drop(close_read);

    host.flush_out();
    let _ = server.pump_once();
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
    if sbx_data.globals.contains("zwlr_virtual_pointer_manager_v1")
        || sbx_data.globals.contains("zwp_virtual_keyboard_manager_v1")
    {
        return Err((
            "sandbox-virtual-input-leak".to_owned(),
            format!(
                "sandboxed client saw restricted virtual input global: {:?}",
                sbx_data.globals
            ),
        ));
    }
    drop(sbx_conn);

    assert_sandbox_cannot_bind(
        server,
        &mut sec_host,
        &sandbox_sock,
        "zwlr_virtual_pointer_manager_v1",
        vp_global.0,
        vp_global.1,
    )?;
    assert_sandbox_cannot_bind(
        server,
        &mut sec_host,
        &sandbox_sock,
        "zwp_virtual_keyboard_manager_v1",
        vk_global.0,
        vk_global.1,
    )?;
    let (bridge_name, bridge_ver) = kylver_tear_support::portal::find_portal_bridge_global(
        &mut server.display,
        &mut server.state,
    )?;
    if bridge_ver < 4 {
        return Err((
            "missing-bridge-v4".to_owned(),
            format!(
                "trusted_portal missing kylver_portal_bridge_manager_v1 >= v4: got v{bridge_ver}"
            ),
        ));
    }
    kylver_tear_support::portal::assert_client_cannot_see_or_bind_portal_bridge(
        &mut server.display,
        &mut server.state,
        kylver_compositor::state::ClientState::default(),
        "unsandboxed-non-portal",
        bridge_name,
        bridge_ver,
    )?;
    kylver_tear_support::portal::assert_client_cannot_see_or_bind_portal_bridge(
        &mut server.display,
        &mut server.state,
        kylver_compositor::state::ClientState::trusted_shell(),
        "trusted-shell-non-portal",
        bridge_name,
        bridge_ver,
    )?;
    drop(host);
    let _ = server.pump_once();
    Ok(())
}

pub fn probe_axis_validation(server: &mut CompositorServer) -> Result<(), (String, String)> {
    if server.state.is_session_locked() {
        return Ok(());
    }
    type RawArg = Argument<wayland_client::backend::ObjectId, std::os::fd::RawFd>;
    let cases: [(&str, u32, u16, Vec<RawArg>); 4] = [
        (
            "invalid-axis",
            VpError::InvalidAxis as u32,
            3,
            vec![
                Argument::Uint(1),
                Argument::Uint(99),
                Argument::Fixed(10 << 8),
            ],
        ),
        (
            "invalid-axis-source",
            VpError::InvalidAxisSource as u32,
            5,
            vec![Argument::Uint(99)],
        ),
        (
            "invalid-axis-stop",
            VpError::InvalidAxis as u32,
            6,
            vec![Argument::Uint(1), Argument::Uint(99)],
        ),
        (
            "invalid-axis-discrete",
            VpError::InvalidAxis as u32,
            7,
            vec![
                Argument::Uint(1),
                Argument::Uint(99),
                Argument::Fixed(15 << 8),
                Argument::Int(1),
            ],
        ),
    ];

    for (label, expected_code, opcode, args) in cases {
        let mut peer = DirectVpPeer::connect(server, false)
            .map_err(|e| (format!("axis-probe-{label}-conn"), e))?;
        peer.conn
            .backend()
            .send_request(
                Message {
                    sender_id: peer.vp.id(),
                    opcode,
                    args: args.into(),
                },
                None,
                None,
            )
            .map_err(|e| (format!("axis-probe-{label}-send"), e.to_string()))?;
        peer.flush_out();
        for _ in 0..4 {
            let _ = server.pump_once();
            peer.read_in();
        }
        let Some(err) = peer.conn.protocol_error() else {
            return Err((
                format!("axis-probe-{label}-no-error"),
                format!("expected protocol error code {expected_code} for {label}"),
            ));
        };
        if err.code != expected_code {
            return Err((
                format!("axis-probe-{label}-wrong-code"),
                format!(
                    "expected error code {expected_code} for {label}, got {} ({})",
                    err.code, err.message
                ),
            ));
        }
        drop(peer);
        let _ = server.pump_once();
    }
    let _ = wl_pointer::Axis::VerticalScroll;
    Ok(())
}

pub fn probe_button_cap_32(
    server: &mut CompositorServer,
    surface: &mut SurfacePeer,
) -> Result<(), (String, String)> {
    if server.state.is_session_locked() {
        return Ok(());
    }
    surface.clear();
    let peer = DirectVpPeer::connect(server, false).map_err(|e| ("btn-cap-conn".to_owned(), e))?;
    let total = 33_u32;
    for i in 0..total {
        peer.vp
            .button(10 + i, 0x110 + i, wl_pointer::ButtonState::Pressed);
    }
    peer.vp.frame();
    peer.flush_out();
    for _ in 0..6 {
        let _ = server.pump_once();
        surface.read_in();
    }
    drop(peer);
    for _ in 0..6 {
        let _ = server.pump_once();
        surface.read_in();
    }
    let mut pressed = BTreeMap::<u32, i32>::new();
    for &(btn, is_down) in &surface.data.button_events {
        let entry = pressed.entry(btn).or_insert(0);
        *entry += if is_down { 1 } else { -1 };
    }
    let stuck: Vec<(u32, i32)> = pressed.into_iter().filter(|&(_, c)| c > 0).collect();
    if !stuck.is_empty() {
        return Err((
            "vp-button-cap-stuck".to_owned(),
            format!(
                "virtual pointer disconnect left buttons stuck pressed after 33 presses: {stuck:?}"
            ),
        ));
    }
    Ok(())
}

pub fn probe_restore_token_compat() -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("rt-tmp".to_owned(), e.to_string()))?;
    let path = dir.path().join("portal-restore-tokens.json");
    let now = 1_700_000_000_000_u64;
    let legacy_json = serde_json::json!({
        "version": 1,
        "entries": [{
            "app_id": "com.legacy.App",
            "token": "legacy-tok-1",
            "record": {
                "target_kind": "monitor",
                "connector_name": "DP-1",
                "cursor_mode": 2,
                "persist_mode": PERSIST_MODE_PERSISTENT,
                "updated_unix_ms": now
            }
        }]
    });
    std::fs::write(&path, legacy_json.to_string())
        .map_err(|e| ("rt-write-legacy".to_owned(), e.to_string()))?;

    let mut store = RestoreTokenStore::load_from_path(path.clone(), now);
    let legacy = store
        .redeem("com.legacy.App", "legacy-tok-1", now)
        .ok_or_else(|| {
            (
                "rt-legacy-missing".to_owned(),
                "failed to load legacy token".to_owned(),
            )
        })?;
    if legacy.remote_device_types.is_some() {
        return Err((
            "rt-legacy-devices".to_owned(),
            "legacy ScreenCast token unexpectedly had remote_device_types".to_owned(),
        ));
    }

    let rd_rec = RestoreTokenRecord::for_remote_desktop(
        DEVICE_TYPE_POINTER | DEVICE_TYPE_KEYBOARD,
        &[],
        1,
        PersistMode::Persistent,
        now,
    );
    let tok1 = store
        .issue("com.rd.App", rd_rec.clone(), now)
        .map_err(|e| ("rt-issue".to_owned(), e.to_string()))?
        .ok_or_else(|| ("rt-no-tok".to_owned(), "missing issued token".to_owned()))?;

    let mut reloaded = RestoreTokenStore::load_from_path(path, now);
    if reloaded.redeem("com.other.App", &tok1, now).is_some() {
        return Err((
            "rt-cross-app".to_owned(),
            "different app redeemed com.rd.App token".to_owned(),
        ));
    }
    let got = reloaded.redeem("com.rd.App", &tok1, now).ok_or_else(|| {
        (
            "rt-reload-miss".to_owned(),
            "reloaded RemoteDesktop token missing".to_owned(),
        )
    })?;
    if got.target_kind != RestoreTargetKind::RemoteDesktop
        || got.remote_device_types != Some(DEVICE_TYPE_POINTER | DEVICE_TYPE_KEYBOARD)
    {
        return Err((
            "rt-reload-mismatch".to_owned(),
            format!("unexpected reloaded record: {got:?}"),
        ));
    }

    let mut cat = CaptureCatalog::new();
    cat.upsert_output(OutputCatalogEntry {
        global_id: 1,
        connector_name: "DP-1".to_owned(),
        description: "Primary".to_owned(),
        logical_x: 0,
        logical_y: 0,
        logical_width: 1280,
        logical_height: 720,
        mode_width: 1280,
        mode_height: 720,
        refresh_mhz: 60_000,
        scale: 1,
        transform: wl_output::Transform::Normal,
        wl_output: None,
    });
    let sc_params = kylver_portal::screencast::SelectSourcesParams {
        types: 1,
        multiple: false,
        cursor_mode: CursorMode::Embedded,
        restore_token: None,
        persist_mode: PersistMode::Persistent,
    };
    if match_restore_record_to_catalog(&got, &sc_params, &cat).is_some() {
        return Err((
            "rt-cross-portal".to_owned(),
            "ScreenCast matched a standalone RemoteDesktop restore token".to_owned(),
        ));
    }

    let tok2 = reloaded
        .rotate("com.rd.App", Some(&tok1), rd_rec, now + 1)
        .map_err(|e| ("rt-rotate".to_owned(), e.to_string()))?
        .ok_or_else(|| {
            (
                "rt-rotate-none".to_owned(),
                "rotation returned None".to_owned(),
            )
        })?;
    if tok2 == tok1 {
        return Err((
            "rt-rotate-same".to_owned(),
            "rotation reused old token".to_owned(),
        ));
    }
    if reloaded.redeem("com.rd.App", &tok1, now + 2).is_some() {
        return Err((
            "rt-old-valid".to_owned(),
            "old token remained valid after rotation".to_owned(),
        ));
    }
    Ok(())
}

pub fn probe_keysym_with_shift_held() -> Result<(), (String, String)> {
    let mapper = KeysymMapper::default_us();
    let mut tr = RemoteInputTranslator::new(DEVICE_TYPE_KEYBOARD, Vec::new(), (1280, 720), mapper);
    let _ = tr.translate(NormalizedInputEvent::KeyboardKeycode {
        time_ms: 1,
        evdev_keycode: EV_LEFTSHIFT,
        pressed: true,
    });
    let _ = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 2,
        keysym: 0x0041,
        pressed: true,
    });
    let up = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 3,
        keysym: 0x0041,
        pressed: false,
    });
    let prematurely_released_shift = up.iter().any(|cmd| {
        matches!(
            cmd,
            VirtualInputCommand::KeyboardKey {
                evdev_keycode: EV_LEFTSHIFT,
                pressed: false,
                ..
            }
        )
    });
    if prematurely_released_shift {
        return Err((
            "keysym-shift-clobber".to_owned(),
            "releasing uppercase keysym released EV_LEFTSHIFT even though EV_LEFTSHIFT was explicitly held via KeyboardKeycode".to_owned(),
        ));
    }
    Ok(())
}

pub fn probe_eis_rejects_receiver(
    rt: &tokio::runtime::Runtime,
    backend: &RemoteDesktopBackend,
    session_path: &str,
    owner_bus_name: &str,
    app_id: &str,
) -> Result<(), (String, String)> {
    rt.block_on(async move {
        let fd = backend
            .connect_to_eis(Some(owner_bus_name), session_path, app_id)
            .map_err(|e| ("eis-recv-connect".to_owned(), e.to_string()))?;
        let stream = UnixStream::from(fd);
        stream
            .set_nonblocking(true)
            .map_err(|e| ("eis-recv-nb".to_owned(), e.to_string()))?;
        let ctx =
            ei::Context::new(stream).map_err(|e| ("eis-recv-ctx".to_owned(), e.to_string()))?;
        let handshake = tokio::time::timeout(
            Duration::from_secs(2),
            ctx.handshake_tokio("tear-bad-receiver", ei::handshake::ContextType::Receiver),
        )
        .await;
        let Ok(Ok((_conn, mut events))) = handshake else {
            return Ok(());
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(500), next_ei_event(&mut events)).await
            {
                Ok(Some(Ok(EiEvent::Disconnected(_)))) | Ok(None) | Ok(Some(Err(_))) => {
                    return Ok(());
                }
                Ok(Some(Ok(EiEvent::SeatAdded(_)))) => {
                    return Err((
                        "eis-receiver-accepted".to_owned(),
                        "EIS server sent SeatAdded to a non-Sender Receiver context".to_owned(),
                    ));
                }
                Ok(Some(Ok(_))) => continue,
                Err(_) => continue,
            }
        }
        Err((
            "eis-receiver-hung".to_owned(),
            "EIS server did not disconnect Receiver context before timeout".to_owned(),
        ))
    })
}

pub fn probe_dbus_wire_and_wrong_caller(
    rt: &tokio::runtime::Runtime,
    owner: &DbusConnection,
    intruder: &DbusConnection,
    seq: u64,
) -> Result<(), (String, String)> {
    rt.block_on(async move {
        let rd = DbusProxy::new(
            owner,
            PORTAL_BUS_NAME,
            PORTAL_OBJECT_PATH,
            PORTAL_REMOTE_DESKTOP_INTERFACE,
        )
        .await
        .map_err(|e| ("wire-rd-proxy".to_owned(), e.to_string()))?;
        let ver: u32 = rd
            .get_property("version")
            .await
            .map_err(|e| ("wire-ver".to_owned(), e.to_string()))?;
        if ver != REMOTE_DESKTOP_VERSION {
            return Err(("wire-ver-mismatch".to_owned(), format!("got version {ver}")));
        }
        let avail: u32 = rd
            .get_property("AvailableDeviceTypes")
            .await
            .map_err(|e| ("wire-avail".to_owned(), e.to_string()))?;
        if avail != AVAILABLE_DEVICE_TYPES {
            return Err((
                "wire-avail-mismatch".to_owned(),
                format!("got avail {avail}"),
            ));
        }

        let sc_intruder = DbusProxy::new(
            intruder,
            PORTAL_BUS_NAME,
            PORTAL_OBJECT_PATH,
            PORTAL_SCREENCAST_INTERFACE,
        )
        .await
        .map_err(|e| ("wire-sc-intruder".to_owned(), e.to_string()))?;
        let rd_intruder = DbusProxy::new(
            intruder,
            PORTAL_BUS_NAME,
            PORTAL_OBJECT_PATH,
            PORTAL_REMOTE_DESKTOP_INTERFACE,
        )
        .await
        .map_err(|e| ("wire-rd-intruder".to_owned(), e.to_string()))?;

        let sess = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/session/tear_wire/s_{seq}"
        ))
        .map_err(|e| ("wire-sess-path".to_owned(), e.to_string()))?;
        let req = |tag: &str| {
            OwnedObjectPath::try_from(format!(
                "/org/freedesktop/portal/desktop/request/tear_wire/{tag}_{seq}"
            ))
            .expect("valid request path")
        };
        let empty: HashMap<String, OwnedValue> = HashMap::new();
        let (code, _): (u32, HashMap<String, OwnedValue>) = rd
            .call(
                "CreateSession",
                &(req("c"), sess.clone(), "com.wire.App", &empty),
            )
            .await
            .map_err(|e| ("wire-create".to_owned(), e.to_string()))?;
        if code != PORTAL_RESPONSE_SUCCESS {
            return Err(("wire-create-fail".to_owned(), format!("code={code}")));
        }

        for (label, key, val) in [
            ("zero_types", "types", OwnedValue::from(0_u32)),
            ("bad_types", "types", OwnedValue::from(16_u32)),
            ("bad_persist", "persist_mode", OwnedValue::from(9_u32)),
        ] {
            let mut bad = HashMap::new();
            bad.insert(key.to_owned(), val);
            let (rc, _): (u32, HashMap<String, OwnedValue>) = rd
                .call(
                    "SelectDevices",
                    &(req(label), sess.clone(), "com.wire.App", &bad),
                )
                .await
                .map_err(|e| ("wire-bad-sel".to_owned(), e.to_string()))?;
            if rc != PORTAL_RESPONSE_OTHER {
                return Err((
                    "wire-bad-sel-accepted".to_owned(),
                    format!("{label} returned code={rc}"),
                ));
            }
        }

        let (rc, _): (u32, HashMap<String, OwnedValue>) = rd_intruder
            .call(
                "SelectDevices",
                &(req("is"), sess.clone(), "com.wire.App", &empty),
            )
            .await
            .map_err(|e| ("wire-intruder-sel".to_owned(), e.to_string()))?;
        if rc != PORTAL_RESPONSE_OTHER {
            return Err(("wire-intruder-sel-ok".to_owned(), format!("code={rc}")));
        }
        let (rc, _): (u32, HashMap<String, OwnedValue>) = sc_intruder
            .call(
                "SelectSources",
                &(req("isc"), sess.clone(), "com.wire.App", &empty),
            )
            .await
            .map_err(|e| ("wire-intruder-sc".to_owned(), e.to_string()))?;
        if rc != PORTAL_RESPONSE_OTHER {
            return Err(("wire-intruder-sc-ok".to_owned(), format!("code={rc}")));
        }
        if rd
            .call::<_, _, zbus::zvariant::OwnedFd>(
                "ConnectToEIS",
                &(sess.clone(), "com.wire.App", &empty),
            )
            .await
            .is_ok()
        {
            return Err((
                "wire-eis-unstarted".to_owned(),
                "ConnectToEIS succeeded on unstarted session".to_owned(),
            ));
        }
        let sess_intruder =
            DbusProxy::new(intruder, PORTAL_BUS_NAME, sess.as_str(), SESSION_INTERFACE)
                .await
                .map_err(|e| ("wire-sess-intruder".to_owned(), e.to_string()))?;
        if sess_intruder.call::<_, _, ()>("Close", &()).await.is_ok() {
            return Err((
                "wire-intruder-close".to_owned(),
                "intruder closed owner session".to_owned(),
            ));
        }
        let sess_owner = DbusProxy::new(owner, PORTAL_BUS_NAME, sess.as_str(), SESSION_INTERFACE)
            .await
            .map_err(|e| ("wire-sess-owner".to_owned(), e.to_string()))?;
        sess_owner
            .call::<_, _, ()>("Close", &())
            .await
            .map_err(|e| ("wire-owner-close".to_owned(), e.to_string()))?;
        Ok(())
    })
}

pub fn probe_translate_and_bounds_hardening() -> Result<(), (String, String)> {
    let mapper = KeysymMapper::default_us();
    let streams = vec![
        StreamRegion {
            node_id: 10,
            x: -1920,
            y: -100,
            width: 1920,
            height: 1080,
            mapping_id: "left".to_owned(),
        },
        StreamRegion {
            node_id: 20,
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            mapping_id: "primary".to_owned(),
        },
    ];
    let mut tr = RemoteInputTranslator::new(
        DEVICE_TYPE_POINTER | DEVICE_TYPE_KEYBOARD | DEVICE_TYPE_TOUCHSCREEN,
        streams,
        (3200, 1080),
        mapper,
    );

    // Negative region origin shifts coords to non-negative desktop space (#912 M2).
    let neg_cmds = tr.translate(NormalizedInputEvent::PointerMotionAbsolute {
        time_ms: 1,
        stream_id: 10,
        x: 100.0,
        y: 50.0,
    });
    if !neg_cmds.iter().any(|cmd| {
        matches!(
            cmd,
            VirtualInputCommand::PointerMotionAbsolute { x: 100, y: 50, .. }
        )
    }) {
        return Err((
            "neg-origin-shift".to_owned(),
            format!("negative origin stream did not map cleanly: {neg_cmds:?}"),
        ));
    }

    // Unknown nonzero stream_id must be rejected instead of falling back to global coords (#912 M2).
    let bad_ptr = tr.translate(NormalizedInputEvent::PointerMotionAbsolute {
        time_ms: 2,
        stream_id: 9999,
        x: 10.0,
        y: 10.0,
    });
    let bad_touch = tr.translate(NormalizedInputEvent::TouchDown {
        time_ms: 3,
        stream_id: 9999,
        slot: 1,
        x: 10.0,
        y: 10.0,
    });
    if !bad_ptr.is_empty() || !bad_touch.is_empty() {
        return Err((
            "unknown-stream-accepted".to_owned(),
            format!("unknown stream_id produced commands: ptr={bad_ptr:?} touch={bad_touch:?}"),
        ));
    }

    // Touch vs pointer left button separation in both release orders (#912 M1).
    let btn_down = tr.translate(NormalizedInputEvent::PointerButton {
        time_ms: 4,
        button: 0x110,
        pressed: true,
    });
    let t_down = tr.translate(NormalizedInputEvent::TouchDown {
        time_ms: 5,
        stream_id: 20,
        slot: 1,
        x: 50.0,
        y: 50.0,
    });
    let btn_up = tr.translate(NormalizedInputEvent::PointerButton {
        time_ms: 6,
        button: 0x110,
        pressed: false,
    });
    let t_up = tr.translate(NormalizedInputEvent::TouchUp {
        time_ms: 7,
        slot: 1,
    });
    let count_left = |cmds: &[VirtualInputCommand], want_pressed: bool| {
        cmds.iter()
            .filter(|cmd| {
                matches!(
                    cmd,
                    VirtualInputCommand::PointerButton {
                        button: 0x110,
                        pressed,
                        ..
                    } if *pressed == want_pressed
                )
            })
            .count()
    };
    if count_left(&btn_down, true) != 1
        || count_left(&t_down, true) != 0
        || count_left(&btn_up, false) != 0
        || count_left(&t_up, false) != 1
    {
        return Err((
            "touch-ptr-left-order1".to_owned(),
            format!(
                "wrong BTN_LEFT refcounting: btn_down={btn_down:?} t_down={t_down:?} btn_up={btn_up:?} t_up={t_up:?}"
            ),
        ));
    }
    let t_down2 = tr.translate(NormalizedInputEvent::TouchDown {
        time_ms: 8,
        stream_id: 20,
        slot: 2,
        x: 50.0,
        y: 50.0,
    });
    let btn_down2 = tr.translate(NormalizedInputEvent::PointerButton {
        time_ms: 9,
        button: 0x110,
        pressed: true,
    });
    let t_up2 = tr.translate(NormalizedInputEvent::TouchUp {
        time_ms: 10,
        slot: 2,
    });
    let btn_up2 = tr.translate(NormalizedInputEvent::PointerButton {
        time_ms: 11,
        button: 0x110,
        pressed: false,
    });
    if count_left(&t_down2, true) != 1
        || count_left(&btn_down2, true) != 0
        || count_left(&t_up2, false) != 0
        || count_left(&btn_up2, false) != 1
    {
        return Err((
            "touch-ptr-left-order2".to_owned(),
            format!(
                "wrong reverse BTN_LEFT refcounting: t_down2={t_down2:?} btn_down2={btn_down2:?} t_up2={t_up2:?} btn_up2={btn_up2:?}"
            ),
        ));
    }

    // Releasing shifted keysym via raw evdev keycode must clear auto_shifted_keysyms and release Shift (#912 M1).
    let sym_down = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 12,
        keysym: 0x0041,
        pressed: true,
    });
    let raw_up = tr.translate(NormalizedInputEvent::KeyboardKeycode {
        time_ms: 13,
        evdev_keycode: 30,
        pressed: false,
    });
    let saw_shift_down = sym_down.iter().any(|cmd| {
        matches!(
            cmd,
            VirtualInputCommand::KeyboardKey {
                evdev_keycode: EV_LEFTSHIFT,
                pressed: true,
                ..
            }
        )
    });
    let saw_shift_up = raw_up.iter().any(|cmd| {
        matches!(
            cmd,
            VirtualInputCommand::KeyboardKey {
                evdev_keycode: EV_LEFTSHIFT,
                pressed: false,
                ..
            }
        )
    });
    if !saw_shift_down || !saw_shift_up {
        return Err((
            "auto-shift-raw-release".to_owned(),
            format!(
                "raw keycode release did not clear auto-shift: down={sym_down:?} up={raw_up:?}"
            ),
        ));
    }

    // XK_Shift_L / XK_Shift_R explicit shift keysyms must not leak LEFTSHIFT when released.
    let _ = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 14,
        keysym: 0xffe1,
        pressed: true,
    });
    let _ = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 15,
        keysym: 0x0041,
        pressed: true,
    });
    let ls_up = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 16,
        keysym: 0xffe1,
        pressed: false,
    });
    let a_up = tr.translate(NormalizedInputEvent::KeyboardKeysym {
        time_ms: 17,
        keysym: 0x0041,
        pressed: false,
    });
    if ls_up.iter().any(|cmd| {
        matches!(
            cmd,
            VirtualInputCommand::KeyboardKey {
                evdev_keycode: EV_LEFTSHIFT,
                pressed: false,
                ..
            }
        )
    }) || !a_up.iter().any(|cmd| {
        matches!(
            cmd,
            VirtualInputCommand::KeyboardKey {
                evdev_keycode: EV_LEFTSHIFT,
                pressed: false,
                ..
            }
        )
    }) {
        return Err((
            "explicit-shift-l-keysym".to_owned(),
            format!("XK_Shift_L interaction broke: ls_up={ls_up:?} a_up={a_up:?}"),
        ));
    }

    // Write-side MAX_STORE_FILE_BYTES eviction keeps serialized file bounded (#912 M5).
    let dir = TempDir::new().map_err(|e| ("evict-tmp".to_owned(), e.to_string()))?;
    let store_path = dir.path().join("tokens.json");
    let now = 1_700_000_000_000_u64;
    let mut store = RestoreTokenStore::load_from_path(store_path.clone(), now);
    let long_conn = "b".repeat(40_000);
    for idx in 0..16_u64 {
        let sc_rec = RestoreTokenRecord::from_targets(
            &[RestoreTargetSpec {
                target_kind: RestoreTargetKind::Monitor,
                connector_name: Some(format!("{long_conn}-{idx}")),
                target_app_id: None,
                window_title_hint: None,
            }],
            1,
            PersistMode::Persistent,
            now + idx,
        )
        .expect("monitor record");
        let _ = store
            .issue(&format!("org.tear.Evict{idx}"), sc_rec, now + idx)
            .map_err(|e| ("evict-issue-sc".to_owned(), e.to_string()))?;
    }
    let raw = std::fs::read_to_string(&store_path)
        .map_err(|e| ("evict-read".to_owned(), e.to_string()))?;
    if raw.len() as u64 > MAX_STORE_FILE_BYTES {
        return Err((
            "store-over-max-bytes".to_owned(),
            format!(
                "restore token store size {} exceeded MAX_STORE_FILE_BYTES ({MAX_STORE_FILE_BYTES})",
                raw.len()
            ),
        ));
    }
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| ("evict-json".to_owned(), e.to_string()))?;
    let entry_count = parsed["entries"].as_array().map_or(0, Vec::len);
    if entry_count == 0 || entry_count >= 16 {
        return Err((
            "store-eviction-missing".to_owned(),
            format!("expected eviction to yield 1..16 entries, got {entry_count}"),
        ));
    }
    Ok(())
}

pub fn probe_virtual_input_and_restore_hardening() -> Result<(), (String, String)> {
    let dir = TempDir::new().map_err(|e| ("vi-tmp".to_owned(), e.to_string()))?;
    let sock = dir.path().join("vi.sock");
    let mut server = CompositorServer::start_with_workflows(sock, "tear-rd-vi")
        .map_err(|e| ("vi-srv".to_owned(), e))?;
    let mut surface = connect_and_focus(&mut server).map_err(|e| ("vi-surf".to_owned(), e))?;

    // Release op past MAX_PENDING_POINTER_OPS (256) must not be dropped (#912 L3).
    surface.clear();
    let vp = DirectVpPeer::connect(&mut server, false).map_err(|e| ("vi-vp".to_owned(), e))?;
    vp.vp.button(1, 0x110, wl_pointer::ButtonState::Pressed);
    for idx in 0..260_u32 {
        vp.vp.motion(2 + idx, 1.0, 0.0);
    }
    vp.vp.button(300, 0x110, wl_pointer::ButtonState::Released);
    vp.vp.frame();
    vp.flush_out();
    for _ in 0..8 {
        let _ = server.pump_once();
        surface.read_in();
    }
    let saw_press = surface.data.button_events.contains(&(0x110, true));
    let saw_release = surface.data.button_events.contains(&(0x110, false));
    if !saw_press || !saw_release {
        return Err((
            "vp-release-dropped-past-256".to_owned(),
            format!(
                "expected BTN_LEFT press & release past 256 pending ops, got {:?}",
                surface.data.button_events
            ),
        ));
    }

    // abort_virtual_input_for_lock via session pause releases held virtual pointer & key (#912 M4).
    surface.clear();
    vp.vp.button(400, 0x111, wl_pointer::ButtonState::Pressed);
    vp.vp.frame();
    vp.flush_out();
    let vk =
        super::clients::DirectVkPeer::connect(&mut server).map_err(|e| ("vi-vk".to_owned(), e))?;
    vk.vk.key(401, 30, 1);
    vk.flush_out();
    for _ in 0..6 {
        let _ = server.pump_once();
        surface.read_in();
    }
    surface.clear();
    server.state.reset_input_state_for_session_pause();
    for _ in 0..6 {
        let _ = server.pump_once();
        surface.read_in();
    }
    if !surface.data.button_events.contains(&(0x111, false)) {
        return Err((
            "pause-virtual-btn-stuck".to_owned(),
            format!(
                "reset_input_state_for_session_pause did not release BTN_RIGHT: {:?}",
                surface.data.button_events
            ),
        ));
    }
    if !surface.data.key_events.contains(&(30, false)) {
        return Err((
            "pause-virtual-key-stuck".to_owned(),
            format!(
                "reset_input_state_for_session_pause did not release key 30: {:?}",
                surface.data.key_events
            ),
        ));
    }
    drop(vk);
    drop(vp);
    surface.teardown(&mut server);
    Ok(())
}
