// SPDX-License-Identifier: MIT

use std::{
    fs::File,
    io::{Seek as _, SeekFrom, Write as _},
    os::fd::AsFd as _,
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::Arc,
};

use kylver_core::Size;
use smithay::{
    reexports::wayland_server::{Client as ServerClient, Display},
    wayland::security_context::SecurityContext,
};
use wayland_client::{
    Connection, EventQueue, QueueHandle,
    backend::protocol::ProtocolError,
    protocol::{
        wl_buffer, wl_compositor::WlCompositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1,
    xdg::{
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        toplevel_icon::v1::client::{
            xdg_toplevel_icon_manager_v1::{self, XdgToplevelIconManagerV1},
            xdg_toplevel_icon_v1::{self, XdgToplevelIconV1},
        },
    },
};

use super::{
    ClientState, KylverState,
    pointer_focus::wayland::{ack_configure, dispatch_event},
    test_state,
};
use crate::toplevel_icon::{
    MAX_STORED_ICON_DIMENSION, MAX_TOPLEVEL_ICON_DIMENSION, PREFERRED_ICON_SIZES,
    sanitize_icon_name,
};

#[derive(Default)]
struct IconClient {
    compositor: Option<WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    single_pixel: Option<WpSinglePixelBufferManagerV1>,
    icon_mgr: Option<XdgToplevelIconManagerV1>,
    icon_mgr_version: Option<u32>,
    icon_sizes: Vec<i32>,
    icon_done_count: u32,
}

dispatch_event!(
    IconClient,
    wl_registry::WlRegistry,
    |client, proxy, event, qh| {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    client.compositor = Some(proxy.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    client.shm = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    client.wm_base = Some(proxy.bind(name, version.min(6), qh, ()));
                }
                "wp_single_pixel_buffer_manager_v1" => {
                    client.single_pixel = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                "xdg_toplevel_icon_manager_v1" => {
                    client.icon_mgr_version = Some(version);
                    client.icon_mgr = Some(proxy.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
);
dispatch_event!(
    IconClient,
    XdgToplevelIconManagerV1,
    |client, _proxy, event, _qh| {
        match event {
            xdg_toplevel_icon_manager_v1::Event::IconSize { size } => {
                client.icon_sizes.push(size);
            }
            xdg_toplevel_icon_manager_v1::Event::Done => {
                client.icon_done_count += 1;
            }
            _ => {}
        }
    }
);
dispatch_event!(IconClient, xdg_surface::XdgSurface, |_, surf, ev, _| {
    ack_configure(surf, ev)
});
wayland_client::delegate_noop!(IconClient: ignore WlCompositor);
wayland_client::delegate_noop!(IconClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(IconClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(IconClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(IconClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(IconClient: ignore xdg_wm_base::XdgWmBase);
wayland_client::delegate_noop!(IconClient: ignore xdg_toplevel::XdgToplevel);
wayland_client::delegate_noop!(IconClient: ignore WpSinglePixelBufferManagerV1);
wayland_client::delegate_noop!(IconClient: ignore XdgToplevelIconV1);

fn pump_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    eq: &mut EventQueue<IconClient>,
    client: &mut IconClient,
) {
    for _ in 0..8 {
        let _ = conn.flush();
        let _ = display.dispatch_clients(state);
        let _ = display.flush_clients();
        let _ = eq.dispatch_pending(client);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = eq.dispatch_pending(client);
    }
}

fn connect_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    creator_client_id: Option<smithay::reexports::wayland_server::backend::ClientId>,
) -> (ServerClient, Connection, EventQueue<IconClient>, IconClient) {
    let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
    let client_data: Arc<dyn smithay::reexports::wayland_server::backend::ClientData> =
        match creator_client_id {
            Some(creator_id) => {
                let mut cs = ClientState::default();
                cs.security_context = Some(SecurityContext {
                    sandbox_engine: Some("flatpak".to_owned()),
                    app_id: Some("org.example.Sandboxed".to_owned()),
                    instance_id: Some("sbx-icon".to_owned()),
                    creator_client_id: creator_id,
                });
                Arc::new(cs)
            }
            None => Arc::new(ClientState::default()),
        };
    let server_client = display
        .handle()
        .insert_client(server_sock, client_data)
        .expect("insert_client");
    let conn = Connection::from_socket(client_sock).expect("client connection");
    let mut eq = conn.new_event_queue::<IconClient>();
    let qh = eq.handle();
    let _registry = conn.display().get_registry(&qh, ());
    let mut client = IconClient::default();
    pump_client(display, state, &conn, &mut eq, &mut client);
    pump_client(display, state, &conn, &mut eq, &mut client);
    (server_client, conn, eq, client)
}

fn make_shm_buffer_with_pixels(
    qh: &QueueHandle<IconClient>,
    shm: &wl_shm::WlShm,
    w: i32,
    h: i32,
    format: wl_shm::Format,
    pixels: &[u8],
) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let fd = rustix::fs::memfd_create(c"kylver-icon-test", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("memfd");
    let mut file = File::from(fd);
    file.write_all(pixels).expect("write pixels");
    file.flush().expect("flush pixels");
    let pool = shm.create_pool(file.as_fd(), pixels.len() as i32, qh, ());
    let buf = pool.create_buffer(0, w, h, w * 4, format, qh, ());
    (file, pool, buf)
}

fn solid_pixels_u32(w: usize, h: usize, word: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(w * h * 4);
    for _ in 0..(w * h) {
        bytes.extend_from_slice(&word.to_ne_bytes());
    }
    bytes
}

fn map_toplevel(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    eq: &mut EventQueue<IconClient>,
    client: &mut IconClient,
) -> (
    wl_surface::WlSurface,
    xdg_surface::XdgSurface,
    xdg_toplevel::XdgToplevel,
    File,
    wl_shm_pool::WlShmPool,
    wl_buffer::WlBuffer,
) {
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let shm = client.shm.as_ref().expect("shm").clone();
    let wm = client.wm_base.as_ref().expect("wm_base").clone();
    let surf = comp.create_surface(&qh, ());
    let xdg_surf = wm.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    toplevel.set_app_id("org.example.IconApp".to_owned());
    toplevel.set_title("Icon Test Window".to_owned());
    surf.commit();
    pump_client(display, state, conn, eq, client);

    let px = solid_pixels_u32(16, 16, 0xFF10_2030);
    let (file, pool, buf) =
        make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Argb8888, &px);
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    pump_client(display, state, conn, eq, client);
    (surf, xdg_surf, toplevel, file, pool, buf)
}

fn decode_png_rgba(path: &PathBuf) -> (u32, u32, Vec<u8>) {
    let file = File::open(path).expect("open cached PNG");
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().expect("read PNG header");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("png buf size")];
    let info = reader.next_frame(&mut buf).expect("decode PNG frame");
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

#[test]
fn sanitize_icon_name_rejects_paths_and_control_chars() {
    assert_eq!(sanitize_icon_name("firefox"), Some("firefox".to_owned()));
    assert_eq!(
        sanitize_icon_name("  org.example.App-1_icon  "),
        Some("org.example.App-1_icon".to_owned())
    );
    assert_eq!(sanitize_icon_name(""), None);
    assert_eq!(sanitize_icon_name("   "), None);
    assert_eq!(sanitize_icon_name("../etc/passwd"), None);
    assert_eq!(sanitize_icon_name("/etc/shadow"), None);
    assert_eq!(sanitize_icon_name("a/b"), None);
    assert_eq!(sanitize_icon_name("a\\b"), None);
    assert_eq!(sanitize_icon_name("bad\0name"), None);
    assert_eq!(sanitize_icon_name("bad\nname"), None);
    assert_eq!(sanitize_icon_name(".hidden"), None);
}

#[test]
fn global_advertised_with_preferred_sizes_for_regular_and_sandboxed_clients() {
    let (mut display, mut state) = test_state("kylver-icon-global", Size::new(1280, 720));
    let (reg_server, _rc, _req, regular) = connect_client(&mut display, &mut state, None);
    assert_eq!(regular.icon_mgr_version, Some(1));
    assert_eq!(regular.icon_sizes, PREFERRED_ICON_SIZES);
    assert_eq!(regular.icon_done_count, 1);

    let (_sbx_server, _sc, _seq, sandboxed) =
        connect_client(&mut display, &mut state, Some(reg_server.id()));
    assert_eq!(sandboxed.icon_mgr_version, Some(1));
    assert_eq!(sandboxed.icon_sizes, PREFERRED_ICON_SIZES);
    assert_eq!(sandboxed.icon_done_count, 1);
}

#[test]
fn named_icon_is_double_buffered_survives_icon_destroy_and_clears_on_none_or_empty() {
    let (mut display, mut state) = test_state("kylver-icon-named", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let (surf, _xdg_surf, toplevel, _file, _pool, _buf) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let qh = eq.handle();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let icon = mgr.create_icon(&qh, ());
    icon.set_name("org.example.Mail".to_owned());
    mgr.set_icon(&toplevel, Some(&icon));
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let before_commit = state.window_summaries();
    assert_eq!(before_commit.len(), 1);
    assert_eq!(before_commit[0].icon_name, None);

    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    icon.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let after_commit = state.window_summaries();
    assert_eq!(
        after_commit[0].icon_name.as_deref(),
        Some("org.example.Mail")
    );
    assert_eq!(after_commit[0].icon_path, None);

    // Setting an empty icon resets the toplevel icon just like None.
    let empty_icon = mgr.create_icon(&qh, ());
    mgr.set_icon(&toplevel, Some(&empty_icon));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(state.window_summaries()[0].icon_name, None);

    // Setting a path-traversal name is sanitized to None.
    let bad_name_icon = mgr.create_icon(&qh, ());
    bad_name_icon.set_name("../secret".to_owned());
    mgr.set_icon(&toplevel, Some(&bad_name_icon));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(state.window_summaries()[0].icon_name, None);

    // Named icon followed by None clears cleanly.
    let icon2 = mgr.create_icon(&qh, ());
    icon2.set_name("firefox".to_owned());
    mgr.set_icon(&toplevel, Some(&icon2));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        state.window_summaries()[0].icon_name.as_deref(),
        Some("firefox")
    );
    mgr.set_icon(&toplevel, None);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(state.window_summaries()[0].icon_name, None);
}

#[test]
fn shm_buffer_icon_copies_pixels_replaces_duplicates_and_cleans_up_files() {
    let (mut display, mut state) = test_state("kylver-icon-shm", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let (surf, _xdg_surf, toplevel, _file, _pool, _buf) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let qh = eq.handle();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let icon = mgr.create_icon(&qh, ());
    // Premultiplied ARGB8888: A=0x80 (128), R=0x40 (64 -> ~128 straight), G=0x00, B=0x80 (128 -> 255 straight).
    let old_px = solid_pixels_u32(32, 32, 0xFF00_FF00);
    let (_f_old, _p_old, buf_old) =
        make_shm_buffer_with_pixels(&qh, &shm, 32, 32, wl_shm::Format::Argb8888, &old_px);
    icon.add_buffer(&buf_old, 1);

    // Replacing (32x32, scale 1) releases the old buffer hook so destroying buf_old is legal.
    let new_px = solid_pixels_u32(32, 32, 0x8040_0080);
    let (mut f_new, _p_new, buf_new) =
        make_shm_buffer_with_pixels(&qh, &shm, 32, 32, wl_shm::Format::Argb8888, &new_px);
    icon.add_buffer(&buf_new, 1);
    buf_old.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(conn.protocol_error().is_none());

    // Also add a 64x64 XRGB8888 buffer (exact preferred target size) at scale 2.
    let best_px = solid_pixels_u32(64, 64, 0x0011_2233);
    let (mut f_best, _p_best, buf_best) =
        make_shm_buffer_with_pixels(&qh, &shm, 64, 64, wl_shm::Format::Xrgb8888, &best_px);
    icon.add_buffer(&buf_best, 2);

    mgr.set_icon(&toplevel, Some(&icon));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    // Destroy icon first, then buffers, and zero backing memfds — copied pixels must survive.
    icon.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    buf_new.destroy();
    buf_best.destroy();
    f_new.seek(SeekFrom::Start(0)).expect("seek new");
    f_new.write_all(&vec![0u8; new_px.len()]).expect("zero new");
    f_best.seek(SeekFrom::Start(0)).expect("seek best");
    f_best
        .write_all(&vec![0u8; best_px.len()])
        .expect("zero best");
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(conn.protocol_error().is_none());

    let path1 = PathBuf::from(
        state.window_summaries()[0]
            .icon_path
            .clone()
            .expect("icon_path"),
    );
    let (w, h, rgba) = decode_png_rgba(&path1);
    assert_eq!((w, h), (64, 64));
    assert_eq!(&rgba[..4], &[0x11, 0x22, 0x33, 0xFF]);
    assert_eq!(state.toplevel_icon.cached_file_count(), 1);

    // Replace with the premultiplied ARGB8888 buffer icon and confirm old file is deleted.
    let icon2 = mgr.create_icon(&qh, ());
    let premul_px = solid_pixels_u32(32, 32, 0x8040_0080);
    let (_fp, _pp, buf_premul) =
        make_shm_buffer_with_pixels(&qh, &shm, 32, 32, wl_shm::Format::Argb8888, &premul_px);
    icon2.add_buffer(&buf_premul, 1);
    mgr.set_icon(&toplevel, Some(&icon2));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let path2 = PathBuf::from(
        state.window_summaries()[0]
            .icon_path
            .clone()
            .expect("icon_path 2"),
    );
    assert_ne!(path1, path2);
    assert!(!path1.exists(), "replaced cached PNG must be removed");
    let (w2, h2, rgba2) = decode_png_rgba(&path2);
    assert_eq!((w2, h2), (32, 32));
    assert_eq!(&rgba2[..4], &[128, 0, 255, 128]);

    // Destroying the toplevel removes the cached icon file.
    icon2.destroy();
    toplevel.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(!path2.exists(), "destroyed window icon PNG must be removed");
    assert_eq!(state.toplevel_icon.cached_file_count(), 0);
}

#[test]
fn icon_set_before_initial_map_applies_on_map_and_clears_on_none() {
    let (mut display, mut state) = test_state("kylver-icon-premap", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let shm = client.shm.as_ref().expect("shm").clone();
    let wm = client.wm_base.as_ref().expect("wm_base").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let surf = comp.create_surface(&qh, ());
    let xdg_surf = wm.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    let icon = mgr.create_icon(&qh, ());
    icon.set_name("org.example.PreMap".to_owned());
    let px = solid_pixels_u32(24, 24, 0xFFAA_BBCC);
    let (_f, _p, ibuf) =
        make_shm_buffer_with_pixels(&qh, &shm, 24, 24, wl_shm::Format::Argb8888, &px);
    icon.add_buffer(&ibuf, 1);
    mgr.set_icon(&toplevel, Some(&icon));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let win_px = solid_pixels_u32(16, 16, 0xFF00_0000);
    let (_wf, _wp, wbuf) =
        make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Argb8888, &win_px);
    surf.attach(Some(&wbuf), 0, 0);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let summaries = state.window_summaries();
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        summaries[0].icon_name.as_deref(),
        Some("org.example.PreMap")
    );
    assert!(summaries[0].icon_path.is_some());
    let cached = PathBuf::from(summaries[0].icon_path.clone().expect("path"));
    assert!(cached.exists());

    mgr.set_icon(&toplevel, None);
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(!cached.exists());
    assert_eq!(state.window_summaries()[0].icon_name, None);
    assert_eq!(state.window_summaries()[0].icon_path, None);
}

#[test]
fn set_name_after_set_icon_raises_immutable_without_panicking() {
    let (mut display, mut state) = test_state("kylver-icon-imm-name", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let (_surf, _xdg_surf, toplevel, _file, _pool, _buf) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let qh = eq.handle();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let icon = mgr.create_icon(&qh, ());
    icon.set_name("first".to_owned());
    mgr.set_icon(&toplevel, Some(&icon));
    icon.set_name("second".to_owned());
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let err: ProtocolError = conn.protocol_error().expect("expected immutable error");
    assert_eq!(err.code, xdg_toplevel_icon_v1::Error::Immutable as u32);
}

#[test]
fn add_buffer_after_set_icon_raises_immutable_without_panicking() {
    let (mut display, mut state) = test_state("kylver-icon-imm-buf", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let (_surf, _xdg_surf, toplevel, _file, _pool, _buf) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let qh = eq.handle();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let icon = mgr.create_icon(&qh, ());
    icon.set_name("immutable-test".to_owned());
    mgr.set_icon(&toplevel, Some(&icon));
    let px = solid_pixels_u32(16, 16, 0xFF11_2233);
    let (_f, _p, ibuf) =
        make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Argb8888, &px);
    icon.add_buffer(&ibuf, 1);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    let err: ProtocolError = conn.protocol_error().expect("expected immutable error");
    assert_eq!(err.code, xdg_toplevel_icon_v1::Error::Immutable as u32);
}

#[test]
fn non_square_non_shm_and_oversized_buffers_raise_invalid_buffer() {
    // 1. Non-square SHM buffer.
    {
        let (mut display, mut state) = test_state("kylver-icon-nonsq", Size::new(1280, 720));
        let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
        let qh = eq.handle();
        let shm = client.shm.as_ref().expect("shm").clone();
        let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();
        let icon = mgr.create_icon(&qh, ());
        let px = solid_pixels_u32(32, 16, 0xFF11_2233);
        let (_f, _p, buf) =
            make_shm_buffer_with_pixels(&qh, &shm, 32, 16, wl_shm::Format::Argb8888, &px);
        icon.add_buffer(&buf, 1);
        pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
        let err = conn.protocol_error().expect("expected invalid_buffer");
        assert_eq!(err.code, xdg_toplevel_icon_v1::Error::InvalidBuffer as u32);
    }

    // 2. Non-SHM single-pixel buffer.
    {
        let (mut display, mut state) = test_state("kylver-icon-nonshm", Size::new(1280, 720));
        let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
        let qh = eq.handle();
        let spb = client.single_pixel.as_ref().expect("single_pixel").clone();
        let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();
        let icon = mgr.create_icon(&qh, ());
        let buf = spb.create_u32_rgba_buffer(0, 0, 0, u32::MAX, &qh, ());
        icon.add_buffer(&buf, 1);
        pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
        let err = conn.protocol_error().expect("expected invalid_buffer");
        assert_eq!(err.code, xdg_toplevel_icon_v1::Error::InvalidBuffer as u32);
    }

    // 3. Oversized square SHM buffer.
    {
        let (mut display, mut state) = test_state("kylver-icon-huge", Size::new(1280, 720));
        let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
        let qh = eq.handle();
        let shm = client.shm.as_ref().expect("shm").clone();
        let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();
        let icon = mgr.create_icon(&qh, ());
        let dim = (MAX_TOPLEVEL_ICON_DIMENSION + 1) as i32;
        let len = (dim as usize) * (dim as usize) * 4;
        let fd = rustix::fs::memfd_create(c"kylver-icon-huge", rustix::fs::MemfdFlags::CLOEXEC)
            .expect("memfd");
        let file = File::from(fd);
        file.set_len(len as u64).expect("set_len");
        let pool = shm.create_pool(file.as_fd(), len as i32, &qh, ());
        let buf = pool.create_buffer(0, dim, dim, dim * 4, wl_shm::Format::Argb8888, &qh, ());
        icon.add_buffer(&buf, 1);
        pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
        let err = conn.protocol_error().expect("expected invalid_buffer");
        assert_eq!(err.code, xdg_toplevel_icon_v1::Error::InvalidBuffer as u32);
    }
}

#[test]
fn destroying_buffer_before_icon_raises_no_buffer() {
    let (mut display, mut state) = test_state("kylver-icon-nobuf", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let icon = mgr.create_icon(&qh, ());
    let px = solid_pixels_u32(16, 16, 0xFF11_2233);
    let (_f, _p, buf) =
        make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Argb8888, &px);
    icon.add_buffer(&buf, 1);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);

    buf.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let err = conn.protocol_error().expect("expected no_buffer");
    assert_eq!(err.code, xdg_toplevel_icon_v1::Error::NoBuffer as u32);
}

#[test]
fn unsupported_format_and_invalid_scale_raise_invalid_buffer() {
    for scale in [0, -1, 17] {
        let (mut display, mut state) = test_state("kylver-icon-scale", Size::new(1280, 720));
        let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
        let qh = eq.handle();
        let shm = client.shm.as_ref().expect("shm").clone();
        let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();
        let icon = mgr.create_icon(&qh, ());
        let px = solid_pixels_u32(16, 16, 0xFF11_2233);
        let (_f, _p, buf) =
            make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Argb8888, &px);
        icon.add_buffer(&buf, scale);
        pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
        let err = conn.protocol_error().expect("expected invalid_buffer");
        assert_eq!(err.code, xdg_toplevel_icon_v1::Error::InvalidBuffer as u32);
    }

    let (mut display, mut state) = test_state("kylver-icon-fmt", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();
    let icon = mgr.create_icon(&qh, ());
    let fd = rustix::fs::memfd_create(c"kylver-icon-fmt", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("memfd");
    let file = File::from(fd);
    let len = 16 * 16 * 2;
    file.set_len(len as u64).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), len, &qh, ());
    let buf = pool.create_buffer(0, 16, 16, 32, wl_shm::Format::Rgb565, &qh, ());
    icon.add_buffer(&buf, 1);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let err = conn.protocol_error().expect("expected invalid_format");
    assert_eq!(err.code, wl_shm::Error::InvalidFormat as u32);
}

#[test]
fn abgr8888_and_xbgr8888_icon_buffers_decode_accurately() {
    let (mut display, mut state) = test_state("kylver-icon-abgr", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let (surf, _xdg_surf, toplevel, _file, _pool, _buf) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let qh = eq.handle();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let icon_abgr = mgr.create_icon(&qh, ());
    let abgr_px = solid_pixels_u32(16, 16, 0xFF33_2211);
    let (_fa, _pa, bufa) =
        make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Abgr8888, &abgr_px);
    icon_abgr.add_buffer(&bufa, 1);
    mgr.set_icon(&toplevel, Some(&icon_abgr));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let path_a = PathBuf::from(
        state.window_summaries()[0]
            .icon_path
            .clone()
            .expect("abgr icon_path"),
    );
    let (_, _, rgba_a) = decode_png_rgba(&path_a);
    assert_eq!(&rgba_a[..4], &[0x11, 0x22, 0x33, 0xFF]);

    let icon_xbgr = mgr.create_icon(&qh, ());
    let xbgr_px = solid_pixels_u32(16, 16, 0x0044_5566);
    let (_fx, _px, bufx) =
        make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Xbgr8888, &xbgr_px);
    icon_xbgr.add_buffer(&bufx, 1);
    mgr.set_icon(&toplevel, Some(&icon_xbgr));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let path_x = PathBuf::from(
        state.window_summaries()[0]
            .icon_path
            .clone()
            .expect("xbgr icon_path"),
    );
    let (_, _, rgba_x) = decode_png_rgba(&path_x);
    assert_eq!(&rgba_x[..4], &[0x66, 0x55, 0x44, 0xFF]);
}

#[test]
fn freeze_clears_builder_quota_and_live_icon_cap_rejects_excess_buffers() {
    let (mut display, mut state) = test_state("kylver-icon-quota", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let (surf, _xdg_surf, toplevel, _file, _pool, _buf) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let qh = eq.handle();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let icon = mgr.create_icon(&qh, ());
    let px = solid_pixels_u32(16, 16, 0xFFAA_BBCC);
    let (_f, _p, buf) =
        make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Argb8888, &px);
    icon.add_buffer(&buf, 1);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        state.toplevel_icon.client_quota_usage(&sc.id()),
        (1, 16 * 16 * 4)
    );

    // Freezing releases non-best builder bytes while keeping best_rgba retained in the quota.
    mgr.set_icon(&toplevel, Some(&icon));
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        state.toplevel_icon.client_quota_usage(&sc.id()),
        (1, 16 * 16 * 4)
    );
    assert_eq!(
        state.toplevel_icon.cached_file_count(),
        0,
        "PNG encode/write is deferred until commit"
    );

    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(state.toplevel_icon.cached_file_count(), 1);

    // Creating beyond MAX_ICONS_PER_CLIENT rejects add_buffer on the over-quota handle.
    let mut icons = vec![icon];
    for _ in 1..crate::toplevel_icon::MAX_ICONS_PER_CLIENT {
        icons.push(mgr.create_icon(&qh, ()));
    }
    let overflow = mgr.create_icon(&qh, ());
    overflow.add_buffer(&buf, 1);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let err = conn.protocol_error().expect("expected over-quota error");
    assert_eq!(err.code, xdg_toplevel_icon_v1::Error::InvalidBuffer as u32);
    for handle in icons {
        handle.destroy();
    }
    overflow.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(state.toplevel_icon.watcher_count(), 0);
}

#[test]
fn identical_icon_buffers_deduplicate_png_files_and_unmapped_set_icon_skips_disk() {
    let (mut display, mut state) = test_state("kylver-icon-dedup", Size::new(1280, 720));
    let (_sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let wm = client.wm_base.as_ref().expect("wm_base").clone();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let px = solid_pixels_u32(16, 16, 0xFF00_EE44);
    let (_f, _p, buf) =
        make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Argb8888, &px);

    // Unmapped commit must not write a PNG file to disk.
    let unmapped_surf = comp.create_surface(&qh, ());
    let unmapped_xdg = wm.get_xdg_surface(&unmapped_surf, &qh, ());
    let unmapped_tl = unmapped_xdg.get_toplevel(&qh, ());
    let i0 = mgr.create_icon(&qh, ());
    i0.add_buffer(&buf, 1);
    mgr.set_icon(&unmapped_tl, Some(&i0));
    unmapped_surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(state.toplevel_icon.cached_file_count(), 0);

    // Two mapped windows with identical icon bytes share one cached PNG file.
    let (s1, _x1, tl1, _f1, _p1, _b1) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let (s2, _x2, tl2, _f2, _p2, _b2) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let i1 = mgr.create_icon(&qh, ());
    i1.add_buffer(&buf, 1);
    mgr.set_icon(&tl1, Some(&i1));
    s1.commit();
    let i2 = mgr.create_icon(&qh, ());
    i2.add_buffer(&buf, 1);
    mgr.set_icon(&tl2, Some(&i2));
    s2.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(state.toplevel_icon.cached_file_count(), 1);

    // Removing one window keeps the shared PNG alive until the second window closes.
    tl1.destroy();
    s1.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(state.toplevel_icon.cached_file_count(), 1);

    tl2.destroy();
    s2.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(state.toplevel_icon.cached_file_count(), 0);
}

#[test]
fn retained_best_rgba_quota_tracks_frozen_and_unmapped_destroyed_icons() {
    use crate::toplevel_icon::MAX_PENDING_BYTES_PER_CLIENT;

    let dim = MAX_STORED_ICON_DIMENSION as i32;
    let one_icon_bytes = (MAX_STORED_ICON_DIMENSION as usize).pow(2) * 4;
    let max_retained = MAX_PENDING_BYTES_PER_CLIENT / one_icon_bytes;

    let (mut display, mut state) = test_state("kylver-icon-retained", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let qh = eq.handle();
    let comp = client.compositor.as_ref().expect("compositor").clone();
    let wm = client.wm_base.as_ref().expect("wm_base").clone();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let fd = rustix::fs::memfd_create(c"kylver-icon-256", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("memfd");
    let file = File::from(fd);
    file.set_len(one_icon_bytes as u64).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), one_icon_bytes as i32, &qh, ());
    let big_buf = pool.create_buffer(0, dim, dim, dim * 4, wl_shm::Format::Argb8888, &qh, ());

    let mut unmapped = Vec::with_capacity(max_retained);
    for idx in 0..max_retained {
        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let tl = xdg.get_toplevel(&qh, ());
        let icon = mgr.create_icon(&qh, ());
        icon.add_buffer(&big_buf, 1);
        if idx == 0 {
            icon.add_buffer(&big_buf, 2);
            pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
            assert_eq!(
                state.toplevel_icon.client_quota_usage(&sc.id()),
                (1, one_icon_bytes * 2)
            );
        }
        mgr.set_icon(&tl, Some(&icon));
        icon.destroy();
        pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
        assert_eq!(
            state.toplevel_icon.client_quota_usage(&sc.id()),
            (0, one_icon_bytes * (idx + 1))
        );
        assert_eq!(state.toplevel_icon.cached_file_count(), 0);
        unmapped.push((surf, xdg, tl));
    }

    // Destroying one unmapped toplevel releases its retained RGBA bytes immediately.
    let (s0, x0, tl0) = unmapped.pop().expect("last unmapped");
    tl0.destroy();
    x0.destroy();
    s0.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        state.toplevel_icon.client_quota_usage(&sc.id()),
        (0, one_icon_bytes * (max_retained - 1))
    );

    // Refill to the cap, then confirm an extra icon buffer fails with InvalidBuffer.
    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    let refill = mgr.create_icon(&qh, ());
    refill.add_buffer(&big_buf, 1);
    mgr.set_icon(&tl, Some(&refill));
    refill.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert_eq!(
        state.toplevel_icon.client_quota_usage(&sc.id()),
        (0, MAX_PENDING_BYTES_PER_CLIENT)
    );
    unmapped.push((surf, xdg, tl));

    let overflow = mgr.create_icon(&qh, ());
    let small_px = solid_pixels_u32(16, 16, 0xFF11_2233);
    let (_fs, _ps, small_buf) =
        make_shm_buffer_with_pixels(&qh, &shm, 16, 16, wl_shm::Format::Argb8888, &small_px);
    overflow.add_buffer(&small_buf, 1);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let err = conn
        .protocol_error()
        .expect("expected retained quota error");
    assert_eq!(err.code, xdg_toplevel_icon_v1::Error::InvalidBuffer as u32);

    drop(unmapped);
    drop(overflow);
    drop(small_buf);
    drop(big_buf);
    drop(pool);
    drop(conn);
    let _ = display.dispatch_clients(&mut state);
    let _ = display.dispatch_clients(&mut state);
    assert_eq!(state.toplevel_icon.client_quota_usage(&sc.id()), (0, 0));
}

fn quadrant_pixels_u32(dim: usize) -> Vec<u8> {
    let half = dim / 2;
    let mut bytes = Vec::with_capacity(dim * dim * 4);
    for y in 0..dim {
        for x in 0..dim {
            let word: u32 = match (x < half, y < half) {
                (true, true) => 0xFFFF_0000,   // top-left: red
                (false, true) => 0xFF00_FF00,  // top-right: green
                (true, false) => 0xFF00_00FF,  // bottom-left: blue
                (false, false) => 0xFFFF_FFFF, // bottom-right: white
            };
            bytes.extend_from_slice(&word.to_ne_bytes());
        }
    }
    bytes
}

#[test]
fn oversized_square_icons_downscale_on_ingest_with_quadrant_and_premul_fidelity() {
    let (mut display, mut state) = test_state("kylver-icon-786", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let (surf, _xdg_surf, toplevel, _file, _pool, _buf) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let qh = eq.handle();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    // Tidal Hi-Fi ships a 786x786 square PNG window icon.
    let quad_px = quadrant_pixels_u32(786);
    let (_fq, _pq, quad_buf) =
        make_shm_buffer_with_pixels(&qh, &shm, 786, 786, wl_shm::Format::Argb8888, &quad_px);
    let icon = mgr.create_icon(&qh, ());
    icon.add_buffer(&quad_buf, 1);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(conn.protocol_error().is_none());
    let stored_bytes = (MAX_STORED_ICON_DIMENSION as usize).pow(2) * 4;
    assert_eq!(
        state.toplevel_icon.client_quota_usage(&sc.id()),
        (1, stored_bytes)
    );

    mgr.set_icon(&toplevel, Some(&icon));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let path = PathBuf::from(state.window_summaries()[0].icon_path.clone().expect("path"));
    let (w, h, rgba) = decode_png_rgba(&path);
    assert_eq!(
        (w, h),
        (MAX_STORED_ICON_DIMENSION, MAX_STORED_ICON_DIMENSION)
    );
    let dim = MAX_STORED_ICON_DIMENSION as usize;
    let px_at = |x: usize, y: usize| &rgba[(y * dim + x) * 4..(y * dim + x + 1) * 4];
    assert_eq!(px_at(16, 16), &[255, 0, 0, 255]);
    assert_eq!(px_at(dim - 16, 16), &[0, 255, 0, 255]);
    assert_eq!(px_at(16, dim - 16), &[0, 0, 255, 255]);
    assert_eq!(px_at(dim - 16, dim - 16), &[255, 255, 255, 255]);

    // 1024x1024 premultiplied ARGB8888 downscales with exact unpremultiplied RGBA.
    let premul_px = solid_pixels_u32(1024, 1024, 0x8040_0080);
    let (_fp, _pp, premul_buf) =
        make_shm_buffer_with_pixels(&qh, &shm, 1024, 1024, wl_shm::Format::Argb8888, &premul_px);
    let icon2 = mgr.create_icon(&qh, ());
    icon2.add_buffer(&premul_buf, 2);
    mgr.set_icon(&toplevel, Some(&icon2));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let path2 = PathBuf::from(
        state.window_summaries()[0]
            .icon_path
            .clone()
            .expect("path2"),
    );
    let (w2, h2, rgba2) = decode_png_rgba(&path2);
    assert_eq!(
        (w2, h2),
        (MAX_STORED_ICON_DIMENSION, MAX_STORED_ICON_DIMENSION)
    );
    assert_eq!(&rgba2[..4], &[128, 0, 255, 128]);
}

#[test]
fn oversized_icons_key_by_source_dimension_and_cap_4096_memory() {
    let (mut display, mut state) = test_state("kylver-icon-4096", Size::new(1280, 720));
    let (sc, conn, mut eq, mut client) = connect_client(&mut display, &mut state, None);
    let (surf, _xdg_surf, toplevel, _file, _pool, _buf) =
        map_toplevel(&mut display, &mut state, &conn, &mut eq, &mut client);
    let qh = eq.handle();
    let shm = client.shm.as_ref().expect("shm").clone();
    let mgr = client.icon_mgr.as_ref().expect("icon_mgr").clone();

    let max_dim = MAX_TOPLEVEL_ICON_DIMENSION as i32;
    let sparse_len = (max_dim as usize) * (max_dim as usize) * 4;
    let fd = rustix::fs::memfd_create(c"kylver-icon-4096", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("memfd");
    let file = File::from(fd);
    file.set_len(sparse_len as u64).expect("set_len");
    let pool = shm.create_pool(file.as_fd(), sparse_len as i32, &qh, ());
    let buf_4096 = pool.create_buffer(
        0,
        max_dim,
        max_dim,
        max_dim * 4,
        wl_shm::Format::Argb8888,
        &qh,
        (),
    );

    let px_256 = solid_pixels_u32(256, 256, 0xFF12_3456);
    let (_f2, _p2, buf_256) =
        make_shm_buffer_with_pixels(&qh, &shm, 256, 256, wl_shm::Format::Argb8888, &px_256);

    let icon = mgr.create_icon(&qh, ());
    icon.add_buffer(&buf_4096, 1);
    icon.add_buffer(&buf_256, 1);
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    assert!(conn.protocol_error().is_none());

    // Both buffers are stored at 256x256 (256 KiB each) and keyed independently by source size.
    let one_stored = (MAX_STORED_ICON_DIMENSION as usize).pow(2) * 4;
    assert_eq!(
        state.toplevel_icon.client_quota_usage(&sc.id()),
        (1, one_stored * 2)
    );

    // Selection prefers 256 over 4096 (closer to TARGET_ICON_PX = 64).
    mgr.set_icon(&toplevel, Some(&icon));
    surf.commit();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let path = PathBuf::from(state.window_summaries()[0].icon_path.clone().expect("path"));
    let (w, h, rgba) = decode_png_rgba(&path);
    assert_eq!((w, h), (256, 256));
    assert_eq!(&rgba[..4], &[0x12, 0x34, 0x56, 0xFF]);

    // Destroying buf_4096 before icon still raises NoBuffer (was not overwritten by buf_256).
    buf_4096.destroy();
    pump_client(&mut display, &mut state, &conn, &mut eq, &mut client);
    let err = conn.protocol_error().expect("expected no_buffer");
    assert_eq!(err.code, xdg_toplevel_icon_v1::Error::NoBuffer as u32);
}
