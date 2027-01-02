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

pub fn check_sandbox_hides_bridge_global(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), String> {
    let (bridge_name, bridge_ver) =
        kylver_tear_support::portal::find_portal_bridge_global(display, state)
            .map_err(|(k, m)| format!("{k}: {m}"))?;
    if bridge_ver < 4 {
        return Err(format!(
            "trusted_portal client missing kylver_portal_bridge_manager_v1 v4: got v{bridge_ver}"
        ));
    }
    kylver_tear_support::portal::assert_client_cannot_see_or_bind_portal_bridge(
        display,
        state,
        ClientState::default(),
        "unsandboxed-non-portal",
        bridge_name,
        bridge_ver,
    )
    .map_err(|(k, m)| format!("{k}: {m}"))?;
    kylver_tear_support::portal::assert_client_cannot_see_or_bind_portal_bridge(
        display,
        state,
        ClientState::trusted_shell(),
        "trusted-shell-non-portal",
        bridge_name,
        bridge_ver,
    )
    .map_err(|(k, m)| format!("{k}: {m}"))?;

    let (priv_srv, _priv_cli) = UnixStream::pair().map_err(|e| e.to_string())?;
    let priv_client = display
        .handle()
        .insert_client(priv_srv, Arc::new(ClientState::default()))
        .map_err(|e| e.to_string())?;
    kylver_tear_support::portal::assert_client_cannot_see_or_bind_portal_bridge(
        display,
        state,
        ClientState::sandboxed(SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("com.example.Sandboxed".to_owned()),
            instance_id: Some("ic-sbx-1".to_owned()),
            creator_client_id: priv_client.id(),
        }),
        "wp-security-context-sandbox",
        bridge_name,
        bridge_ver,
    )
    .map_err(|(k, m)| format!("{k}: {m}"))?;
    Ok(())
}

#[derive(Default)]
struct IcWireClient {
    mgr: Option<
        kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1,
    >,
    events: Vec<(u32, String)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for IcWireClient {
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
            state.mgr = Some(registry.bind(name, version.min(4), qh, ()));
        }
    }
}

impl
    Dispatch<
        kylver_protocol::wayland::client::kylver_portal_input_capture_v1::KylverPortalInputCaptureV1,
        u32,
    > for IcWireClient
{
    fn event(
        state: &mut Self,
        _proxy: &kylver_protocol::wayland::client::kylver_portal_input_capture_v1::KylverPortalInputCaptureV1,
        event: kylver_protocol::wayland::client::kylver_portal_input_capture_v1::Event,
        tag: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use kylver_protocol::wayland::client::kylver_portal_input_capture_v1::Event;
        match event {
            Event::Disabled => state.events.push((*tag, "disabled".to_owned())),
            Event::Activated { barrier_id, .. } => {
                state.events.push((*tag, format!("activated:{barrier_id}")));
            }
            Event::BarrierFailed { barrier_id, .. } => {
                state
                    .events
                    .push((*tag, format!("barrier_failed:{barrier_id}")));
            }
            Event::BarriersCommitted { .. } => {
                state.events.push((*tag, "barriers_committed".to_owned()));
            }
            Event::ZonesChanged { zone_set } => {
                state.events.push((*tag, format!("zones:{zone_set}")));
            }
            Event::KeyboardKey { key, .. } => {
                state.events.push((*tag, format!("key:{key}")));
            }
            Event::KeyboardModifiers { depressed, .. } => {
                state.events.push((*tag, format!("mods:{depressed}")));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(
    IcWireClient: ignore
        kylver_protocol::wayland::client::kylver_portal_bridge_manager_v1::KylverPortalBridgeManagerV1
);

pub fn probe_bridge_limits_barriers_and_order() -> Result<(), (String, String)> {
    use kylver_compositor::{
        input_capture::{
            BarrierSegment, CaptureZone, INPUT_CAPTURE_CAP_MASK, INPUT_CAPTURE_CAP_TOUCHSCREEN,
            check_barrier_crossing, validate_barrier,
        },
        portal_bridge::MAX_PORTAL_INPUT_CAPTURE_SESSIONS,
    };
    use kylver_core::Size;
    use kylver_protocol::ipc::OutputSummary;
    use smithay::backend::input::{KeyState, Keycode};

    // Half-open sub-pixel t=1.0 loses to earlier orthogonal right-edge crossing (t=0.2),
    // and inward move entering (1079, 1080) crosses bottom half-open barrier (#913 M4).
    let zones = [CaptureZone {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    }];
    let bottom = validate_barrier(
        &zones,
        BarrierSegment {
            id: 1,
            x1: 0,
            y1: 1080,
            x2: 1920,
            y2: 1080,
        },
    )
    .expect("bottom");
    let right = validate_barrier(
        &zones,
        BarrierSegment {
            id: 2,
            x1: 1920,
            y1: 0,
            x2: 1920,
            y2: 1080,
        },
    )
    .expect("right");
    let barriers = vec![bottom, right];
    let corner =
        check_barrier_crossing((1919.0, 1079.0), 5.0, 0.5, &barriers).ok_or_else(|| {
            (
                "ic-corner-none".to_owned(),
                "expected corner crossing".to_owned(),
            )
        })?;
    if corner.barrier_id != barriers[1].segment.id {
        return Err((
            "ic-half-open-t".to_owned(),
            format!(
                "sub-pixel bottom push beat earlier right-edge crossing: {:?}",
                corner
            ),
        ));
    }
    if check_barrier_crossing((500.0, 1070.0), 0.0, 9.5, &barriers).is_none() {
        return Err((
            "ic-inward-clamp".to_owned(),
            "inward move entering (ey-1, ey) did not trigger half-open bottom barrier".to_owned(),
        ));
    }
    if (INPUT_CAPTURE_CAP_MASK & INPUT_CAPTURE_CAP_TOUCHSCREEN) != 0 {
        return Err((
            "ic-touch-unmasked".to_owned(),
            "compositor INPUT_CAPTURE_CAP_MASK still advertises Touchscreen".to_owned(),
        ));
    }

    let (mut display, mut state, _tmp) = kylver_tear_support::wayland::init_headless_compositor(
        "tear-ic-hard",
        Size::new(1920, 1080),
    )
    .map_err(|e| ("ic-hard-init".to_owned(), format!("{e:?}")))?;
    state.configure_primary_output(OutputSummary {
        name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        x: 0,
        y: 0,
        scale_120: 120,
        refresh_mhz: 60_000,
        enabled: true,
        ..OutputSummary::default()
    });

    // Non-fatal cap emitting disabled() at MAX_PORTAL_INPUT_CAPTURE_SESSIONS + 1 (H-15).
    let conn =
        kylver_tear_support::wayland::connect_pair(&mut display, ClientState::trusted_portal())
            .map_err(|e| ("ic-cap-conn".to_owned(), e))?;
    let mut queue = conn.new_event_queue::<IcWireClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut cli = IcWireClient::default();
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut display, &mut state),
    )
    .map_err(|e| ("ic-cap-reg".to_owned(), e))?;
    let mgr = cli.mgr.clone().ok_or_else(|| {
        (
            "ic-cap-mgr".to_owned(),
            "trusted_portal missing mgr".to_owned(),
        )
    })?;
    let mut handles = Vec::with_capacity(MAX_PORTAL_INPUT_CAPTURE_SESSIONS);
    for idx in 0..MAX_PORTAL_INPUT_CAPTURE_SESSIONS {
        handles.push(mgr.create_input_capture_session(
            format!("org.tear.Cap{idx}"),
            3,
            &qh,
            u32::try_from(idx + 1).unwrap_or(1),
        ));
    }
    let overflow = mgr.create_input_capture_session("org.tear.Overflow".to_owned(), 3, &qh, 99);
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut display, &mut state),
    )
    .map_err(|e| ("ic-cap-fill".to_owned(), e))?;
    if let Some(err) = conn.protocol_error() {
        return Err((
            "ic-cap-fatal".to_owned(),
            format!("session cap raised fatal manager error: {err:?}"),
        ));
    }
    if !cli
        .events
        .iter()
        .any(|(tag, ev)| *tag == 99 && ev == "disabled")
    {
        return Err((
            "ic-cap-no-disabled".to_owned(),
            format!("overflow session did not emit disabled(): {:?}", cli.events),
        ));
    }
    overflow.destroy();
    for h in handles {
        h.destroy();
    }
    cli.events.clear();
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut display, &mut state),
    )
    .map_err(|e| ("ic-cap-cleanup".to_owned(), e))?;

    // Overflow cap 4096 + truncation sentinel barrier_id=0 (#913 L2).
    let s_ovf = mgr.create_input_capture_session("org.tear.OvfBar".to_owned(), 3, &qh, 200);
    s_ovf.clear_pending_barriers();
    for id in 1..=(64_u32 + 4096 + 1) {
        s_ovf.add_barrier(id, -100, -100, -100, -50);
    }
    s_ovf.commit_barriers(state.portal_bridge.input_capture_zone_set(), 1);
    let deadline = Instant::now() + SYNC_TIMEOUT;
    loop {
        let _ = conn.flush();
        let _ = display.dispatch_clients(&mut state);
        let _ = display.flush_clients();
        let _ = queue.dispatch_pending(&mut cli);
        if let Some(guard) = queue.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(&mut cli);
        if cli
            .events
            .iter()
            .any(|(tag, ev)| *tag == 200 && ev == "barriers_committed")
            || Instant::now() >= deadline
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    if !cli
        .events
        .iter()
        .any(|(tag, ev)| *tag == 200 && ev == "barrier_failed:0")
    {
        return Err((
            "ic-overflow-no-sentinel".to_owned(),
            format!(
                "expected barrier_failed:0 truncation sentinel, got len={} sample={:?}",
                cli.events.len(),
                &cli.events[..cli.events.len().min(5)]
            ),
        ));
    }
    s_ovf.destroy();
    cli.events.clear();
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut display, &mut state),
    )
    .map_err(|e| ("ic-ovf-cleanup".to_owned(), e))?;

    // Deterministic session_seq FIFO on tie, initial nonzero mods, and post-key mod ordering (#913 L1/L2).
    let zs = state.portal_bridge.input_capture_zone_set();
    let s1 = mgr.create_input_capture_session("org.tear.Seq1".to_owned(), 3, &qh, 10);
    let s2 = mgr.create_input_capture_session("org.tear.Seq2".to_owned(), 3, &qh, 20);
    for (s, cid) in [(&s1, 1_u32), (&s2, 2_u32)] {
        s.clear_pending_barriers();
        s.add_barrier(cid, 0, 0, 1919, 0);
        s.commit_barriers(zs, cid);
        s.enable();
    }
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut display, &mut state),
    )
    .map_err(|e| ("ic-seq-setup".to_owned(), e))?;
    cli.events.clear();
    // Hold Shift_L before crossing so initial modifiers are nonzero.
    state.handle_key_event(Keycode::new(42 + 8), KeyState::Pressed, 10);
    state.apply_pointer_motion(smithay::utils::Point::from((500.0, 2.0)), 11);
    state.apply_pointer_motion(smithay::utils::Point::from((500.0, -5.0)), 12);
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut display, &mut state),
    )
    .map_err(|e| ("ic-seq-fire".to_owned(), e))?;
    if !cli
        .events
        .iter()
        .any(|(tag, ev)| *tag == 10 && ev.starts_with("activated:"))
    {
        return Err((
            "ic-seq-fifo".to_owned(),
            format!(
                "expected earlier session_seq (tag 10) to win tie, got {:?}",
                cli.events
            ),
        ));
    }
    if !cli
        .events
        .iter()
        .any(|(tag, ev)| *tag == 10 && ev.starts_with("mods:") && ev != "mods:0")
    {
        return Err((
            "ic-initial-mods".to_owned(),
            format!(
                "expected nonzero initial modifiers on activation, got {:?}",
                cli.events
            ),
        ));
    }
    cli.events.clear();
    state.handle_key_event(Keycode::new(29 + 8), KeyState::Pressed, 13);
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut display, &mut state),
    )
    .map_err(|e| ("ic-post-mod".to_owned(), e))?;
    let key_pos = cli
        .events
        .iter()
        .position(|(tag, ev)| *tag == 10 && ev == "key:29");
    let mod_pos = cli
        .events
        .iter()
        .position(|(tag, ev)| *tag == 10 && ev.starts_with("mods:"));
    match (key_pos, mod_pos) {
        (Some(kp), Some(mp)) if kp < mp => {}
        other => {
            return Err((
                "ic-mod-before-key".to_owned(),
                format!(
                    "expected KeyboardKey before KeyboardModifiers, got {other:?} in {:?}",
                    cli.events
                ),
            ));
        }
    }
    state.handle_key_event(Keycode::new(29 + 8), KeyState::Released, 14);
    state.handle_key_event(Keycode::new(42 + 8), KeyState::Released, 15);
    s1.release(0, 1, 1919.0, 1079.0);
    s1.disable();
    s2.disable();
    s1.clear_pending_barriers();
    s1.add_barrier(11, 0, 1080, 1920, 1080);
    s1.commit_barriers(zs, 11);
    s1.enable();
    s2.clear_pending_barriers();
    s2.add_barrier(22, 1920, 0, 1920, 1080);
    s2.commit_barriers(zs, 22);
    s2.enable();
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut display, &mut state),
    )
    .map_err(|e| ("ic-earliest-t-setup".to_owned(), e))?;
    cli.events.clear();
    state.apply_pointer_motion(smithay::utils::Point::from((1919.0, 1079.0)), 16);
    state.apply_pointer_motion(smithay::utils::Point::from((1924.0, 1079.5)), 17);
    kylver_tear_support::wayland::pump_queue(
        &conn,
        &mut queue,
        &mut cli,
        (&mut display, &mut state),
    )
    .map_err(|e| ("ic-earliest-t-fire".to_owned(), e))?;
    if !cli
        .events
        .iter()
        .any(|(tag, ev)| *tag == 20 && ev == "activated:22")
    {
        return Err((
            "ic-earliest-t-lost".to_owned(),
            format!(
                "expected later session_seq (tag 20) with earlier t to win, got {:?}",
                cli.events
            ),
        ));
    }
    s1.destroy();
    s2.destroy();
    Ok(())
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
) -> Result<Option<String>, String> {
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

    let mut next_token = None;
    if let Some(tok) = restore_token {
        let before = picker_calls.load(std::sync::atomic::Ordering::SeqCst);
        let mut opts = HashMap::new();
        opts.insert("capabilities".to_owned(), OwnedValue::from(CAP_POINTER));
        opts.insert("persist_mode".to_owned(), OwnedValue::from(2_u32));
        opts.insert(
            "restore_token".to_owned(),
            OwnedValue::from(Str::from(tok.to_owned())),
        );
        let req = next_req();
        let sess = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/session/tear/tok")
            .expect("path");
        let (code, res): (u32, HashMap<String, OwnedValue>) = proxy
            .call(
                "CreateSession",
                &(req, sess.clone(), "com.deskflow.Tear", "", &opts),
            )
            .await
            .map_err(|e| e.to_string())?;
        if code != 0 {
            return Err(format!("restore_token reuse failed with code {code}"));
        }
        next_token = res
            .get("restore_token")
            .and_then(|v| <&str>::try_from(v).ok())
            .map(str::to_owned);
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
    Ok(next_token)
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
