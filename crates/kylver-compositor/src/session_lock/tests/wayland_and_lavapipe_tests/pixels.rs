// SPDX-License-Identifier: MIT

use super::*;
use crate::backend::scene::{StageBRenderOptions, StageBSceneHost};
use kylver_core::Size;
use kylver_gpu::wgpu;
use kylver_gpu::{
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888, DirectScanoutDecision, DirectScanoutFallbackReason,
    MemfdPanelHost, OutputScanoutCaps, OutputTransform, ScanoutFormatModifier, VulkanHostContext,
    readback_texture_rgba,
};
use kylver_protocol::{
    shm_ring::{RingLayout, ShmRingWriter},
    wayland::client::kylver_rune_surface_v1::KylverRuneSurfaceV1,
};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, col};
const OUTPUT: (u32, u32) = (256, 192);
fn create_offscreen_target(
    ctx: &VulkanHostContext,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("session-lock-test-target"),
        size: wgpu::Extent3d {
            width,
            height,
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
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

fn is_desktop_red([red, green, blue, _]: [u8; 4]) -> bool {
    red > 200 && green < 40 && blue < 40
}

fn is_opaque_black(pixels: &[u8]) -> bool {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|px| *px == [0, 0, 0, 255])
}

pub(super) struct Frames {
    scene: StageBSceneHost,
    panel_host: MemfdPanelHost,
    target_tex: wgpu::Texture,
    target_view: wgpu::TextureView,
}

impl Frames {
    pub(super) fn new(ctx: VulkanHostContext) -> Self {
        let (out_w, out_h) = OUTPUT;
        let panel_host = MemfdPanelHost::new_internal_texture(ctx);
        let scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
        let (target_tex, target_view) = create_offscreen_target(panel_host.context(), out_w, out_h);
        Self {
            scene,
            panel_host,
            target_tex,
            target_view,
        }
    }

    fn render(&mut self, state: &mut KylverState, render_msg: &str, read_msg: &str) -> Vec<u8> {
        let (out_w, out_h) = OUTPUT;
        let Self {
            scene,
            panel_host,
            target_tex,
            target_view,
        } = self;
        scene
            .render_frame_into_view(
                state,
                panel_host,
                target_view,
                Some(target_tex),
                wgpu::TextureFormat::Rgba8Unorm,
                (out_w, out_h),
                StageBRenderOptions {
                    include_cursor: false,
                    ..StageBRenderOptions::display()
                },
            )
            .expect(render_msg);
        readback_texture_rgba(panel_host.context(), target_tex, out_w, out_h).expect(read_msg)
    }

    pub(super) fn assert_scanout_fallback(&mut self, state: &KylverState) {
        let (out_w, out_h) = OUTPUT;
        // Direct scanout MUST fall back immediately with SessionLocked while locked.
        let scanout_caps = OutputScanoutCaps {
            output_size: Size::new(out_w as i32, out_h as i32),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: vec![ScanoutFormatModifier::new(
                DRM_FORMAT_XRGB8888,
                DRM_FORMAT_MOD_LINEAR,
            )],
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: kylver_gpu::TearingPolicy::Off,
            hdr_enabled: false,
            output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
            output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
            has_output_hdr_shader_override: false,
            disallow_overlays_for_capture_tap: false,
        };
        assert_eq!(
            self.scene.evaluate_output_scanout(state, &scanout_caps),
            DirectScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::SessionLocked,
            }
        );
    }

    pub(super) fn assert_frame(&mut self, state: &mut KylverState, expected: Frame) {
        let (render, readback) = expected.messages();
        let pixels = self.render(state, render, readback);
        expected.check(&pixels);
    }

    pub(super) fn rune_cycle(&mut self, server: &mut Server) {
        let mut rlocker = server.locker();
        let rlock_qh = rlocker.qh.clone();
        let rlock_mgr = rlocker.events.lock_manager.clone().expect("lock manager");
        let rlock_rune_mgr = rlocker
            .events
            .rune_manager
            .clone()
            .expect("kylver_rune_surface_manager_v1 global");
        let rlock_obj = rlock_mgr.lock(&rlock_qh, ());
        rlocker.pump(server);
        assert_eq!(rlocker.events.locked_events, 0);
        rlocker.present(server);
        assert_eq!(rlocker.events.locked_events, 1);
        let rlock_comp = rlocker.events.compositor.clone().expect("comp");
        let rlock_out = rlocker.events.output.clone().expect("output");
        let rlock_surf = rlock_comp.create_surface(&rlock_qh, ());
        let rlock_role = rlock_obj.get_lock_surface(&rlock_surf, &rlock_out, &rlock_qh, ());
        let rlock_rune = rlock_rune_mgr.attach_surface(&rlock_surf, &rlock_qh, ());
        rlocker.pump(server);
        let &(rcfg_serial, rcfg_w, rcfg_h) = rlocker
            .events
            .configures
            .last()
            .expect("rune lock configure");
        assert_eq!((rcfg_w, rcfg_h), OUTPUT);
        let _writer = blue_frame(&rlock_rune, rcfg_w, rcfg_h);
        rlock_role.ack_configure(rcfg_serial);
        rlock_surf.commit();
        rlocker.pump(server);
        assert!(
            server.state.is_session_lock_secure(),
            "kylver_rune_surface_v1 lock surface must mark session lock secure"
        );
        self.assert_frame(&mut server.state, Frame::Rune);
        // (e) Simulate locker crash without unlock_and_destroy -> LockedCrashed MUST censor
        //     immediately back to 100% opaque solid black (0% app pixels AND 0% stale locker pixels).
        drop(rlock_rune);
        drop(rlock_role);
        drop(rlock_obj);
        drop(rlock_surf);
        drop(rlocker.queue);
        drop(rlocker.conn);
        server
            .display
            .dispatch_clients(&mut server.state)
            .expect("dispatch rune locker crash");
        let _ = server.state.poll_session_lock();
        assert_eq!(
            server.state.core.session_lock_phase(),
            SessionLockPhase::LockedCrashed
        );
    }
}

fn blue_frame(rlock_rune: &KylverRuneSurfaceV1, rcfg_w: u32, rcfg_h: u32) -> ShmRingWriter {
    let ring_layout = RingLayout::new(256, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create("lock-rune-test", ring_layout).expect("ShmRingWriter");
    rlock_rune.attach_ring(writer.as_fd(), ring_layout.total_byte_size() as u32);

    let mut runtime = Runtime::new(
        (),
        |_m: &(), _cx: &mut Cx<()>| -> El {
            col().w_full().h_full().fill(Color {
                r: 0.02,
                g: 0.08,
                b: 0.92,
                a: 1.0,
            })
        },
        (rcfg_w as f32, rcfg_h as f32),
        Env::new(true, 1.0),
    );
    runtime.set_font_smoothing(FontSmoothing::Off);
    let _ = runtime.frame(0.0);
    let inst_bytes: &[u8] = bytemuck::cast_slice(runtime.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write rune lock instances");
    rlock_rune.commit_frame(0, 1, inst_count, 0, 0, 0, 0, rcfg_w, rcfg_h, 0, 255, 0);
    writer
}

pub(super) fn red_desktop(server: &mut Server, app: &mut Peer) -> (File, WlShmPool, WlBuffer) {
    let (out_w, out_h) = OUTPUT;
    let app_comp = app.events.compositor.clone().expect("app wl_compositor");
    let app_shm = app.events.shm.clone().expect("app wl_shm");
    let app_wm = app.events.wm_base.clone().expect("app xdg_wm_base");
    let app_surf = app.toplevel(server, &app_comp, &app_wm);
    let red = create_solid_shm_buffer(&app_shm, &app.qh, OUTPUT, [240, 20, 20, 255]);
    app_surf.attach(Some(&red.2), 0, 0);
    app_surf.damage_buffer(0, 0, out_w as i32, out_h as i32);
    app_surf.commit();
    app.pump(server);
    let state = &mut server.state;
    // Settle initial spawn spring/fade animation so the window reaches full opacity.
    for _ in 0..200 {
        state.last_tick = state
            .last_tick
            .checked_sub(std::time::Duration::from_millis(16))
            .unwrap_or(state.last_tick);
        if !state.tick_animations() {
            break;
        }
    }
    red
}

pub(super) fn lock_before_commit(server: &mut Server, locker: &mut Peer) -> ExtSessionLockV1 {
    let lock = locker.request_lock(server);
    assert_eq!(
        locker.events.locked_events, 0,
        "locker must NOT receive Locked before a locked frame is presented"
    );
    locker.present(server);
    assert_eq!(
        locker.events.locked_events, 1,
        "locker must receive Locked event"
    );
    assert_eq!(locker.events.finished_events, 0);
    assert_locked_without_frame(&server.state);
    lock
}

fn assert_locked_without_frame(state: &KylverState) {
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
    assert!(
        !state.is_session_lock_secure(),
        "lock must not be secure before lock surface commits"
    );
}

pub(super) fn green_lock(
    server: &mut Server,
    locker: &mut Peer,
    lock: &ExtSessionLockV1,
) -> ShmSurface {
    let configured = LockerGlobals::new(locker).configure(server, locker, lock);
    assert_eq!(configured.size, OUTPUT);
    let ConfiguredSurface {
        surface,
        role,
        serial,
        size,
        shm,
    } = configured;
    let (file, pool, buffer) = create_solid_shm_buffer(&shm, &locker.qh, size, [20, 225, 45, 255]);
    role.ack_configure(serial);
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, size.0 as i32, size.1 as i32);
    surface.commit();
    locker.pump(server);
    assert!(
        server.state.is_session_lock_secure(),
        "lock must become secure once wl_shm lock surface commits"
    );
    ShmSurface {
        role,
        surface,
        _file: file,
        _pool: pool,
        _buffer: buffer,
    }
}

pub(super) fn assert_focus_restored(state: &KylverState) {
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
    assert!(!state.is_session_lock_secure());
    assert!(
        matches!(
            state.keyboard.current_focus(),
            Some(FocusTarget::Wayland(_))
        ),
        "unlock_and_destroy must restore keyboard focus to underlying Wayland app"
    );
}

pub(super) enum Frame {
    Desktop,
    Blank,
    Shm,
    Restored,
    Rune,
    Crashed,
}
impl Frame {
    fn messages(&self) -> (&'static str, &'static str) {
        match self {
            Self::Desktop => ("render unlocked frame", "readback unlocked frame"),
            Self::Blank => ("render censored black frame", "readback censored frame"),
            Self::Shm => (
                "render wl_shm lock surface frame",
                "readback wl_shm lock frame",
            ),
            Self::Restored => (
                "render post-unlock desktop frame",
                "readback restored frame",
            ),
            Self::Rune => (
                "render kylver_rune_surface_v1 lock frame",
                "readback rune lock frame",
            ),
            Self::Crashed => ("render LockedCrashed frame", "readback LockedCrashed frame"),
        }
    }

    fn check(&self, pixels: &[u8]) {
        let (out_w, out_h) = OUTPUT;
        let center = || pixel_at(pixels, out_w, out_w / 2, out_h / 2);
        match self {
            Self::Desktop => {
                let center_unlocked = center();
                assert!(
                    is_desktop_red(center_unlocked),
                    "unlocked frame must show bright RED app window, got {center_unlocked:?}"
                );
            }
            Self::Blank => {
                assert!(
                    is_opaque_black(pixels),
                    "locked frame before commit must be 100% opaque solid black with 0% client pixels"
                );
            }
            Self::Shm => {
                let center_shm = center();
                assert!(
                    center_shm[1] > 200 && center_shm[0] < 40 && center_shm[2] < 60,
                    "wl_shm lock surface must render exclusively bright GREEN, got {center_shm:?}"
                );
            }
            Self::Restored => {
                let center_restored = center();
                assert!(
                    is_desktop_red(center_restored),
                    "post-unlock frame must restore bright RED desktop app, got {center_restored:?}"
                );
            }
            Self::Rune => {
                let center_rune = center();
                assert!(
                    center_rune[2] > 200 && center_rune[0] < 40,
                    "kylver_rune_surface_v1 lock surface must render exclusively bright BLUE, got {center_rune:?}"
                );
            }
            Self::Crashed => {
                assert!(
                    is_opaque_black(pixels),
                    "LockedCrashed frame must be 100% opaque solid black"
                );
            }
        }
    }
}
