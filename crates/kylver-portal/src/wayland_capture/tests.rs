// SPDX-License-Identifier: MIT

use super::CursorMode;

fn encode_wl_msg(object_id: u32, opcode: u16, payload: &[u8]) -> Vec<u8> {
    let total_len = 8 + payload.len();
    let size_and_op = ((total_len as u32) << 16) | u32::from(opcode);
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&object_id.to_ne_bytes());
    out.extend_from_slice(&size_and_op.to_ne_bytes());
    out.extend_from_slice(payload);
    out
}

fn push_wl_string(buf: &mut Vec<u8>, s: &str) {
    let len_with_nul = (s.len() + 1) as u32;
    buf.extend_from_slice(&len_with_nul.to_ne_bytes());
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn encode_wl_global(registry_id: u32, name: u32, interface: &str, version: u32) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&name.to_ne_bytes());
    push_wl_string(&mut payload, interface);
    payload.extend_from_slice(&version.to_ne_bytes());
    encode_wl_msg(registry_id, 0, &payload)
}

fn encode_wl_callback_done(callback_id: u32, serial: u32) -> Vec<u8> {
    let mut out = encode_wl_msg(callback_id, 0, &serial.to_ne_bytes());
    out.extend_from_slice(&encode_wl_msg(1, 1, &callback_id.to_ne_bytes()));
    out
}

fn encode_wl_output_name_and_done(output_id: u32, name: &str) -> Vec<u8> {
    let mut payload = Vec::new();
    push_wl_string(&mut payload, name);
    let mut out = encode_wl_msg(output_id, 4, &payload);
    out.extend_from_slice(&encode_wl_msg(output_id, 2, &[]));
    out
}

fn read_wl_msg(sock: &mut std::os::unix::net::UnixStream) -> (u32, u16, Vec<u8>) {
    use std::io::Read;

    let mut hdr = [0_u8; 8];
    sock.read_exact(&mut hdr).expect("read Wayland header");
    let object_id = u32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let size_and_op = u32::from_ne_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let size = (size_and_op >> 16) as usize;
    let opcode = (size_and_op & 0xffff) as u16;
    let payload_len = size.saturating_sub(8);
    let mut payload = vec![0_u8; payload_len];
    if payload_len > 0 {
        sock.read_exact(&mut payload)
            .expect("read Wayland message payload");
    }
    (object_id, opcode, payload)
}

struct MockRegistry {
    socket: std::os::unix::net::UnixStream,
    id: u32,
}

impl MockRegistry {
    fn advertise_globals(&mut self) {
        use std::io::Write;
        for (name, iface, ver) in [
            (1_u32, "wl_shm", 1_u32),
            (2, "wl_output", 4),
            (3, "ext_output_image_capture_source_manager_v1", 1),
            (4, "ext_image_copy_capture_manager_v1", 1),
        ] {
            self.socket
                .write_all(&encode_wl_global(self.id, name, iface, ver))
                .expect("write wl_registry.global");
        }
    }

    fn bind(&mut self, payload: &[u8]) {
        use std::io::Write;
        let global_name = u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);
        let new_id_off = payload.len() - 4;
        let new_id = u32::from_ne_bytes([
            payload[new_id_off],
            payload[new_id_off + 1],
            payload[new_id_off + 2],
            payload[new_id_off + 3],
        ]);
        if global_name == 2 {
            self.socket
                .write_all(&encode_wl_output_name_and_done(new_id, "DP-TEST"))
                .expect("write wl_output.name + done");
        }
    }

    fn handshake(mut self) -> (std::os::unix::net::UnixStream, u32) {
        use std::io::Write;
        let mut syncs_answered = 0_u32;
        while syncs_answered < 2 {
            let (obj_id, opcode, payload) = read_wl_msg(&mut self.socket);
            let Some(first) = payload.first_chunk::<4>() else {
                continue;
            };
            match (obj_id, opcode) {
                (1, 1) => self.id = u32::from_ne_bytes(*first),
                (1, 0) => {
                    let cb_id = u32::from_ne_bytes(*first);
                    if syncs_answered == 0 && self.id != 0 {
                        self.advertise_globals();
                    }
                    syncs_answered += 1;
                    self.socket
                        .write_all(&encode_wl_callback_done(cb_id, syncs_answered))
                        .expect("write wl_callback.done");
                }
                (id, 0) if id == self.id && payload.len() >= 12 => {
                    self.bind(&payload);
                }
                _ => {}
            }
        }
        (self.socket, self.id)
    }
}

fn mock_socket_pair() -> (
    std::os::unix::net::UnixStream,
    std::os::unix::net::UnixStream,
) {
    use std::{os::unix::net::UnixStream, time::Duration};
    let (client_sock, server_sock) = UnixStream::pair().expect("UnixStream::pair");
    server_sock
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set server read timeout");
    server_sock
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("set server write timeout");

    (client_sock, server_sock)
}

pub(crate) fn spawn_test_mock_client() -> (
    super::WaylandCaptureClient,
    std::os::unix::net::UnixStream,
    u32,
) {
    use std::thread;

    use wayland_client::Connection;

    let (client_sock, server_sock) = mock_socket_pair();
    let server_handle = thread::spawn(move || {
        MockRegistry {
            socket: server_sock,
            id: 0,
        }
        .handshake()
    });

    let conn = Connection::from_socket(client_sock).expect("Connection::from_socket");
    let client = super::WaylandCaptureClient::connect_with_connection(conn)
        .expect("connect_with_connection");
    let (server_sock, registry_id) = server_handle.join().expect("server handshake thread");
    (client, server_sock, registry_id)
}

#[tokio::test]
async fn explicit_shutdown_rejects_commands_while_peer_remains_connected() {
    use super::{CaptureError, CaptureSessionCommand, CaptureTarget};

    let (client, _peer, _) = spawn_test_mock_client();
    let session_id = client.allocate_session_id();
    client.shutdown();
    assert!(!client.is_alive());
    assert!(matches!(
        client.send_session_command(CaptureSessionCommand::Pause { session_id }),
        Err(CaptureError::WorkerStopped)
    ));
    assert!(matches!(
        client
            .capture_snapshot(CaptureTarget::Output("DP-TEST".to_owned()), false)
            .await,
        Err(CaptureError::WorkerStopped)
    ));
}

#[tokio::test]
async fn wayland_worker_blocks_at_idle_after_startup_events_and_commands() {
    use std::{io::Write, time::Duration};

    use super::{CaptureError, CaptureTarget};

    let (client, mut server_sock, registry_id) = spawn_test_mock_client();
    assert!(client.is_alive());
    assert_eq!(client.outputs().len(), 1);
    assert_eq!(client.outputs()[0].connector_name, "DP-TEST");

    // 1. Idle right after startup: worker must block in poll() without busy-spinning.
    tokio::time::sleep(Duration::from_millis(25)).await;
    let idle_start = client.poll_iterations();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let idle_after_startup = client.poll_iterations();
    assert!(
        idle_after_startup.saturating_sub(idle_start) <= 2,
        "worker spun while idle after startup: before={idle_start} after={idle_after_startup}"
    );

    // 2. Wake with incoming Wayland events, then verify it returns cleanly to blocking idle.
    for global_name in 100..105_u32 {
        server_sock
            .write_all(&encode_wl_global(
                registry_id,
                global_name,
                "kylver_test_unused_global",
                1,
            ))
            .expect("write synthetic wl_registry.global");
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    let after_events = client.poll_iterations();
    assert!(
        after_events > idle_start,
        "worker should wake to dispatch incoming Wayland events"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;
    let idle_after_events = client.poll_iterations();
    assert!(
        idle_after_events.saturating_sub(after_events) <= 2,
        "worker spun while idle after Wayland events: before={after_events} after={idle_after_events}"
    );

    // 3. Wake with a worker command (snapshot for missing output), then verify idle blocking.
    let snap_err = client
        .capture_snapshot_with_timeout(
            CaptureTarget::Output("NONEXISTENT".to_owned()),
            false,
            Duration::from_secs(1),
        )
        .await
        .expect_err("unknown output snapshot must error");
    assert!(matches!(snap_err, CaptureError::TargetNotFound(_)));

    tokio::time::sleep(Duration::from_millis(25)).await;
    let after_cmd = client.poll_iterations();
    tokio::time::sleep(Duration::from_millis(150)).await;
    let idle_after_cmd = client.poll_iterations();
    assert!(
        idle_after_cmd.saturating_sub(after_cmd) <= 2,
        "worker spun while idle after command: before={after_cmd} after={idle_after_cmd}"
    );

    client.shutdown();
    assert!(!client.is_alive());
}

#[tokio::test]
async fn wayland_worker_handles_partial_reads_eagain_and_prepare_read_none_without_spinning() {
    use std::{io::Write, time::Duration};

    let (client, mut server_sock, registry_id) = spawn_test_mock_client();

    // Write only the first 4 bytes of a 12-byte wl_display.delete_id message so the worker's
    // read hits EAGAIN/WouldBlock mid-frame; it must return to blocking poll() without spinning.
    let full_msg = encode_wl_msg(1, 1, &999_u32.to_ne_bytes());
    server_sock
        .write_all(&full_msg[..4])
        .expect("write partial Wayland header");
    tokio::time::sleep(Duration::from_millis(25)).await;
    let partial_start = client.poll_iterations();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let partial_end = client.poll_iterations();
    assert!(
        partial_end.saturating_sub(partial_start) <= 2,
        "worker spun on partial read / EAGAIN: before={partial_start} after={partial_end}"
    );

    // Complete the message plus another full event, then confirm idle blocking resumes.
    let mut rest = full_msg[4..].to_vec();
    rest.extend_from_slice(&encode_wl_global(
        registry_id,
        200,
        "kylver_test_unused_global",
        1,
    ));
    server_sock
        .write_all(&rest)
        .expect("write remainder + global");
    tokio::time::sleep(Duration::from_millis(25)).await;
    let completed_start = client.poll_iterations();
    tokio::time::sleep(Duration::from_millis(120)).await;
    let completed_end = client.poll_iterations();
    assert!(
        completed_end.saturating_sub(completed_start) <= 2,
        "worker spun after completing partial read: before={completed_start} after={completed_end}"
    );
    client.shutdown();

    check_buffered_events();
    check_prepare_read_retries();
}

fn check_buffered_events() {
    use std::{io::Write, os::unix::net::UnixStream};
    use wayland_client::{
        Connection, Dispatch, EventQueue, QueueHandle,
        protocol::wl_registry::{self, WlRegistry},
    };

    use super::prepare_read_after_dispatch;

    // Directly verify `prepare_read_after_dispatch` drains buffered EventQueue events when
    // `event_queue.prepare_read()` returns `None` instead of spinning.
    struct CountGlobals {
        seen: usize,
    }
    impl Dispatch<WlRegistry, ()> for CountGlobals {
        fn event(
            state: &mut Self,
            _: &WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(event, wl_registry::Event::Global { .. }) {
                state.seen += 1;
            }
        }
    }

    let (c_sock, mut s_sock) = UnixStream::pair().expect("UnixStream::pair");
    let conn = Connection::from_socket(c_sock).expect("Connection::from_socket");
    let mut queue: EventQueue<CountGlobals> = conn.new_event_queue();
    let qh = queue.handle();
    let mut counter = CountGlobals { seen: 0 };
    let _reg = conn.display().get_registry(&qh, ());
    conn.flush().expect("flush get_registry");

    let (obj_id, opcode, payload) = read_wl_msg(&mut s_sock);
    assert_eq!((obj_id, opcode), (1, 1));
    let reg_id = u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);

    s_sock
        .write_all(&encode_wl_global(reg_id, 1, "kylver_buffered_global", 1))
        .expect("write buffered global");
    // Read into EventQueue without calling dispatch_pending() so the event sits buffered.
    let guard = queue.prepare_read().expect("initial prepare_read");
    assert!(guard.read().expect("read buffered global") >= 1);
    assert_eq!(counter.seen, 0);

    let (fresh_guard, flush_pending) = prepare_read_after_dispatch(&conn, &mut queue, &mut counter)
        .expect("prepare_read_after_dispatch drains buffered queue");
    drop(fresh_guard);
    assert!(!flush_pending);
    assert_eq!(counter.seen, 1);
}

fn check_prepare_read_retries() {
    // Verify `prepare_read() == None` (buffered events remaining on sys/libwayland backends)
    // drains via dispatch_pending and succeeds once clear, and aborts boundedly instead of
    // busy-spinning if prepare_read() never yields a guard.
    let mut attempts = 0_usize;
    let (token, flush_needed) = super::prepare_read_with(|| {
        attempts += 1;
        Ok(((attempts >= 3).then_some("guard"), false))
    })
    .expect("transient prepare_read() == None must recover after dispatch");
    assert_eq!(token, "guard");
    assert!(!flush_needed);
    assert_eq!(attempts, 3);

    let mut stuck_attempts = 0_usize;
    let stuck_err = super::prepare_read_with(|| -> Result<(Option<()>, bool), _> {
        stuck_attempts += 1;
        Ok((None, false))
    })
    .expect_err("persistent prepare_read() == None must fail boundedly instead of spinning");
    assert_eq!(stuck_attempts, super::MAX_PREPARE_READ_ATTEMPTS);
    assert!(stuck_err.to_string().contains("prepare_read"));
}

#[tokio::test]
async fn wayland_worker_exits_cleanly_on_peer_eof_and_half_close_without_spinning() {
    use std::time::Duration;

    use super::{
        CaptureError, CaptureSessionCommand, CaptureSessionEvent, CaptureTarget, StopReason,
    };

    // 1. Full peer close (POLLHUP): tears down active session + pending snapshot and exits.
    let (client, server_sock, _registry_id) = spawn_test_mock_client();
    let client = std::sync::Arc::new(client);
    let (session_id, mut session_rx) = client
        .start_session(
            CaptureTarget::Output("DP-TEST".to_owned()),
            CursorMode::Hidden,
            false,
        )
        .expect("start continuous session");

    let client_for_snap = std::sync::Arc::clone(&client);
    let snap_task = tokio::spawn(async move {
        client_for_snap
            .capture_snapshot_with_timeout(
                CaptureTarget::Output("DP-TEST".to_owned()),
                false,
                Duration::from_secs(2),
            )
            .await
    });

    // Give the worker a moment to register the session & snapshot before peer EOF.
    tokio::time::sleep(Duration::from_millis(30)).await;
    drop(server_sock);

    let stopped_ev = tokio::time::timeout(Duration::from_secs(1), session_rx.recv())
        .await
        .expect("session stop event must arrive promptly on peer EOF")
        .expect("session channel must emit Stopped before closing");
    assert!(matches!(
        stopped_ev,
        CaptureSessionEvent::Stopped {
            reason: StopReason::Disconnected
        }
    ));

    let snap_res = tokio::time::timeout(Duration::from_secs(1), snap_task)
        .await
        .expect("snapshot future must resolve promptly on peer EOF")
        .expect("snapshot task join");
    assert!(matches!(snap_res, Err(CaptureError::WorkerStopped)));

    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while client.is_alive() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !client.is_alive(),
        "worker must mark itself not-alive and exit cleanly on peer EOF"
    );
    assert!(
        client.poll_iterations() < 50,
        "worker spun on peer EOF: iterations={}",
        client.poll_iterations()
    );
    assert!(matches!(
        client.send_session_command(CaptureSessionCommand::Pause { session_id }),
        Err(CaptureError::WorkerStopped)
    ));

    check_half_close().await;
}

async fn check_half_close() {
    use std::{net::Shutdown, time::Duration};
    // 2. Peer write-side half-close (Shutdown::Write): also exits cleanly without spinning.
    let (client2, server_sock2, _registry_id2) = spawn_test_mock_client();
    server_sock2
        .shutdown(Shutdown::Write)
        .expect("half-close peer write end");
    let deadline2 = std::time::Instant::now() + Duration::from_secs(1);
    while client2.is_alive() && std::time::Instant::now() < deadline2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !client2.is_alive(),
        "worker must exit cleanly on peer write half-close"
    );
    assert!(
        client2.poll_iterations() < 50,
        "worker spun on half-close: iterations={}",
        client2.poll_iterations()
    );
    drop(server_sock2);
}

fn read_wl_msg_until(
    sock: &mut std::os::unix::net::UnixStream,
    predicate: impl Fn(u32, u16, &[u8]) -> bool,
) -> (u32, u16, Vec<u8>) {
    loop {
        let (obj_id, opcode, payload) = read_wl_msg(sock);
        if predicate(obj_id, opcode, &payload) {
            return (obj_id, opcode, payload);
        }
    }
}

fn read_u32_ne(bytes: &[u8], offset: usize) -> u32 {
    let chunk = bytes[offset..offset + 4]
        .try_into()
        .expect("4-byte u32 slice");
    u32::from_ne_bytes(chunk)
}

fn encode_session_constraints(session_id: u32, width: u32, height: u32) -> Vec<u8> {
    let mut size_payload = Vec::with_capacity(8);
    size_payload.extend_from_slice(&width.to_ne_bytes());
    size_payload.extend_from_slice(&height.to_ne_bytes());
    let mut out = encode_wl_msg(session_id, 0, &size_payload);
    out.extend_from_slice(&encode_wl_msg(session_id, 1, &0_u32.to_ne_bytes()));
    out.extend_from_slice(&encode_wl_msg(session_id, 4, &[]));
    out
}

fn encode_frame_ready(frame_id: u32, damage: Option<(i32, i32, i32, i32)>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some((x, y, w, h)) = damage {
        let mut dmg = Vec::with_capacity(16);
        dmg.extend_from_slice(&x.to_ne_bytes());
        dmg.extend_from_slice(&y.to_ne_bytes());
        dmg.extend_from_slice(&w.to_ne_bytes());
        dmg.extend_from_slice(&h.to_ne_bytes());
        out.extend_from_slice(&encode_wl_msg(frame_id, 1, &dmg));
    }
    out.extend_from_slice(&encode_wl_msg(frame_id, 3, &[]));
    out
}

fn make_memfd_export(width: u32, height: u32) -> crate::pw_stream::PwBufferExport {
    let stride = width * 4;
    let byte_size = (stride * height) as usize;
    let fd = rustix::fs::memfd_create("kylver-ext-test", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("memfd_create");
    rustix::fs::ftruncate(&fd, byte_size as u64).expect("ftruncate");
    crate::pw_stream::PwBufferExport::MemFd {
        fd,
        width,
        height,
        stride,
        format: crate::dmabuf_pool::PixelFormat::Argb8888,
        byte_size,
    }
}

fn capture_frame_damage(
    sock: &mut std::os::unix::net::UnixStream,
    capture_session_id: u32,
    expected_buf_id: u32,
) -> (u32, Vec<(i32, i32, i32, i32)>) {
    let (_, _, create_payload) =
        read_wl_msg_until(sock, |id, op, _| id == capture_session_id && op == 0);
    let frame_id = read_u32_ne(&create_payload, 0);
    let mut attached = None;
    let mut damages = Vec::new();
    loop {
        let (id, op, payload) = read_wl_msg(sock);
        if id == frame_id {
            match op {
                1 => attached = Some(read_u32_ne(&payload, 0)),
                2 => damages.push((
                    read_u32_ne(&payload, 0) as i32,
                    read_u32_ne(&payload, 4) as i32,
                    read_u32_ne(&payload, 8) as i32,
                    read_u32_ne(&payload, 12) as i32,
                )),
                3 => break,
                _ => {}
            }
        }
        assert!(
            !(op == 0 && id != capture_session_id && payload.len() >= 20),
            "unexpected extra wl_shm_pool.create_buffer during frame reuse"
        );
    }
    assert_eq!(attached, Some(expected_buf_id));
    (frame_id, damages)
}

#[tokio::test]
async fn external_slot_reuses_wl_buffer_tracks_damage_and_destroys_on_unregister() {
    use super::{CaptureSessionCommand, CaptureSessionEvent, CaptureTarget};
    use std::{io::Write, time::Duration};

    let (client, mut sock, _registry_id) = spawn_test_mock_client();
    let (session_id, mut rx) = client
        .start_external_session(
            CaptureTarget::Output("DP-TEST".to_owned()),
            CursorMode::Hidden,
            false,
        )
        .expect("start_external_session");

    let (_, _, sess_payload) = read_wl_msg_until(&mut sock, |_, op, p| op == 0 && p.len() == 12);
    let wl_capture_session_id = read_u32_ne(&sess_payload, 0);
    sock.write_all(&encode_session_constraints(wl_capture_session_id, 64, 64))
        .expect("send constraints");
    let ev = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("constraints timeout")
        .expect("constraints event");
    assert!(matches!(ev, CaptureSessionEvent::ConstraintsChanged(_)));

    client
        .send_session_command(CaptureSessionCommand::RegisterBuffer {
            session_id,
            pool_generation: 1,
            slot_id: 1,
            buffer: make_memfd_export(64, 64),
        })
        .expect("register slot 1");
    let (_, _, pool_payload) = read_wl_msg_until(&mut sock, |_, op, p| op == 0 && p.len() == 8);
    let wl_pool_id = read_u32_ne(&pool_payload, 0);
    let (_, _, buf_payload) = read_wl_msg_until(&mut sock, |id, op, _| id == wl_pool_id && op == 0);
    let wl_buf_id = read_u32_ne(&buf_payload, 0);

    client
        .send_session_command(CaptureSessionCommand::OfferSlot {
            session_id,
            pool_generation: 1,
            slot_id: 1,
        })
        .expect("offer slot 1 first frame");
    let (frame1, dmg1) = capture_frame_damage(&mut sock, wl_capture_session_id, wl_buf_id);
    assert_eq!(dmg1, vec![(0, 0, 64, 64)]);
    sock.write_all(&encode_frame_ready(frame1, Some((4, 5, 10, 12))))
        .expect("ready frame 1");
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("frame1 timeout")
            .expect("frame1 event"),
        CaptureSessionEvent::SlotFrameReady(frame) if frame.slot_id == 1
    ));

    client
        .send_session_command(CaptureSessionCommand::OfferSlot {
            session_id,
            pool_generation: 1,
            slot_id: 1,
        })
        .expect("offer slot 1 second frame");
    let (frame2, dmg2) = capture_frame_damage(&mut sock, wl_capture_session_id, wl_buf_id);
    assert!(dmg2.is_empty());
    sock.write_all(&encode_frame_ready(frame2, Some((0, 0, 8, 8))))
        .expect("ready frame 2");
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("frame2 timeout")
            .expect("frame2 event"),
        CaptureSessionEvent::SlotFrameReady(frame) if frame.slot_id == 1
    ));

    client
        .send_session_command(CaptureSessionCommand::Pause { session_id })
        .expect("pause resets slot damage");
    client
        .send_session_command(CaptureSessionCommand::Resume { session_id })
        .expect("resume");
    client
        .send_session_command(CaptureSessionCommand::OfferSlot {
            session_id,
            pool_generation: 1,
            slot_id: 1,
        })
        .expect("offer slot 1 after pause");
    let (frame3, dmg3) = capture_frame_damage(&mut sock, wl_capture_session_id, wl_buf_id);
    assert_eq!(dmg3, vec![(0, 0, 64, 64)]);
    sock.write_all(&encode_frame_ready(frame3, None))
        .expect("ready frame 3");
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.recv()).await;

    client
        .send_session_command(CaptureSessionCommand::UnregisterBuffer {
            session_id,
            pool_generation: 1,
            slot_id: 1,
        })
        .expect("unregister slot 1");
    let (destroyed_id, _, _) = read_wl_msg_until(&mut sock, |id, op, _| id == wl_buf_id && op == 0);
    assert_eq!(destroyed_id, wl_buf_id);
    let (destroyed_pool, _, _) =
        read_wl_msg_until(&mut sock, |id, op, _| id == wl_pool_id && op == 1);
    assert_eq!(destroyed_pool, wl_pool_id);

    client.shutdown();
}
