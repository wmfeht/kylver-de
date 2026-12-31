// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    future::poll_fn,
    io::{Read, Write},
    os::unix::net::UnixStream,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_compositor::state::{ClientState, KylverState};
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{self, KylverShellManagerV1};
use reis::{
    ei,
    event::{DeviceCapability, EiEvent},
    tokio::EiConvertEventStream,
};
use smithay::{
    reexports::wayland_server::{Client as ServerClient, Display},
    wayland::security_context::SecurityContext,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, protocol::wl_registry};
use zbus::{
    Proxy as DbusProxy,
    export::futures_core::Stream,
    zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Str, Value},
};

use super::actions::CAP_POINTER;

pub const SYNC_TIMEOUT: Duration = Duration::from_secs(5);

pub type ZoneTuple = (u32, u32, i32, i32);
pub type ZoneList = Vec<ZoneTuple>;

#[derive(Default, Debug)]
pub struct EisLog {
    pub seat_caps: Option<reis::enumflags2::BitFlags<DeviceCapability>>,
    pub motions: Vec<(f32, f32)>,
    pub buttons: Vec<(u32, bool)>,
    pub keys: Vec<(u32, bool)>,
    pub scrolls: Vec<(f32, f32)>,
    pub scrolls_discrete: Vec<(i32, i32)>,
    pub modifiers: Vec<(u32, u32, u32, u32)>,
    pub start_emulating: usize,
    pub stop_emulating: usize,
    pub disconnected: bool,
}

pub struct EisReceiver {
    _conn: reis::event::Connection,
    pub ctx: ei::Context,
    pub events: EiConvertEventStream,
    pub log: EisLog,
}

pub async fn next_ei_event(
    stream: &mut EiConvertEventStream,
) -> Option<Result<EiEvent, reis::Error>> {
    poll_fn(|cx| Pin::new(&mut *stream).poll_next(cx)).await
}

pub async fn connect_eis_receiver(
    stream: UnixStream,
    expected_caps: reis::enumflags2::BitFlags<DeviceCapability>,
) -> Result<EisReceiver, String> {
    let ctx = ei::Context::new(stream).map_err(|e| e.to_string())?;
    let (conn, mut events) = ctx
        .handshake_tokio("tear-ic-recv", ei::handshake::ContextType::Receiver)
        .await
        .map_err(|e| e.to_string())?;
    let all_caps = DeviceCapability::Keyboard
        | DeviceCapability::Pointer
        | DeviceCapability::Button
        | DeviceCapability::Scroll
        | DeviceCapability::Touch
        | DeviceCapability::PointerAbsolute;
    let mut bound = false;
    let deadline = Instant::now() + SYNC_TIMEOUT;
    while !bound {
        let ev = tokio::time::timeout(SYNC_TIMEOUT, next_ei_event(&mut events))
            .await
            .map_err(|_| "EIS SeatAdded timeout".to_owned())?
            .ok_or_else(|| "EIS closed".to_owned())?
            .map_err(|e| e.to_string())?;
        if let EiEvent::SeatAdded(seat_ev) = ev {
            seat_ev.seat.bind_capabilities(all_caps);
            let _ = ctx.flush();
            bound = true;
        }
        if Instant::now() >= deadline {
            return Err("EIS bind timed out".to_owned());
        }
    }
    let mut log = EisLog::default();
    let mut resumed_target = 0;
    if expected_caps.contains(DeviceCapability::Keyboard) {
        resumed_target += 1;
    }
    if expected_caps
        .intersects(DeviceCapability::Pointer | DeviceCapability::Button | DeviceCapability::Scroll)
    {
        resumed_target += 1;
    }
    let mut resumed = 0;
    let mut actual_caps = reis::enumflags2::BitFlags::empty();
    let mut dev_deadline = Instant::now() + SYNC_TIMEOUT;
    while resumed < resumed_target {
        let ev = tokio::time::timeout(SYNC_TIMEOUT, next_ei_event(&mut events))
            .await
            .map_err(|_| format!("EIS DeviceResumed timeout ({resumed}/{resumed_target})"))?
            .ok_or_else(|| "EIS closed before DeviceResumed".to_owned())?
            .map_err(|e| e.to_string())?;
        record_ei_event(&mut log, &ev);
        if let EiEvent::DeviceResumed(res_ev) = ev {
            for cap in all_caps {
                if res_ev.device.has_capability(cap) {
                    actual_caps |= cap;
                }
            }
            resumed += 1;
            dev_deadline = Instant::now() + Duration::from_millis(25);
        }
    }
    while Instant::now() < dev_deadline {
        match tokio::time::timeout(Duration::from_millis(10), next_ei_event(&mut events)).await {
            Ok(Some(Ok(ev))) => {
                record_ei_event(&mut log, &ev);
                if let EiEvent::DeviceResumed(res_ev) = ev {
                    for cap in all_caps {
                        if res_ev.device.has_capability(cap) {
                            actual_caps |= cap;
                        }
                    }
                }
            }
            Ok(None) | Ok(Some(Err(_))) => {
                log.disconnected = true;
                break;
            }
            Err(_) => break,
        }
    }
    if actual_caps != expected_caps {
        return Err(format!(
            "EIS device caps mismatch: expected {expected_caps:?}, got {actual_caps:?}"
        ));
    }
    log.seat_caps = Some(actual_caps);
    Ok(EisReceiver {
        _conn: conn,
        ctx,
        events,
        log,
    })
}

pub fn record_ei_event(log: &mut EisLog, ev: &EiEvent) {
    match ev {
        EiEvent::PointerMotion(m) => log.motions.push((m.dx, m.dy)),
        EiEvent::Button(b) => {
            log.buttons
                .push((b.button, matches!(b.state, ei::button::ButtonState::Press)));
        }
        EiEvent::KeyboardKey(k) => {
            log.keys
                .push((k.key, matches!(k.state, ei::keyboard::KeyState::Press)));
        }
        EiEvent::ScrollDelta(s) => log.scrolls.push((s.dx, s.dy)),
        EiEvent::ScrollDiscrete(s) => log.scrolls_discrete.push((s.discrete_dx, s.discrete_dy)),
        EiEvent::KeyboardModifiers(m) => {
            log.modifiers
                .push((m.depressed, m.locked, m.latched, m.group));
        }
        EiEvent::DeviceStartEmulating(_) => log.start_emulating += 1,
        EiEvent::DeviceStopEmulating(_) => log.stop_emulating += 1,
        EiEvent::Disconnected(_) => log.disconnected = true,
        _ => {}
    }
}

pub fn drain_eis_events(eis: &mut EisReceiver, rt: &tokio::runtime::Runtime, wait_ms: u64) {
    let _ = eis.ctx.flush();
    rt.block_on(async {
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            match tokio::time::timeout(deadline - now, next_ei_event(&mut eis.events)).await {
                Ok(Some(Ok(ev))) => record_ei_event(&mut eis.log, &ev),
                Ok(None) | Ok(Some(Err(_))) => {
                    eis.log.disconnected = true;
                    break;
                }
                Err(_) => break,
            }
        }
    });
}

#[derive(Default)]
struct ShellOsdClient {
    shell_mgr: Option<KylverShellManagerV1>,
    pub osd_commands: Vec<String>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ShellOsdClient {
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
            && interface == "kylver_shell_manager_v1"
            && state.shell_mgr.is_none()
        {
            state.shell_mgr = Some(registry.bind(name, version.min(11), qh, ()));
        }
    }
}

impl Dispatch<KylverShellManagerV1, ()> for ShellOsdClient {
    fn event(
        state: &mut Self,
        _proxy: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let kylver_shell_manager_v1::Event::ShellCommand {
            target, args_json, ..
        } = event
            && target == "osd"
        {
            state.osd_commands.push(args_json);
        }
    }
}

pub struct TrustedShellObserver {
    _server_client: ServerClient,
    conn: Connection,
    queue: EventQueue<ShellOsdClient>,
    client: ShellOsdClient,
    _registry: wl_registry::WlRegistry,
}

impl TrustedShellObserver {
    pub fn connect(display: &mut Display<KylverState>) -> Result<Self, String> {
        let (srv, cli) = UnixStream::pair().map_err(|e| format!("shell pair: {e}"))?;
        let server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::trusted_shell()))
            .map_err(|e| format!("insert shell client: {e}"))?;
        let conn = Connection::from_socket(cli).map_err(|e| format!("shell conn: {e}"))?;
        let queue = conn.new_event_queue::<ShellOsdClient>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        Ok(Self {
            _server_client: server_client,
            conn,
            queue,
            client: ShellOsdClient::default(),
            _registry: registry,
        })
    }

    pub fn drain_osd(&mut self) -> Vec<String> {
        let _ = self.conn.flush();
        for _ in 0..64 {
            let _ = self.queue.dispatch_pending(&mut self.client);
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            match guard.read() {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
        let _ = self.queue.dispatch_pending(&mut self.client);
        std::mem::take(&mut self.client.osd_commands)
    }
}

#[derive(Default)]
struct GlobalListClient {
    globals: Vec<(String, u32)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for GlobalListClient {
    fn event(
        state: &mut Self,
        _registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            interface, version, ..
        } = event
        {
            state.globals.push((interface, version));
        }
    }
}

pub fn check_sandbox_hides_bridge_global(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), String> {
    let (priv_srv, priv_cli) = UnixStream::pair().map_err(|e| e.to_string())?;
    let priv_client = display
        .handle()
        .insert_client(priv_srv, Arc::new(ClientState::default()))
        .map_err(|e| e.to_string())?;
    let priv_globals = collect_globals(display, state, priv_cli)?;
    let has_v4 = priv_globals
        .iter()
        .any(|(iface, ver)| iface == "kylver_portal_bridge_manager_v1" && *ver >= 4);
    if !has_v4 {
        return Err(format!(
            "unsandboxed client missing kylver_portal_bridge_manager_v1 v4: {priv_globals:?}"
        ));
    }

    let (sbx_srv, sbx_cli) = UnixStream::pair().map_err(|e| e.to_string())?;
    let _sbx_client = display
        .handle()
        .insert_client(
            sbx_srv,
            Arc::new(ClientState::sandboxed(SecurityContext {
                sandbox_engine: Some("flatpak".to_owned()),
                app_id: Some("com.example.Sandboxed".to_owned()),
                instance_id: Some("ic-sbx-1".to_owned()),
                creator_client_id: priv_client.id(),
            })),
        )
        .map_err(|e| e.to_string())?;
    let sbx_globals = collect_globals(display, state, sbx_cli)?;
    if sbx_globals
        .iter()
        .any(|(iface, _)| iface == "kylver_portal_bridge_manager_v1")
    {
        return Err(
            "wp_security_context_v1 sandbox saw kylver_portal_bridge_manager_v1".to_owned(),
        );
    }
    Ok(())
}

fn collect_globals(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    sock: UnixStream,
) -> Result<Vec<(String, u32)>, String> {
    let conn = Connection::from_socket(sock).map_err(|e| e.to_string())?;
    let mut queue = conn.new_event_queue::<GlobalListClient>();
    let qh = queue.handle();
    let mut cli = GlobalListClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    for _ in 0..4 {
        let _ = conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(&mut cli);
    }
    Ok(cli.globals)
}

fn wl_msg_u32s(obj: u32, opcode: u16, args: &[u32]) -> Vec<u8> {
    let len = u16::try_from(8 + args.len() * 4).expect("msg len");
    let mut out = Vec::with_capacity(len as usize);
    out.extend_from_slice(&obj.to_ne_bytes());
    out.extend_from_slice(&(((u32::from(len)) << 16) | u32::from(opcode)).to_ne_bytes());
    for a in args {
        out.extend_from_slice(&a.to_ne_bytes());
    }
    out
}

fn wl_bind_msg(name: u32, iface: &str, version: u32, new_id: u32) -> Vec<u8> {
    let bytes = iface.as_bytes();
    let str_len = bytes.len() + 1;
    let padded = (str_len + 3) & !3;
    let total = u16::try_from(8 + 4 + 4 + padded + 4 + 4).expect("bind len");
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(&1_u32.to_ne_bytes());
    out.extend_from_slice(&(u32::from(total) << 16).to_ne_bytes());
    out.extend_from_slice(&name.to_ne_bytes());
    out.extend_from_slice(&(u32::try_from(str_len).expect("str_len")).to_ne_bytes());
    out.extend_from_slice(bytes);
    out.extend_from_slice(&vec![0_u8; padded - bytes.len()]);
    out.extend_from_slice(&version.to_ne_bytes());
    out.extend_from_slice(&new_id.to_ne_bytes());
    out
}

fn drain_raw_events(stream: &mut UnixStream) -> Vec<(u32, u16, Vec<u8>)> {
    let _ = stream.set_nonblocking(true);
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= buf.len() {
        let obj = u32::from_ne_bytes(buf[pos..pos + 4].try_into().expect("obj"));
        let word = u32::from_ne_bytes(buf[pos + 4..pos + 8].try_into().expect("word"));
        let op = (word & 0xffff) as u16;
        let sz = (word >> 16) as usize;
        if sz < 8 || pos + sz > buf.len() {
            break;
        }
        out.push((obj, op, buf[pos + 8..pos + sz].to_vec()));
        pos += sz;
    }
    out
}

fn parse_globals_raw(events: &[(u32, u16, Vec<u8>)], reg_id: u32) -> HashMap<String, u32> {
    let mut map = HashMap::new();
    for (obj, op, payload) in events {
        if *obj != reg_id || *op != 0 || payload.len() < 12 {
            continue;
        }
        let name = u32::from_ne_bytes(payload[0..4].try_into().expect("name"));
        let str_len = u32::from_ne_bytes(payload[4..8].try_into().expect("len")) as usize;
        if 8 + str_len > payload.len() || str_len == 0 {
            continue;
        }
        if let Ok(iface) = std::str::from_utf8(&payload[8..8 + str_len - 1]) {
            map.insert(iface.to_owned(), name);
        }
    }
    map
}

pub struct RawImeGrabClient {
    _server_client: ServerClient,
    stream: UnixStream,
}

impl RawImeGrabClient {
    pub fn install(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Result<Self, String> {
        let (srv, mut cli) = UnixStream::pair().map_err(|e| e.to_string())?;
        let server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .map_err(|e| e.to_string())?;
        cli.write_all(&wl_msg_u32s(1, 1, &[2]))
            .map_err(|e| e.to_string())?;
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        let globals = parse_globals_raw(&drain_raw_events(&mut cli), 2);
        let seat_name = *globals
            .get("wl_seat")
            .ok_or_else(|| "missing wl_seat".to_owned())?;
        let im_mgr_name = *globals
            .get("zwp_input_method_manager_v2")
            .ok_or_else(|| "missing zwp_input_method_manager_v2".to_owned())?;
        let mut setup = Vec::new();
        setup.extend_from_slice(&wl_bind_msg(seat_name, "wl_seat", 7, 3));
        setup.extend_from_slice(&wl_bind_msg(
            im_mgr_name,
            "zwp_input_method_manager_v2",
            1,
            4,
        ));
        setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5]));
        setup.extend_from_slice(&wl_msg_u32s(5, 5, &[6]));
        cli.write_all(&setup).map_err(|e| e.to_string())?;
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        let _ = drain_raw_events(&mut cli);
        Ok(Self {
            _server_client: server_client,
            stream: cli,
        })
    }

    pub fn received_key_events(&mut self) -> Vec<(u32, u32)> {
        drain_raw_events(&mut self.stream)
            .into_iter()
            .filter_map(|(obj, op, payload)| {
                if obj == 6 && op == 2 && payload.len() >= 16 {
                    let key = u32::from_ne_bytes(payload[8..12].try_into().expect("key"));
                    let st = u32::from_ne_bytes(payload[12..16].try_into().expect("state"));
                    Some((key, st))
                } else {
                    None
                }
            })
            .collect()
    }
}

pub async fn run_negative_dbus_and_sender_probes(
    proxy: &DbusProxy<'static>,
    other: &DbusProxy<'static>,
    session_path: &OwnedObjectPath,
    restore_token: Option<&str>,
    picker_calls: &Arc<std::sync::atomic::AtomicUsize>,
    next_req: &mut dyn FnMut() -> OwnedObjectPath,
) -> Result<(), String> {
    let empty: HashMap<String, OwnedValue> = HashMap::new();
    let r1 = next_req();
    let r2 = next_req();
    if other
        .call::<_, _, ()>("Enable", &(session_path.clone(), &empty))
        .await
        .is_ok()
    {
        return Err("other bus caller enabled session".to_owned());
    }
    if other
        .call::<_, _, ()>("Disable", &(session_path.clone(), &empty))
        .await
        .is_ok()
    {
        return Err("other bus caller disabled session".to_owned());
    }
    if other
        .call::<_, _, ()>("Release", &(session_path.clone(), &empty))
        .await
        .is_ok()
    {
        return Err("other bus caller released session".to_owned());
    }
    let (gz_code, _): (u32, HashMap<String, OwnedValue>) = other
        .call("GetZones", &(r1, session_path.clone(), &empty))
        .await
        .map_err(|e| e.to_string())?;
    if gz_code == 0 {
        return Err("other bus caller succeeded on GetZones".to_owned());
    }
    let empty_barriers: Vec<HashMap<String, OwnedValue>> = Vec::new();
    let (sb_code, _): (u32, HashMap<String, OwnedValue>) = other
        .call(
            "SetPointerBarriers",
            &(r2, session_path.clone(), &empty, empty_barriers, 1_u32),
        )
        .await
        .map_err(|e| e.to_string())?;
    if sb_code == 0 {
        return Err("other bus caller succeeded on SetPointerBarriers".to_owned());
    }
    if other
        .call::<_, _, OwnedFd>(
            "ConnectToEIS",
            &(session_path.clone(), "com.deskflow.Tear", &empty),
        )
        .await
        .is_ok()
    {
        return Err("other bus caller succeeded on ConnectToEIS".to_owned());
    }
    if proxy
        .call::<_, _, OwnedFd>(
            "ConnectToEIS",
            &(session_path.clone(), "com.evil.Spoof", &empty),
        )
        .await
        .is_ok()
    {
        return Err("wrong app_id succeeded on ConnectToEIS".to_owned());
    }

    let unknown = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/tear/missing")
        .expect("path");
    if proxy
        .call::<_, _, ()>("Enable", &(unknown, &empty))
        .await
        .is_ok()
    {
        return Err("unknown session accepted on Enable".to_owned());
    }

    for (caps, persist) in [(0_u32, 0_u32), (8_u32, 0_u32), (CAP_POINTER, 99_u32)] {
        let mut bad_opts = HashMap::new();
        bad_opts.insert("capabilities".to_owned(), OwnedValue::from(caps));
        if persist != 0 {
            bad_opts.insert("persist_mode".to_owned(), OwnedValue::from(persist));
        }
        let req = next_req();
        let sess = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/tear/bad")
            .expect("path");
        let (code, _): (u32, HashMap<String, OwnedValue>) = proxy
            .call(
                "CreateSession",
                &(req, sess, "com.deskflow.Tear", "", &bad_opts),
            )
            .await
            .map_err(|e| e.to_string())?;
        if code == 0 {
            return Err(format!(
                "invalid CreateSession accepted caps={caps} persist={persist}"
            ));
        }
    }

    if let Some(tok) = restore_token {
        let before = picker_calls.load(std::sync::atomic::Ordering::SeqCst);
        let mut opts = HashMap::new();
        opts.insert("capabilities".to_owned(), OwnedValue::from(CAP_POINTER));
        opts.insert(
            "restore_token".to_owned(),
            OwnedValue::from(Str::from(tok.to_owned())),
        );
        let req = next_req();
        let sess = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/tear/tok")
            .expect("path");
        let (code, _): (u32, HashMap<String, OwnedValue>) = proxy
            .call(
                "CreateSession",
                &(req, sess.clone(), "com.deskflow.Tear", "", &opts),
            )
            .await
            .map_err(|e| e.to_string())?;
        if code != 0 {
            return Err(format!("restore_token reuse failed with code {code}"));
        }
        let after = picker_calls.load(std::sync::atomic::Ordering::SeqCst);
        if after != before {
            return Err("restore_token reuse did not skip picker".to_owned());
        }
        let _ = proxy
            .connection()
            .call_method(
                Some(kylver_portal::PORTAL_BUS_NAME),
                sess,
                Some("org.freedesktop.impl.portal.Session"),
                "Close",
                &(),
            )
            .await;
    }

    let fd: OwnedFd = proxy
        .call(
            "ConnectToEIS",
            &(session_path.clone(), "com.deskflow.Tear", &empty),
        )
        .await
        .map_err(|e| e.to_string())?;
    let stream = UnixStream::from(std::os::fd::OwnedFd::from(fd));
    let _ = stream.set_nonblocking(true);
    let ctx = ei::Context::new(stream).map_err(|e| e.to_string())?;
    let (_conn, mut evs) = ctx
        .handshake_tokio("bad-sender", ei::handshake::ContextType::Sender)
        .await
        .map_err(|e| e.to_string())?;
    let next = tokio::time::timeout(SYNC_TIMEOUT, next_ei_event(&mut evs))
        .await
        .map_err(|_| "sender disconnect timeout".to_owned())?;
    if !matches!(
        next,
        None | Some(Ok(EiEvent::Disconnected(_))) | Some(Err(_))
    ) {
        return Err(format!("Sender EIS client was not rejected: {next:?}"));
    }
    Ok(())
}

pub fn make_barrier(id: u32, pos: (i32, i32, i32, i32)) -> HashMap<String, OwnedValue> {
    let mut b = HashMap::new();
    b.insert("barrier_id".to_owned(), OwnedValue::from(id));
    b.insert(
        "position".to_owned(),
        OwnedValue::try_from(Value::from(pos)).expect("pos"),
    );
    b
}
