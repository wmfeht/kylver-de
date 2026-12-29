// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{
    collections::HashMap as StdHashMap,
    fs::File,
    io::{IoSlice, Read as _, Write as _},
    os::fd::{AsFd as _, BorrowedFd},
    path::Path,
};

use kylver_gpu::TearingPolicy;
use kylver_tokens::ThemeStore;
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};
use smithay::utils::{Logical, Rectangle};

use super::*;
use crate::{focus::FocusTarget, ime::sync_text_input_focus};

pub(super) fn unscaled_scanout_caps(size: (u32, u32)) -> OutputScanoutCaps {
    OutputScanoutCaps {
        output_size: Size::new(size.0 as i32, size.1 as i32),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: Vec::new(),
        supports_explicit_sync: false,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: TearingPolicy::Off,
        hdr_enabled: false,
        output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
        disallow_overlays_for_capture_tap: false,
    }
}

fn wl_msg_u32s(obj: u32, op: u16, args: &[u32]) -> Vec<u8> {
    let size = u16::try_from(8 + args.len() * 4).expect("msg size");
    let mut out = Vec::with_capacity(usize::from(size));
    out.extend_from_slice(&obj.to_ne_bytes());
    out.extend_from_slice(&((u32::from(size) << 16) | u32::from(op)).to_ne_bytes());
    for &a in args {
        out.extend_from_slice(&a.to_ne_bytes());
    }
    out
}

fn wl_bind_msg(reg: u32, name: u32, iface: &str, ver_and_id: (u32, u32)) -> Vec<u8> {
    let (ver, new_id) = ver_and_id;
    let str_len = iface.len() + 1;
    let padded = (str_len + 3) & !3;
    let total = 8 + 4 + 4 + padded + 4 + 4;
    let size = u16::try_from(total).expect("bind size");
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&reg.to_ne_bytes());
    out.extend_from_slice(&(u32::from(size) << 16).to_ne_bytes());
    out.extend_from_slice(&name.to_ne_bytes());
    out.extend_from_slice(&(u32::try_from(str_len).expect("len")).to_ne_bytes());
    out.extend_from_slice(iface.as_bytes());
    out.resize(out.len() + (padded - iface.len()), 0);
    out.extend_from_slice(&ver.to_ne_bytes());
    out.extend_from_slice(&new_id.to_ne_bytes());
    out
}

fn send_raw_wl(
    sock: &mut UnixStream,
    bytes: &[u8],
    server: (&mut Display<KylverState>, &mut KylverState),
) {
    let (display, state) = server;
    sock.write_all(bytes).expect("write raw wl");
    sock.flush().expect("flush raw wl");
    for _ in 0..3 {
        display.dispatch_clients(state).expect("dispatch");
        display.flush_clients().expect("flush");
    }
}

fn send_raw_wl_with_fd(
    sock: &UnixStream,
    bytes: &[u8],
    fd: BorrowedFd<'_>,
    server: (&mut Display<KylverState>, &mut KylverState),
) {
    let (display, state) = server;
    let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut cmsg_buf = SendAncillaryBuffer::new(&mut cmsg_space);
    let fds = [fd];
    assert!(cmsg_buf.push(SendAncillaryMessage::ScmRights(&fds)));
    let ios = [IoSlice::new(bytes)];
    let sent = sendmsg(sock, &ios, &mut cmsg_buf, SendFlags::empty()).expect("sendmsg fd");
    assert_eq!(sent, bytes.len());
    for _ in 0..3 {
        display.dispatch_clients(state).expect("dispatch");
        display.flush_clients().expect("flush");
    }
}

fn drain_raw_wl(sock: &mut UnixStream) -> Vec<u8> {
    sock.set_nonblocking(true).expect("nonblocking");
    let mut out = Vec::new();
    let mut buf = [0_u8; 4096];
    loop {
        match sock.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => panic!("read raw wl failed: {e}"),
        }
    }
    sock.set_nonblocking(false).expect("blocking");
    out
}

fn parse_registry_global_entry(bytes: &[u8], off: usize, sz: usize) -> Option<(String, u32)> {
    if sz < 16 {
        return None;
    }
    let name = u32::from_ne_bytes(bytes[off + 8..off + 12].try_into().expect("name"));
    let slen = u32::from_ne_bytes(bytes[off + 12..off + 16].try_into().expect("slen")) as usize;
    if slen == 0 || off + 16 + slen > off + sz {
        return None;
    }
    let iface = String::from_utf8_lossy(&bytes[off + 16..off + 16 + slen - 1]).into_owned();
    Some((iface, name))
}

fn parse_raw_globals(bytes: &[u8], reg_id: u32) -> StdHashMap<String, u32> {
    let mut globals = StdHashMap::new();
    let mut off = 0_usize;
    while off + 8 <= bytes.len() {
        let obj = u32::from_ne_bytes(bytes[off..off + 4].try_into().expect("obj"));
        let hdr = u32::from_ne_bytes(bytes[off + 4..off + 8].try_into().expect("hdr"));
        let op = (hdr & 0xffff) as u16;
        let sz = (hdr >> 16) as usize;
        if sz < 8 || off + sz > bytes.len() {
            break;
        }
        let is_global = obj == reg_id && op == 0;
        if is_global && let Some((iface, name)) = parse_registry_global_entry(bytes, off, sz) {
            globals.insert(iface, name);
        }
        off += sz;
    }
    globals
}

struct FocusedAppForIme {
    _client_handle: smithay::reexports::wayland_server::Client,
    _conn: Connection,
    _surf: WlSurface,
    _xdg: XdgSurface,
    _top: XdgToplevel,
    win_id: WindowId,
    expected_origin: (i32, i32),
}

fn setup_focused_app_for_ime(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    dims: (u32, u32),
) -> FocusedAppForIme {
    let (app_srv, app_cli) = UnixStream::pair().expect("app pair");
    let client_handle = display
        .handle()
        .insert_client(app_srv, Arc::new(ClientState::default()))
        .expect("insert app");
    let conn = Connection::from_socket(app_cli).expect("app conn");
    let mut app_q = conn.new_event_queue::<BasicXdgShmClient>();
    let app_qh = app_q.handle();
    let mut app_client = BasicXdgShmClient::default();
    let _app_reg = conn.display().get_registry(&app_qh, ());
    pump_wayland_client((display, state), (&conn, &mut app_q, &mut app_client), 4);

    let surf = app_client
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&app_qh, ());
    let xdg = app_client
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&surf, &app_qh, ());
    let top = xdg.get_toplevel(&app_qh, ());
    surf.commit();
    pump_wayland_client((display, state), (&conn, &mut app_q, &mut app_client), 4);

    let win_id = *state.windows.keys().next().expect("app window");
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: Rect::new(0.0, 0.0, dims.0 as f32, dims.1 as f32),
    });
    settle_springs(state, 180);

    let server_app_surf = state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .expect("server app wl_surface");
    let insets = crate::ssd_input::window_content_insets(
        state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let content_rect = insets.content_rect(state.visual_pose(win_id).expect("app pose").rect);
    sync_text_input_focus(state, Some(&FocusTarget::Wayland(server_app_surf)));
    let caret = Rectangle::<i32, Logical>::new((20, 16).into(), (2, 12).into());
    state.ime.set_last_cursor_rectangle(Some(caret));
    let expected_origin = (
        (content_rect.x.round() as i32) + 20,
        (content_rect.y.round() as i32) + 16 + 12 + 4,
    );
    FocusedAppForIme {
        _client_handle: client_handle,
        _conn: conn,
        _surf: surf,
        _xdg: xdg,
        _top: top,
        win_id,
        expected_origin,
    }
}

fn mount_magenta_ime_popup(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> (smithay::reexports::wayland_server::Client, UnixStream, File) {
    let (im_srv, mut im_cli) = UnixStream::pair().expect("im pair");
    let im_handle = display
        .handle()
        .insert_client(im_srv, Arc::new(ClientState::default()))
        .expect("insert im");
    send_raw_wl(&mut im_cli, &wl_msg_u32s(1, 1, &[2]), (display, state));
    let globals = parse_raw_globals(&drain_raw_wl(&mut im_cli), 2);

    let mut setup = Vec::new();
    setup.extend_from_slice(&wl_bind_msg(
        2,
        *globals.get("wl_seat").expect("wl_seat"),
        "wl_seat",
        (7, 3),
    ));
    setup.extend_from_slice(&wl_bind_msg(
        2,
        *globals.get("wl_compositor").expect("wl_compositor"),
        "wl_compositor",
        (6, 4),
    ));
    setup.extend_from_slice(&wl_bind_msg(
        2,
        *globals
            .get("zwp_input_method_manager_v2")
            .expect("zwp_input_method_manager_v2"),
        "zwp_input_method_manager_v2",
        (1, 5),
    ));
    setup.extend_from_slice(&wl_bind_msg(
        2,
        *globals.get("wl_shm").expect("wl_shm"),
        "wl_shm",
        (1, 6),
    ));
    setup.extend_from_slice(&wl_msg_u32s(4, 0, &[7]));
    setup.extend_from_slice(&wl_msg_u32s(5, 0, &[3, 8]));
    setup.extend_from_slice(&wl_msg_u32s(8, 4, &[9, 7]));
    send_raw_wl(&mut im_cli, &setup, (display, state));

    let (pop_w, pop_h) = (32_u32, 20_u32);
    let pop_stride = pop_w * 4;
    let pop_bytes = (pop_stride * pop_h) as usize;
    let mut shm_file: File = tempfile::tempfile().expect("ime shm tempfile");
    let mut magenta = Vec::with_capacity(pop_bytes);
    for _ in 0..(pop_w * pop_h) {
        magenta.extend_from_slice(&[255_u8, 0, 255, 255]);
    }
    shm_file.write_all(&magenta).expect("write magenta");
    shm_file.flush().expect("flush magenta");

    let create_pool = wl_msg_u32s(6, 0, &[10, pop_bytes as u32]);
    send_raw_wl_with_fd(&im_cli, &create_pool, shm_file.as_fd(), (display, state));

    let mut attach_commit = Vec::new();
    attach_commit.extend_from_slice(&wl_msg_u32s(10, 0, &[11, 0, pop_w, pop_h, pop_stride, 0]));
    attach_commit.extend_from_slice(&wl_msg_u32s(7, 1, &[11, 0, 0]));
    attach_commit.extend_from_slice(&wl_msg_u32s(7, 2, &[0, 0, pop_w, pop_h]));
    attach_commit.extend_from_slice(&wl_msg_u32s(7, 6, &[]));
    send_raw_wl(&mut im_cli, &attach_commit, (display, state));
    (im_handle, im_cli, shm_file)
}

fn render_and_readback_frame(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target: (&wgpu::Texture, &wgpu::TextureView, (u32, u32)),
    opts: StageBRenderOptions,
) -> Vec<u8> {
    let (host, state, panel_host) = hosts;
    let (tex, view, (out_w, out_h)) = target;
    let _ = host
        .render_frame_into_view(
            state,
            panel_host,
            view,
            Some(tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            opts,
        )
        .expect("render frame");
    readback_texture_rgba(panel_host.context(), tex, out_w, out_h).expect("readback frame")
}

struct SampleFrame<'a> {
    rgba: &'a [u8],
    width: u32,
}

impl<'a> SampleFrame<'a> {
    fn new(rgba: &'a [u8], width: u32) -> Self {
        Self { rgba, width }
    }

    fn at(&self, pos: (u32, u32)) -> [u8; 4] {
        pixel_at(self.rgba, self.width, pos.0, pos.1)
    }
}

fn verify_ime_pixels_across_modes(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    dims: (u32, u32),
    win_id: WindowId,
    expected_origin: (i32, i32),
) {
    let (host, state, panel_host) = hosts;
    let (out_w, out_h) = dims;
    let sample_pos = (
        (expected_origin.0 + 12) as u32,
        (expected_origin.1 + 10) as u32,
    );
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
        | wgpu::TextureUsages::TEXTURE_BINDING
        | wgpu::TextureUsages::COPY_SRC;
    let (target_tex, target_view) =
        create_offscreen_target(panel_host.context(), out_w, out_h, usage);
    let opts = StageBRenderOptions {
        include_cursor: false,
        ..StageBRenderOptions::display()
    };

    let rgba = render_and_readback_frame(
        (host, state, panel_host),
        (&target_tex, &target_view, dims),
        opts,
    );
    let frame = SampleFrame::new(&rgba, out_w);
    let (px_inside_ime, px_overlay_bg) = (frame.at(sample_pos), frame.at((4, 4)));
    assert!(
        px_inside_ime[0] >= 240 && px_inside_ime[1] <= 15 && px_inside_ime[2] >= 240,
        "IME popup must composite ABOVE PanelLayer::Overlay, got {px_inside_ime:?}"
    );
    assert!(
        px_overlay_bg[0] <= 20 && px_overlay_bg[1] >= 200 && px_overlay_bg[2] >= 210,
        "outside IME popup must show PanelLayer::Overlay cyan, got {px_overlay_bg:?}"
    );

    let isolated_rgba = render_and_readback_frame(
        (host, state, panel_host),
        (&target_tex, &target_view, dims),
        StageBRenderOptions {
            only_window: Some(win_id),
            ..opts
        },
    );
    let px_isolated = SampleFrame::new(&isolated_rgba, out_w).at(sample_pos);
    assert!(
        !(px_isolated[0] >= 240 && px_isolated[1] <= 15 && px_isolated[2] >= 240),
        "single-window isolated capture must NOT leak IME popup pixels, got {px_isolated:?}"
    );

    state.dispatch(Action::LockSession);
    assert!(state.core.is_locked());
    let locked_rgba = render_and_readback_frame(
        (host, state, panel_host),
        (&target_tex, &target_view, dims),
        opts,
    );
    assert_eq!(
        SampleFrame::new(&locked_rgba, out_w).at(sample_pos),
        [0, 0, 0, 255],
        "locked frame must censor IME popup completely to opaque black"
    );
}

#[test]
fn ime_popup_composites_above_overlay_panel_blocks_scanout_and_is_censored_while_locked() {
    let _gpu = scene_gpu_guard();
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let (out_w, out_h) = (160_u32, 120_u32);
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ime-layer85-pixel-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    state.headless_mode = true;

    let app = setup_focused_app_for_ime(&mut display, &mut state, (out_w, out_h));
    let _ime = mount_magenta_ime_popup(&mut display, &mut state);

    let visible_popups = state.ime.visible_popups();
    assert_eq!(visible_popups.len(), 1);
    assert_eq!(
        (visible_popups[0].origin.x, visible_popups[0].origin.y),
        app.expected_origin,
        "IME popup must anchor at cursor-relative origin"
    );
    assert_eq!(
        host.evaluate_output_scanout(&state, &unscaled_scanout_caps((out_w, out_h))),
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ShellPanel
            )
        },
        "active IME popup must push OverlayBlocker and drop out of Direct Scanout"
    );

    let (shell_conn, shell_queue, shell_client) = connect_mock_shell(&mut display, &mut state);
    let shell_qh = shell_queue.handle();
    let _overlay_panel = mount_mock_shell_panel(
        (&mut display, &mut state),
        (&shell_conn, &shell_qh, &shell_client),
        MockPanelSpec {
            panel_key: "cyan-overlay-cover",
            layer: PanelLayer::Overlay,
            role: PanelRole::Panel,
            geom: (0, 0, out_w, out_h),
            bg: Color {
                r: 0.0,
                g: 0.85,
                b: 0.90,
                a: 1.0,
            },
            label: "",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            },
        },
    );

    verify_ime_pixels_across_modes(
        (&mut host, &mut state, &mut panel_host),
        (out_w, out_h),
        app.win_id,
        app.expected_origin,
    );
}

struct SyntheticXcursorFrame {
    nominal: u32,
    w: u32,
    h: u32,
    xhot: u32,
    yhot: u32,
    bgra: [u8; 4],
}

fn build_synthetic_xcursor(frames: &[SyntheticXcursorFrame]) -> Vec<u8> {
    const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;
    let ntoc = u32::try_from(frames.len()).expect("ntoc");
    let mut out = Vec::new();
    out.extend_from_slice(b"Xcur");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
    out.extend_from_slice(&ntoc.to_le_bytes());
    let toc_start = out.len();
    out.resize(toc_start + frames.len() * 12, 0);
    for (i, frame) in frames.iter().enumerate() {
        let pos = u32::try_from(out.len()).expect("pos");
        let off = toc_start + i * 12;
        out[off..off + 4].copy_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out[off + 4..off + 8].copy_from_slice(&frame.nominal.to_le_bytes());
        out[off + 8..off + 12].copy_from_slice(&pos.to_le_bytes());
        out.extend_from_slice(&36_u32.to_le_bytes());
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&frame.nominal.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&frame.w.to_le_bytes());
        out.extend_from_slice(&frame.h.to_le_bytes());
        out.extend_from_slice(&frame.xhot.to_le_bytes());
        out.extend_from_slice(&frame.yhot.to_le_bytes());
        out.extend_from_slice(&50_u32.to_le_bytes());
        for _ in 0..(frame.w * frame.h) {
            out.extend_from_slice(&frame.bgra);
        }
    }
    out
}

fn write_synthetic_cursor_themes(root: &Path) {
    let red_dir = root.join("theme_red").join("cursors");
    let blue_dir = root.join("theme_blue").join("cursors");
    std::fs::create_dir_all(&red_dir).expect("mkdir theme_red");
    std::fs::create_dir_all(&blue_dir).expect("mkdir theme_blue");
    std::fs::write(
        red_dir.join("default"),
        build_synthetic_xcursor(&[
            SyntheticXcursorFrame {
                nominal: 24,
                w: 24,
                h: 24,
                xhot: 4,
                yhot: 4,
                bgra: [0, 0, 255, 255],
            },
            SyntheticXcursorFrame {
                nominal: 48,
                w: 48,
                h: 48,
                xhot: 8,
                yhot: 8,
                bgra: [0, 255, 0, 255],
            },
        ]),
    )
    .expect("write theme_red");
    std::fs::write(
        blue_dir.join("default"),
        build_synthetic_xcursor(&[
            SyntheticXcursorFrame {
                nominal: 24,
                w: 24,
                h: 24,
                xhot: 4,
                yhot: 4,
                bgra: [255, 0, 0, 255],
            },
            SyntheticXcursorFrame {
                nominal: 48,
                w: 48,
                h: 48,
                xhot: 8,
                yhot: 8,
                bgra: [0, 255, 255, 255],
            },
        ]),
    )
    .expect("write theme_blue");
}

fn render_cursor_output_rgba(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target: (&wgpu::Texture, &wgpu::TextureView),
    spec: OutputRenderTargetSpec,
) -> Vec<u8> {
    let (host, state, panel_host) = hosts;
    let (tex, view) = target;
    let _ = host
        .render_output_frame_into_view(
            state,
            panel_host,
            view,
            Some(tex),
            wgpu::TextureFormat::Rgba8Unorm,
            spec,
            StageBRenderOptions::display(),
        )
        .expect("render cursor");
    readback_texture_rgba(
        panel_host.context(),
        tex,
        spec.physical_size.0,
        spec.physical_size.1,
    )
    .expect("readback cursor")
}

fn make_scaled_cursor_spec(phys: u32, scale: f32) -> OutputRenderTargetSpec {
    OutputRenderTargetSpec {
        output_id: OutputId::DEFAULT,
        logical_rect: Rect::new(0.0, 0.0, 96.0, 96.0),
        physical_size: (phys, phys),
        scale,
        transform: OutputTransform::Normal,
        mirror_source: None,
        color_matrix: None,
        target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
        hdr_swap_rb: false,
    }
}

fn setup_cursor_test_state(
    display: &Display<KylverState>,
    theme_dir: &Path,
    host: &mut StageBSceneHost,
) -> KylverState {
    let mut dark_tokens = SemanticTokens::dark_default();
    dark_tokens.surface.base = Rgba::from_rgb8(10, 10, 10);
    dark_tokens.wallpaper = None;
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-hidpi-cursor-pixel-test".to_owned(),
        Size::new(96, 96),
        true,
        None,
        None,
        None,
        ThemeStore::new(dark_tokens),
    )
    .expect("init state");
    state.headless_mode = true;
    let _ = state
        .update_input_override(|ov| {
            let cursor = ov.cursor.get_or_insert_with(Default::default);
            cursor.theme = Some("theme_red".to_owned());
            cursor.size = Some(24);
        })
        .expect("set theme_red");
    state.pointer_location = Point::from((32.0, 32.0));
    host.set_cursor_theme_cache_for_test(CursorThemeCache::new(
        "theme_red".to_owned(),
        24,
        vec![theme_dir.to_path_buf()],
    ));
    state
}

fn assert_cursor_bounds(frame: SampleFrame<'_>, samples: [(u32, u32); 3], center_rgb: [u8; 4]) {
    let bg = [10, 10, 10, 255];
    assert_eq!(
        (
            frame.at(samples[0]),
            frame.at(samples[1]),
            frame.at(samples[2]),
        ),
        (center_rgb, bg, bg)
    );
}

#[test]
fn hidpi_software_cursor_renders_at_logical_extents_and_updates_pixels_after_generation_bump() {
    let _gpu = scene_gpu_guard();
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let tmp = tempfile::tempdir().expect("tempdir");
    write_synthetic_cursor_themes(tmp.path());

    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = setup_cursor_test_state(&display, tmp.path(), &mut host);

    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    let (tex_1x, view_1x) = create_offscreen_target(panel_host.context(), 96, 96, usage);
    let (tex_2x, view_2x) = create_offscreen_target(panel_host.context(), 192, 192, usage);
    let (spec_1x, spec_2x) = (
        make_scaled_cursor_spec(96, 1.0),
        make_scaled_cursor_spec(192, 2.0),
    );

    let rgba_1x = render_cursor_output_rgba(
        (&mut host, &mut state, &mut panel_host),
        (&tex_1x, &view_1x),
        spec_1x,
    );
    assert_cursor_bounds(
        SampleFrame {
            rgba: &rgba_1x,
            width: 96,
        },
        [(40, 40), (26, 40), (54, 40)],
        [255, 0, 0, 255],
    );

    let rgba_2x = render_cursor_output_rgba(
        (&mut host, &mut state, &mut panel_host),
        (&tex_2x, &view_2x),
        spec_2x,
    );
    assert_cursor_bounds(
        SampleFrame {
            rgba: &rgba_2x,
            width: 192,
        },
        [(80, 80), (52, 80), (108, 80)],
        [0, 255, 0, 255],
    );

    let gen_before = state.cursor_generation();
    let _ = state
        .update_input_override(|ov| {
            ov.cursor.get_or_insert_with(Default::default).theme = Some("theme_blue".to_owned());
        })
        .expect("switch to theme_blue");
    assert!(state.cursor_generation() > gen_before);

    let rgba_2x_reloaded = render_cursor_output_rgba(
        (&mut host, &mut state, &mut panel_host),
        (&tex_2x, &view_2x),
        spec_2x,
    );
    let rgba_1x_reloaded = render_cursor_output_rgba(
        (&mut host, &mut state, &mut panel_host),
        (&tex_1x, &view_1x),
        spec_1x,
    );
    assert_eq!(
        (
            pixel_at(&rgba_2x_reloaded, 192, 80, 80),
            pixel_at(&rgba_1x_reloaded, 96, 40, 40),
        ),
        ([255, 255, 0, 255], [0, 0, 255, 255])
    );
}

#[test]
fn stage_b_visible_zero_opacity_shell_panel_blocks_direct_scanout() {
    let _gpu = scene_gpu_guard();
    let (out_w, out_h) = (640_u32, 360_u32);
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let mut host = StageBSceneHost::new(&ctx).expect("init StageBSceneHost");
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        "kylver-stage-b-zero-opacity-panel-scanout".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        false,
        Some(&layouts_dir),
        None,
        Some("kylver.master"),
        ThemeStore::load_from_paths(None, None),
    )
    .expect("init KylverState");

    let (shell_conn, shell_queue, shell_client) = connect_mock_shell(&mut display, &mut state);
    let shell_qh = shell_queue.handle();
    let _launcher = mount_mock_shell_panel(
        (&mut display, &mut state),
        (&shell_conn, &shell_qh, &shell_client),
        MockPanelSpec {
            panel_key: "launcher",
            layer: PanelLayer::Overlay,
            role: PanelRole::Launcher,
            geom: (0, 0, out_w, out_h),
            bg: Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            },
            label: "START",
            glass: PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 0,
            },
        },
    );

    assert_eq!(
        host.evaluate_output_scanout(&state, &unscaled_scanout_caps((out_w, out_h))),
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ShellPanel
            )
        },
        "visible ShellPanel with blur_px=0, opacity_u8=0 must still block Direct Scanout"
    );
}
