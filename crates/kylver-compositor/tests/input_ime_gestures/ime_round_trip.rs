// SPDX-License-Identifier: MIT

//! IME activation, popup placement, overlay compositing and hotkey priority.
use crate::harness::*;
use kylver_compositor::{
    backend::scene::{StageBRenderOptions, StageBSceneHost},
    ime::{IME_POPUP_CARET_GAP_PX, compute_ime_popup_position, has_ime_keyboard_grab},
    state::ClientState,
};
use kylver_core::{Rect, Size, WindowId};
use kylver_gpu::{
    DirectScanoutDecision, DirectScanoutFallbackReason, MemfdPanelHost, OutputScanoutCaps,
    OutputTransform, OverlayBlockerKind, TearingPolicy, VulkanHostContext, readback_texture_rgba,
};
use rune::Color;
use rustix::fs::{MemfdFlags, memfd_create};
use smithay::{
    backend::input::KeyState,
    input::keyboard::xkb,
    reexports::wayland_server::Client as ServerClient,
    utils::{Rectangle, Size as SmithaySize},
    wayland::security_context::SecurityContext,
};
use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
};

pub(super) const OUTPUT: (u32, u32) = (1280, 720);
const POPUP: (u32, u32) = (120, 48);

pub(super) fn check_popup_and_key_routing(mut server: Server) {
    // 1. Connect Trusted Shell Client to observe `Effect::ToggleLauncher` (`Super+Space`) and
    //    mount a fullscreen `PanelLayer::Overlay` panel for Layer 8.5 IME popup compositing.
    let (shell_server_client, mut shell) = Shell::connect_shell(&mut server);

    let _sandbox = check_sandbox(&mut server, &shell_server_client);
    let mut im_cli = connect_popup_ime(&mut server);
    let mut editor = TextApp::connect(&mut server, true);
    activate_ime(&mut server, &mut editor, &mut im_cli);
    let _popup_file = grab_and_map_popup(&mut server, &mut im_cli);
    let (content, origin) = check_position(&server, editor.id);
    check_edge_clamping(&mut server, &mut editor, &mut im_cli, content);
    // 6. Verify Layer 8.5 IME popup composites ABOVE `PanelLayer::Overlay` (and drops out of
    //    Direct Scanout) using the live Stage B Vulkan/`wgpu` (`llvmpipe`) scene compositor.
    let vk_ctx =
        VulkanHostContext::new_headless_fallback().expect("headless llvmpipe VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(vk_ctx);
    let mut scene_host =
        StageBSceneHost::new(panel_host.context()).expect("create StageBSceneHost");

    assert_composited(&server, &mut scene_host);
    let (out_w, out_h) = OUTPUT;
    let _overlay = shell.mount_overlay_panel(
        &mut server,
        OverlayPanelSpec {
            panel_key: "e2e-overlay-cover",
            geom: (0, 0, out_w, out_h),
            bg: Color {
                r: 0.0,
                g: 0.85,
                b: 0.90,
                a: 1.0,
            },
        },
    );

    let rgba = render_frame(&mut server, &mut scene_host, &mut panel_host);
    assert_popup_above_overlay(&rgba, origin);
    let app = &mut editor.app;
    check_grab(&mut server, app, &mut im_cli);
    send_composition(&mut server, app, &mut im_cli);
    check_hotkey(&mut server, &mut shell, &mut im_cli);
    synthesize_key(&mut server, app, &mut im_cli);
}

fn check_sandbox(server: &mut Server, shell_server_client: &ServerClient) -> App {
    // 2. Verify sandboxed `wp_security_context_v1` client sees `zwp_text_input_manager_v3`
    //    but is DENIED privileged `zwp_input_method_manager_v2` & `zwp_virtual_keyboard_manager_v1`.
    let sandbox_ctx = SecurityContext {
        sandbox_engine: Some("flatpak".to_owned()),
        app_id: Some("org.example.SandboxedApp".to_owned()),
        instance_id: Some("inst-01".to_owned()),
        creator_client_id: shell_server_client.id(),
    };
    let sbx = App::connect(server, ClientState::sandboxed(sandbox_ctx));
    let sbx_client = &sbx.events;

    assert!(
        sbx_client.globals.contains("zwp_text_input_manager_v3"),
        "sandboxed client must see zwp_text_input_manager_v3"
    );
    assert!(
        !sbx_client.globals.contains("zwp_input_method_manager_v2"),
        "sandboxed client must NOT see zwp_input_method_manager_v2"
    );
    assert!(
        !sbx_client
            .globals
            .contains("zwp_virtual_keyboard_manager_v1"),
        "sandboxed client must NOT see zwp_virtual_keyboard_manager_v1"
    );

    sbx
}

fn connect_popup_ime(server: &mut Server) -> UnixStream {
    // 3. Connect Mock-IME (privileged host client) binding `zwp_input_method_manager_v2` +
    //    `zwp_virtual_keyboard_manager_v1` + `wl_shm` + `wl_compositor`.
    let (mut im_cli, im_globals) = server.connect_ime();

    let seat_g = im_globals.get("wl_seat").expect("wl_seat");
    let comp_g = im_globals.get("wl_compositor").expect("wl_compositor");
    let shm_g = im_globals.get("wl_shm").expect("wl_shm");
    let im_mgr_g = im_globals
        .get("zwp_input_method_manager_v2")
        .expect("zwp_input_method_manager_v2");
    let vk_mgr_g = im_globals
        .get("zwp_virtual_keyboard_manager_v1")
        .expect("zwp_virtual_keyboard_manager_v1");

    // Object IDs for Mock-IME:
    // 2: wl_registry, 3: wl_seat, 4: wl_compositor, 5: wl_shm,
    // 6: zwp_input_method_manager_v2, 7: zwp_virtual_keyboard_manager_v1,
    // 8: zwp_input_method_v2, 9: zwp_virtual_keyboard_v1,
    // 10: popup wl_surface, 11: zwp_input_method_keyboard_grab_v2,
    // 12: zwp_input_popup_surface_v2, 13: wl_shm_pool, 14: wl_buffer
    let mut im_setup = Vec::new();
    im_setup.extend_from_slice(&seat_g.bind(7, 3));
    im_setup.extend_from_slice(&comp_g.bind(6, 4));
    im_setup.extend_from_slice(&shm_g.bind(1, 5));
    im_setup.extend_from_slice(&im_mgr_g.bind(1, 6));
    im_setup.extend_from_slice(&vk_mgr_g.bind(1, 7));
    im_setup.extend_from_slice(&wl_msg_u32s(6, 0, &[3, 8])); // get_input_method(seat=3, id=8)
    im_setup.extend_from_slice(&wl_msg_u32s(7, 0, &[3, 9])); // create_virtual_keyboard(seat=3, id=9)
    server.send(&mut im_cli, &im_setup);
    let _ = drain_raw_events(&mut im_cli);
    assert!(
        server.state.ime.has_input_method(),
        "Mock-IME must be registered as active input method"
    );

    im_cli
}

fn activate_ime(server: &mut Server, editor: &mut TextApp, im_cli: &mut UnixStream) {
    let app = &mut editor.app;
    let text_input = &editor.input;
    assert!(
        app.events
            .text_input_log
            .iter()
            .any(|ev| matches!(ev, TextInputLog::Enter)),
        "Client A must receive zwp_text_input_v3::enter when focused"
    );

    // Client A sends `enable()` + `set_cursor_rectangle(100, 200, 2, 18)` + `commit()`.
    let _ = drain_raw_events(im_cli);
    text_input.enable();
    text_input.set_cursor_rectangle(100, 200, 2, 18);
    text_input.commit();
    app.pump(server);

    // Mock-IME must receive `zwp_input_method_v2::activate` (opcode 0) + `done` (opcode 5).
    let im_activation_events = drain_raw_events(im_cli);
    for (opcode, name) in [(0, "activate"), (5, "done")] {
        assert!(
            im_activation_events
                .iter()
                .any(|(obj, op, _)| *obj == 8 && *op == opcode),
            "Mock-IME must receive zwp_input_method_v2::{name} (opcode {opcode}); got {im_activation_events:?}"
        );
    }
}

fn grab_and_map_popup(server: &mut Server, im_cli: &mut UnixStream) -> File {
    // 5. Mock-IME calls `grab_keyboard(11)` and creates `popup_surface(12)` on `wl_surface(10)`
    //    with a real `120x48` bright magenta `wl_shm` ARGB8888 buffer (BGRA = [255, 0, 255, 255]).
    let (pop_w, pop_h) = POPUP;
    let pop_stride = pop_w * 4;
    let pop_bytes = (pop_stride * pop_h) as usize;
    let pop_fd = memfd_create(c"kylver-e2e-ime-popup", MemfdFlags::CLOEXEC).expect("popup memfd");
    let mut pop_file = File::from(pop_fd);
    let mut magenta_pixels = Vec::with_capacity(pop_bytes);
    for _ in 0..(pop_w * pop_h) {
        magenta_pixels.extend_from_slice(&[255_u8, 0, 255, 255]);
    }
    pop_file
        .write_all(&magenta_pixels)
        .expect("write magenta popup shm");

    let mut grab_and_popup = Vec::new();
    grab_and_popup.extend_from_slice(&wl_msg_u32s(4, 0, &[10])); // create_surface(10)
    grab_and_popup.extend_from_slice(&wl_msg_u32s(8, 5, &[11])); // grab_keyboard(11)
    grab_and_popup.extend_from_slice(&wl_msg_u32s(8, 4, &[12, 10])); // get_input_popup_surface(12, 10)
    server.send(im_cli, &grab_and_popup);

    let create_pool = wl_msg_u32s(5, 0, &[13, pop_bytes as u32]); // wl_shm::create_pool(13, fd, size)
    server.send_with_fd(im_cli, &create_pool, pop_file.as_fd());
    let mut attach_popup = Vec::new();
    attach_popup.extend_from_slice(&wl_msg_u32s(13, 0, &[14, 0, pop_w, pop_h, pop_stride, 0]));
    attach_popup.extend_from_slice(&wl_msg_u32s(10, 1, &[14, 0, 0])); // attach
    attach_popup.extend_from_slice(&wl_msg_u32s(10, 2, &[0, 0, pop_w, pop_h])); // damage
    attach_popup.extend_from_slice(&wl_msg_u32s(10, 6, &[])); // commit
    server.send(im_cli, &attach_popup);
    let _ = drain_raw_events(im_cli);

    assert!(
        has_ime_keyboard_grab(&server.state),
        "Mock-IME grab_keyboard must install InputMethodKeyboardGrab"
    );

    pop_file
}

fn check_position(server: &Server, win_id: WindowId) -> (Rect, (i32, i32)) {
    let (out_w, out_h) = OUTPUT;
    let (pop_w, pop_h) = POPUP;
    // Verify IME popup position is anchored below caret `(100, 200, 2, 18)` and clamped inside output.
    let insets = kylver_compositor::ssd_input::window_content_insets(
        &server.state,
        win_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let win_pose = server
        .state
        .visual_pose(win_id)
        .expect("Client A visual pose");
    let content_rect = insets.content_rect(win_pose.rect);
    let expected_x = (content_rect.x.round() as i32) + 100;
    let expected_y = (content_rect.y.round() as i32) + 200 + 18 + IME_POPUP_CARET_GAP_PX;
    let expected_origin = compute_ime_popup_position(
        Rectangle::new(
            (content_rect.x.round() as i32, content_rect.y.round() as i32).into(),
            (
                content_rect.width.round() as i32,
                content_rect.height.round() as i32,
            )
                .into(),
        ),
        Rectangle::new((100, 200).into(), (2, 18).into()),
        SmithaySize::from((pop_w as i32, pop_h as i32)),
        SmithaySize::from((out_w as i32, out_h as i32)),
    );
    assert_eq!(
        (expected_origin.x, expected_origin.y),
        (expected_x, expected_y),
        "non-clamped IME popup origin must equal (content_x + caret_x, content_y + caret_y + caret_h + gap)"
    );
    let visible_popups = server.state.ime.visible_popups();
    assert_eq!(visible_popups.len(), 1, "one IME popup must be visible");
    assert_eq!(
        (visible_popups[0].origin.x, visible_popups[0].origin.y),
        (expected_x, expected_y),
        "IME popup must anchor directly below caret + {IME_POPUP_CARET_GAP_PX}px gap"
    );
    assert!(
        visible_popups[0].origin.x >= 0
            && visible_popups[0].origin.x + pop_w as i32 <= out_w as i32
            && visible_popups[0].origin.y >= 0
            && visible_popups[0].origin.y + pop_h as i32 <= out_h as i32,
        "IME popup must remain strictly clamped inside output bounds"
    );

    (content_rect, (expected_x, expected_y))
}

fn check_edge_clamping(
    server: &mut Server,
    editor: &mut TextApp,
    im_cli: &mut UnixStream,
    content_rect: Rect,
) {
    let app = &mut editor.app;
    let text_input = &editor.input;
    let (out_w, out_h) = OUTPUT;
    let (pop_w, pop_h) = POPUP;
    // Verify clamping near bottom edge flips the popup ABOVE the caret within output bounds.
    text_input.set_cursor_rectangle(1180, 660, 2, 18);
    text_input.commit();
    app.pump(server);
    let clamped_popups = server.state.ime.visible_popups();
    assert_eq!(clamped_popups.len(), 1);
    assert!(
        clamped_popups[0].origin.x + pop_w as i32 <= out_w as i32
            && clamped_popups[0].origin.y + pop_h as i32 <= out_h as i32
            && clamped_popups[0].origin.y < (content_rect.y.round() as i32) + 660,
        "near-edge IME popup must clamp X and flip above caret Y; got {:?}",
        clamped_popups[0].origin
    );
    // Restore caret `(100, 200, 2, 18)` for Layer 8.5 rendering check.
    text_input.set_cursor_rectangle(100, 200, 2, 18);
    text_input.commit();
    app.pump(server);
    let _ = drain_raw_events(im_cli);
}

fn assert_composited(server: &Server, scene_host: &mut StageBSceneHost) {
    let (out_w, out_h) = OUTPUT;
    // Active IME popup blocks Direct Scanout even before mounting any shell panel.
    let scanout_caps = OutputScanoutCaps {
        output_size: Size::new(out_w as i32, out_h as i32),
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
    };
    assert_eq!(
        scene_host.evaluate_output_scanout(&server.state, &scanout_caps),
        DirectScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::ShellPanel
            )
        },
        "active IME popup must push OverlayBlocker and drop out of Direct Scanout"
    );
}

fn render_frame(
    server: &mut Server,
    scene_host: &mut StageBSceneHost,
    panel_host: &mut MemfdPanelHost,
) -> Vec<u8> {
    let (out_w, out_h) = OUTPUT;
    let target_tex = panel_host
        .context()
        .device()
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("e2e-ime-layer85-target"),
            size: wgpu::Extent3d {
                width: out_w,
                height: out_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
    let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let mut opts = StageBRenderOptions::display();
    opts.include_cursor = false;
    scene_host
        .render_frame_into_view(
            &mut server.state,
            panel_host,
            &target_view,
            Some(&target_tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (out_w, out_h),
            opts,
        )
        .expect("render Stage B frame with Overlay panel + Layer 8.5 IME popup");

    readback_texture_rgba(panel_host.context(), &target_tex, out_w, out_h)
        .expect("readback Stage B IME frame")
}

fn assert_popup_above_overlay(rgba: &[u8], (expected_x, expected_y): (i32, i32)) {
    let out_w = OUTPUT.0;
    let px_at = |x: u32, y: u32| -> [u8; 4] {
        let idx = ((y * out_w + x) * 4) as usize;
        [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
    };
    let inside_x = (expected_x + 20) as u32;
    let inside_y = (expected_y + 12) as u32;
    let px_ime = px_at(inside_x, inside_y);
    assert!(
        px_ime[0] >= 240 && px_ime[1] <= 15 && px_ime[2] >= 240,
        "Layer 8.5 IME popup must composite ABOVE PanelLayer::Overlay at ({inside_x},{inside_y}); got {px_ime:?}"
    );
    let px_overlay = px_at(4, 4);
    assert!(
        px_overlay[0] <= 20 && px_overlay[1] >= 200 && px_overlay[2] >= 210,
        "outside IME popup must show PanelLayer::Overlay cyan; got {px_overlay:?}"
    );
}

fn check_grab(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // 7. Hardware key `'n'` reaches Mock-IME's keyboard grab (NOT Client A's `wl_keyboard`).
    app.events.keys.clear();
    let _ = drain_raw_events(im_cli);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_N), KeyState::Pressed, 1000);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_N), KeyState::Released, 1020);
    app.pump(server);

    let grab_events = drain_raw_events(im_cli);
    assert_grabbed_n(&grab_events);
    assert!(
        app.events.keys.is_empty(),
        "Client A must NOT receive hardware key 'n' while IME keyboard grab is active; got {:?}",
        app.events.keys
    );
}

fn assert_grabbed_n(grab_events: &[RawEvent]) {
    let grabbed_n_press = grabbed_key(grab_events, 11, EVDEV_KEY_N, KeyState::Pressed);
    let grabbed_n_release = grabbed_key(grab_events, 11, EVDEV_KEY_N, KeyState::Released);
    assert!(
        grabbed_n_press && grabbed_n_release,
        "hardware key 'n' must reach Mock-IME keyboard grab; got {grab_events:?}"
    );
}

fn send_composition(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // 8. Mock-IME sends `set_preedit_string("ん")` + `commit_string("日本")` + `commit(serial)`
    //    -> Client A receives exact preedit and commit strings on `zwp_text_input_v3`.
    app.events.text_input_log.clear();
    let mut ime_reply = Vec::new();
    let mut preedit_words = Vec::new();
    wl_encode_string(&mut preedit_words, "ん");
    preedit_words.push(0); // cursor_begin
    preedit_words.push(3); // cursor_end ("ん" is 3 UTF-8 bytes)
    ime_reply.extend_from_slice(&wl_msg_u32s(8, 1, &preedit_words)); // set_preedit_string
    let mut commit_words = Vec::new();
    wl_encode_string(&mut commit_words, "日本");
    ime_reply.extend_from_slice(&wl_msg_u32s(8, 0, &commit_words)); // commit_string
    ime_reply.extend_from_slice(&wl_msg_u32s(8, 3, &[0])); // commit(serial=0)
    server.send(im_cli, &ime_reply);
    app.pump(server);

    let preedit = TextInputLog::Preedit {
        text: Some("ん".to_owned()),
        cursor_begin: 0,
        cursor_end: 3,
    };
    let commit = TextInputLog::Commit(Some("日本".to_owned()));
    let log = &app.events.text_input_log;
    for (event, name) in [
        (preedit, "preedit_string(\"ん\")"),
        (commit, "commit_string(\"日本\")"),
    ] {
        assert!(
            log.contains(&event),
            "Client A must receive {name}; got {log:?}"
        );
    }
    assert!(
        log.iter().any(|ev| matches!(ev, TextInputLog::Done(_))),
        "Client A must receive zwp_text_input_v3::done; got {log:?}"
    );
}

fn check_hotkey(server: &mut Server, shell: &mut Shell, im_cli: &mut UnixStream) {
    // 9. Hardware `Super+Space` STILL fires `Effect::ToggleLauncher` despite active IME grab!
    shell.events.launcher_commands.clear();
    let _ = drain_raw_events(im_cli);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_LEFTMETA), KeyState::Pressed, 1100);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_SPACE), KeyState::Pressed, 1110);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_SPACE), KeyState::Released, 1120);
    server
        .state
        .handle_key_event(xkb_keycode(EVDEV_KEY_LEFTMETA), KeyState::Released, 1130);
    shell.pump(server);
    assert!(
        shell
            .events
            .launcher_commands
            .iter()
            .any(|(action, _)| action == "toggle"),
        "Super+Space must bypass active IME grab and trigger Effect::ToggleLauncher; got {:?}",
        shell.events.launcher_commands
    );
    let im_after_hotkey = drain_raw_events(im_cli);
    let space_leaked_to_ime = grabbed_key(&im_after_hotkey, 11, EVDEV_KEY_SPACE, KeyState::Pressed);
    assert!(
        !space_leaked_to_ime,
        "Super+Space press must be intercepted by compositor and NOT delivered to IME grab"
    );
}

fn synthesize_key(server: &mut Server, app: &mut App, im_cli: &mut UnixStream) {
    // 10. Mock-IME synthesizing a key (`KEY_A`) via `zwp_virtual_keyboard_v1` reaches Client A
    //     WITHOUT recursing back to Mock-IME's keyboard grab!
    app.events.keys.clear();
    let _ = drain_raw_events(im_cli);
    let xkb_ctx = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let vk_keymap = compile_keymap(&xkb_ctx, "us", "compile us XKB keymap for virtual keyboard");

    let _vk_file = VirtualKeymap::new(&vk_keymap).upload(server, im_cli, VirtualDevice::PopupIme);

    let mut vk_keys = Vec::new();
    vk_keys.extend_from_slice(&wl_msg_u32s(9, 1, &[1200, EVDEV_KEY_A, 1])); // key press
    vk_keys.extend_from_slice(&wl_msg_u32s(9, 1, &[1210, EVDEV_KEY_A, 0])); // key release
    server.send(im_cli, &vk_keys);
    app.pump(server);

    for (pressed, action) in [(true, "press"), (false, "release")] {
        assert!(
            app.events
                .keys
                .iter()
                .any(|k| k.key == EVDEV_KEY_A && k.pressed == pressed),
            "Client A must receive synthesized KEY_A {action} from zwp_virtual_keyboard_v1; got {:?}",
            app.events.keys
        );
    }
    let im_after_vk = drain_raw_events(im_cli);
    let vk_recursed = im_after_vk.iter().any(|(obj, op, payload)| {
        *obj == 11 && *op == 1 && payload.len() >= 12 && decode_u32(&payload[8..]) == EVDEV_KEY_A
    });
    assert!(
        !vk_recursed,
        "zwp_virtual_keyboard_v1 synthetic key must NEVER recurse back into Mock-IME keyboard grab"
    );
}
