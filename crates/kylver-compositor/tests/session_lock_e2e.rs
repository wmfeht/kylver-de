//! End-to-end automated integration & security test suite for `ext-session-lock-v1`, scene
//! censoring (`llvmpipe` pixel readback), exclusive input isolation, keybind/IPC/screencopy
//! lockdown, dead-man crash resilience, and built-in `LockerSupervisor` + `kylver-shell --locker`
//! supervision.

use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, LockerPollOutcome, LockerSupervisor, ShellOwnershipMode,
    backend::scene::{StageBRenderOptions, StageBSceneHost},
    ipc::IpcServer,
    shell_protocol::resolve_shell_binary,
    spawn_headless,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, KeyChord, KeyModifiers, SessionLockPhase, Size};
use kylver_gpu::{MemfdPanelHost, VulkanHostContext, readback_texture_rgba};
use kylver_protocol::{
    ipc::{
        CaptureAction, CaptureTarget, ControlRequest, ControlResponse, DpmsAction, LauncherAction,
        LockAction, send_request,
    },
    shm_ring::{RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_rune_surface_manager_v1::{self, KylverRuneSurfaceManagerV1},
        kylver_rune_surface_v1::{self, KylverRuneSurfaceV1},
        kylver_shell_manager_v1::{
            self, Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, col};
use rustix::process::{Pid, Signal, kill_process};
use smithay::{
    backend::input::{ButtonState, KeyState, Keycode},
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
            zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
        },
        wayland_server::{Display, ListeningSocket, Resource},
    },
    utils::{Logical, Point},
};
use tempfile::TempDir;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{
        Backend, ObjectData, ObjectId,
        protocol::{Argument, Message},
    },
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_compositor::{self, WlCompositor},
        wl_keyboard::{self, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
        wl_shm::{self, WlShm},
        wl_shm_pool::{self, WlShmPool},
        wl_surface::{self, WlSurface},
    },
};
use wayland_protocols::{
    ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::{self, ExtSessionLockManagerV1},
        ext_session_lock_surface_v1::{self, ExtSessionLockSurfaceV1},
        ext_session_lock_v1::{self, ExtSessionLockV1},
    },
    xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    },
};

static SHELL_BIN_PATH: OnceLock<PathBuf> = OnceLock::new();

fn resolve_or_build_shell_binary() -> PathBuf {
    SHELL_BIN_PATH
        .get_or_init(|| {
            let candidate = resolve_shell_binary(None);
            if candidate.is_file() {
                return candidate;
            }

            let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let mut cmd = Command::new(cargo);
            cmd.arg("build")
                .arg("--manifest-path")
                .arg(&manifest_path)
                .args(["-p", "kylver-shell"]);
            if !cfg!(debug_assertions) {
                cmd.arg("--release");
            }
            let status = cmd
                .status()
                .expect("failed to invoke cargo build -p kylver-shell");
            assert!(
                status.success(),
                "cargo build -p kylver-shell exited with {status}"
            );

            let built = resolve_shell_binary(None);
            assert!(
                built.is_file(),
                "expected built kylver-shell binary at {}",
                built.display()
            );
            built
        })
        .clone()
}

fn pump<D: 'static>(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    conn: &Connection,
    queue: &mut EventQueue<D>,
    data: &mut D,
) {
    for _ in 0..8 {
        let _ = conn.flush();
        display.dispatch_clients(state).expect("server dispatch");
        display.flush_clients().expect("server flush");
        let _ = queue.dispatch_pending(data);
        if let Some(guard) = conn.prepare_read() {
            let _ = guard.read();
        }
        let _ = queue.dispatch_pending(data);
    }
}

fn settle_animations(state: &mut KylverState) {
    for _ in 0..200 {
        state.last_tick = state
            .last_tick
            .checked_sub(Duration::from_millis(16))
            .unwrap_or(state.last_tick);
        if !state.tick_animations() {
            break;
        }
    }
}

fn create_solid_shm_buffer<D>(
    shm: &WlShm,
    qh: &QueueHandle<D>,
    width: u32,
    height: u32,
    rgba: [u8; 4],
) -> (File, WlShmPool, WlBuffer)
where
    D: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
{
    let stride = width * 4;
    let size = (stride * height) as usize;
    let mut file = tempfile::tempfile().expect("create shm tempfile");
    // wl_shm::Format::Argb8888 in little-endian memory is [B, G, R, A].
    let bgra = [rgba[2], rgba[1], rgba[0], rgba[3]];
    let mut bytes = Vec::with_capacity(size);
    for _ in 0..(width * height) {
        bytes.extend_from_slice(&bgra);
    }
    file.write_all(&bytes).expect("write shm pixels");
    file.flush().expect("flush shm file");

    let pool = shm.create_pool(file.as_fd(), i32::try_from(size).expect("shm size"), qh, ());
    let buffer = pool.create_buffer(
        0,
        i32::try_from(width).expect("width"),
        i32::try_from(height).expect("height"),
        i32::try_from(stride).expect("stride"),
        wl_shm::Format::Argb8888,
        qh,
        (),
    );
    (file, pool, buffer)
}

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let idx = ((y * width + x) * 4) as usize;
    [rgba[idx], rgba[idx + 1], rgba[idx + 2], rgba[idx + 3]]
}

fn assert_all_pixels_solid_black(rgba: &[u8], label: &str) {
    assert!(!rgba.is_empty(), "{label}: pixel buffer must not be empty");
    for (idx, px) in rgba.as_chunks::<4>().0.iter().enumerate() {
        assert!(
            px[0] == 0 && px[1] == 0 && px[2] == 0,
            "{label}: expected 100% solid black at pixel {idx}, got {px:?}"
        );
    }
}

fn render_and_readback(
    scene: &mut StageBSceneHost,
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    target_tex: &wgpu::Texture,
    target_view: &wgpu::TextureView,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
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
        .expect("render Stage B frame");
    readback_texture_rgba(panel_host.context(), target_tex, out_w, out_h)
        .expect("readback rendered RGBA pixels")
}

// ---------------------------------------------------------------------------
// Generic Wayland test clients (App, Shell Bar, Session Locker)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct AppClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    configured: bool,
    key_events: usize,
    pointer_events: usize,
}

impl Dispatch<WlRegistry, ()> for AppClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" => {
                    state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_seat" => {
                    let seat: WlSeat = registry.bind(name, version.min(7), qh, ());
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                    state.pointer = Some(seat.get_pointer(qh, ()));
                    state.seat = Some(seat);
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for AppClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSurface, ()> for AppClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlShm, ()> for AppClient {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlShmPool, ()> for AppClient {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wl_shm_pool::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlBuffer, ()> for AppClient {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<XdgWmBase, ()> for AppClient {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}
impl Dispatch<XdgSurface, ()> for AppClient {
    fn event(
        state: &mut Self,
        surf: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surf.ack_configure(serial);
            state.configured = true;
        }
    }
}
impl Dispatch<XdgToplevel, ()> for AppClient {
    fn event(
        _: &mut Self,
        _: &XdgToplevel,
        _: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSeat, ()> for AppClient {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlKeyboard, ()> for AppClient {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_keyboard::Event::Key { .. }) {
            state.key_events += 1;
        }
    }
}
impl Dispatch<WlPointer, ()> for AppClient {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(
            event,
            wl_pointer::Event::Motion { .. } | wl_pointer::Event::Button { .. }
        ) {
            state.pointer_events += 1;
        }
    }
}

#[derive(Default)]
struct ShellBarClient {
    compositor: Option<WlCompositor>,
    shell_manager: Option<KylverShellManagerV1>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    key_events: usize,
    pointer_events: usize,
}

impl Dispatch<WlRegistry, ()> for ShellBarClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "kylver_shell_manager_v1" => {
                    state.shell_manager = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_seat" => {
                    let seat: WlSeat = registry.bind(name, version.min(7), qh, ());
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                    state.pointer = Some(seat.get_pointer(qh, ()));
                    state.seat = Some(seat);
                }
                _ => {}
            }
        }
    }
}
impl Dispatch<WlCompositor, ()> for ShellBarClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSurface, ()> for ShellBarClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<KylverShellManagerV1, ()> for ShellBarClient {
    fn event(
        _: &mut Self,
        _: &KylverShellManagerV1,
        _: kylver_shell_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<KylverShellPanelV1, ()> for ShellBarClient {
    fn event(
        _: &mut Self,
        _: &KylverShellPanelV1,
        _: kylver_shell_panel_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSeat, ()> for ShellBarClient {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlKeyboard, ()> for ShellBarClient {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_keyboard::Event::Key { .. }) {
            state.key_events += 1;
        }
    }
}
impl Dispatch<WlPointer, ()> for ShellBarClient {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(
            event,
            wl_pointer::Event::Motion { .. } | wl_pointer::Event::Button { .. }
        ) {
            state.pointer_events += 1;
        }
    }
}

#[derive(Default)]
struct LockerClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    output: Option<WlOutput>,
    seat: Option<WlSeat>,
    keyboard: Option<WlKeyboard>,
    pointer: Option<WlPointer>,
    lock_manager: Option<ExtSessionLockManagerV1>,
    rune_manager: Option<KylverRuneSurfaceManagerV1>,
    locked: bool,
    finished: bool,
    last_configure: Option<(u32, u32, u32)>,
    frame_dones: Vec<(u32, u32)>,
    key_events: usize,
    pointer_events: usize,
}

impl Dispatch<WlRegistry, ()> for LockerClient {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_output" if state.output.is_none() => {
                    state.output = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_seat" => {
                    let seat: WlSeat = registry.bind(name, version.min(7), qh, ());
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                    state.pointer = Some(seat.get_pointer(qh, ()));
                    state.seat = Some(seat);
                }
                "ext_session_lock_manager_v1" => {
                    state.lock_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "kylver_rune_surface_manager_v1" => {
                    state.rune_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}
impl Dispatch<WlCompositor, ()> for LockerClient {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wl_compositor::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSurface, ()> for LockerClient {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlShm, ()> for LockerClient {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wl_shm::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlShmPool, ()> for LockerClient {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wl_shm_pool::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlBuffer, ()> for LockerClient {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wl_buffer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlOutput, ()> for LockerClient {
    fn event(
        _: &mut Self,
        _: &WlOutput,
        _: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSeat, ()> for LockerClient {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlKeyboard, ()> for LockerClient {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_keyboard::Event::Key { .. }) {
            state.key_events += 1;
        }
    }
}
impl Dispatch<WlPointer, ()> for LockerClient {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(
            event,
            wl_pointer::Event::Motion { .. } | wl_pointer::Event::Button { .. }
        ) {
            state.pointer_events += 1;
        }
    }
}
impl Dispatch<ExtSessionLockManagerV1, ()> for LockerClient {
    fn event(
        _: &mut Self,
        _: &ExtSessionLockManagerV1,
        _: ext_session_lock_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ExtSessionLockV1, ()> for LockerClient {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_session_lock_v1::Event::Locked => state.locked = true,
            ext_session_lock_v1::Event::Finished => state.finished = true,
            _ => {}
        }
    }
}
impl Dispatch<ExtSessionLockSurfaceV1, ()> for LockerClient {
    fn event(
        state: &mut Self,
        surf: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            surf.ack_configure(serial);
            state.last_configure = Some((serial, width, height));
        }
    }
}
impl Dispatch<KylverRuneSurfaceManagerV1, ()> for LockerClient {
    fn event(
        _: &mut Self,
        _: &KylverRuneSurfaceManagerV1,
        _: kylver_rune_surface_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<KylverRuneSurfaceV1, ()> for LockerClient {
    fn event(
        state: &mut Self,
        _: &KylverRuneSurfaceV1,
        event: kylver_rune_surface_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let kylver_rune_surface_v1::Event::FrameDone {
            slot_idx,
            frame_seq,
        } = event
        {
            state.frame_dones.push((slot_idx, frame_seq));
        }
    }
}

fn solid_rune_view(color: &Color, _: &mut Cx<Color>) -> El {
    col().w_full().h_full().fill(*color)
}

fn commit_rune_lock_frame(
    rune_surface: &KylverRuneSurfaceV1,
    wl_surface: &WlSurface,
    width: u32,
    height: u32,
    fill: Color,
) -> ShmRingWriter {
    let mut rt = Runtime::new(
        fill,
        solid_rune_view,
        (width as f32, height as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);

    let layout = RingLayout::new(512, rune::text::ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create("lock-surface-e2e", layout).expect("create ShmRingWriter");
    let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write lock surface instances");
    let atlas_h = u32::try_from(rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize))
        .expect("atlas height")
        .min(256);

    rune_surface.attach_ring(writer.as_fd(), writer.byte_size_u32());
    rune_surface.commit_frame(
        0,
        1,
        inst_count,
        0,
        0,
        rune::text::ATLAS_SIZE,
        atlas_h,
        width,
        height,
        0,
        255,
        0,
    );
    wl_surface.commit();
    writer
}

// ---------------------------------------------------------------------------
// Test 1: Full lock lifecycle with real llvmpipe pixel readback
// ---------------------------------------------------------------------------

#[test]
fn full_lock_lifecycle_llvmpipe_pixel_readback() {
    let ctx =
        VulkanHostContext::new_headless_fallback().expect("headless llvmpipe VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let out_w = 320_u32;
    let out_h = 200_u32;
    let target_tex = panel_host
        .context()
        .device()
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("lock-e2e-target"),
            size: wgpu::Extent3d {
                width: out_w,
                height: out_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
    let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-lock-lifecycle-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // 1. Visible red background client window.
    let (srv_app, cli_app) = UnixStream::pair().expect("app socket pair");
    display
        .handle()
        .insert_client(srv_app, Arc::new(ClientState::default()))
        .expect("insert app client");
    let app_conn = Connection::from_socket(cli_app).expect("app conn");
    let mut app_queue = app_conn.new_event_queue::<AppClient>();
    let app_qh = app_queue.handle();
    let _app_reg = app_conn.display().get_registry(&app_qh, ());
    let mut app = AppClient::default();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );

    let app_surf = app
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&app_qh, ());
    let app_xdg =
        app.wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&app_surf, &app_qh, ());
    let _app_top = app_xdg.get_toplevel(&app_qh, ());
    app_surf.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );
    assert!(app.configured);

    let (_app_file, _app_pool, app_buf) = create_solid_shm_buffer(
        app.shm.as_ref().expect("wl_shm"),
        &app_qh,
        out_w,
        out_h,
        [240, 20, 20, 255],
    );
    app_surf.attach(Some(&app_buf), 0, 0);
    app_surf.damage_buffer(0, 0, out_w as i32, out_h as i32);
    app_surf.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );
    settle_animations(&mut state);

    let unlocked_px = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    let center_unlocked = pixel_at(&unlocked_px, out_w, out_w / 2, out_h / 2);
    assert!(
        center_unlocked[0] > 200 && center_unlocked[1] < 40 && center_unlocked[2] < 40,
        "unlocked frame must show red client window, got {center_unlocked:?}"
    );

    // 2. Lock via ext_session_lock_manager_v1 -> 100% solid black BEFORE lock surface commit.
    let (srv_lock, cli_lock) = UnixStream::pair().expect("lock socket pair");
    display
        .handle()
        .insert_client(srv_lock, Arc::new(ClientState::default()))
        .expect("insert lock client");
    let lock_conn = Connection::from_socket(cli_lock).expect("lock conn");
    let mut lock_queue = lock_conn.new_event_queue::<LockerClient>();
    let lock_qh = lock_queue.handle();
    let _lock_reg = lock_conn.display().get_registry(&lock_qh, ());
    let mut locker = LockerClient::default();
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );

    let lock = locker
        .lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .lock(&lock_qh, ());
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert!(
        !locker.locked,
        "locker must NOT receive ext_session_lock_v1::locked before locked frame presents"
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
    assert!(
        !state.is_session_lock_secure(),
        "lock must NOT be secure before lock surface commits"
    );

    let pre_commit_px = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    assert_all_pixels_solid_black(&pre_commit_px, "locked before surface commit");

    assert!(state.mark_all_outputs_locked_frame_presented());
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert!(
        locker.locked,
        "locker must receive ext_session_lock_v1::locked after locked frame presents"
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
    assert!(
        !state.is_session_lock_secure(),
        "lock must NOT be secure before lock surface commits"
    );

    // 3. Commit a bright cyan kylver_rune_surface_v1 lock surface -> lock surface visible,
    //    background red client 0% visible.
    let lock_wl_surf = locker
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&lock_qh, ());
    let lock_rune_surf = locker
        .rune_manager
        .as_ref()
        .expect("kylver_rune_surface_manager_v1")
        .attach_surface(&lock_wl_surf, &lock_qh, ());
    let _lock_surface = lock.get_lock_surface(
        &lock_wl_surf,
        locker.output.as_ref().expect("wl_output"),
        &lock_qh,
        (),
    );
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    let (_, cfg_w, cfg_h) = locker
        .last_configure
        .expect("lock surface must receive initial configure");
    assert_eq!((cfg_w, cfg_h), (out_w, out_h));

    let _ring_writer = commit_rune_lock_frame(
        &lock_rune_surf,
        &lock_wl_surf,
        cfg_w,
        cfg_h,
        Color {
            r: 0.01,
            g: 0.78,
            b: 0.86,
            a: 1.0,
        },
    );
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert!(
        state.is_session_lock_secure(),
        "lock must be secure once kylver_rune_surface_v1 lock surface commits"
    );

    let locked_px = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    let center_locked = pixel_at(&locked_px, out_w, out_w / 2, out_h / 2);
    assert!(
        center_locked[0] < 60 && center_locked[1] > 160 && center_locked[2] > 180,
        "locked frame must display cyan Rune lock surface, got {center_locked:?}"
    );
    // Background red pixels (R > 180 && G < 50 && B < 50) must be 0% visible anywhere.
    let leaked_red = locked_px
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] > 180 && px[1] < 50 && px[2] < 50)
        .count();
    assert_eq!(
        leaked_red, 0,
        "background red window must be 0% visible while locked"
    );

    // 4. unlock_and_destroy -> red client pixels return.
    lock.unlock_and_destroy();
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
    assert!(!state.is_session_lock_secure());

    let post_unlock_px = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    let center_post = pixel_at(&post_unlock_px, out_w, out_w / 2, out_h / 2);
    assert!(
        center_post[0] > 200 && center_post[1] < 40 && center_post[2] < 40,
        "unlocked frame must restore red client window, got {center_post:?}"
    );
}

// ---------------------------------------------------------------------------
// Test 2: Exclusive input isolation (keyboard + pointer while locked)
// ---------------------------------------------------------------------------

#[test]
fn exclusive_input_isolation_while_locked() {
    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-lock-input-isolation-e2e".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // 1. Background app client.
    let (srv_app, cli_app) = UnixStream::pair().expect("app pair");
    display
        .handle()
        .insert_client(srv_app, Arc::new(ClientState::default()))
        .expect("insert app");
    let app_conn = Connection::from_socket(cli_app).expect("app conn");
    let mut app_queue = app_conn.new_event_queue::<AppClient>();
    let app_qh = app_queue.handle();
    let _app_reg = app_conn.display().get_registry(&app_qh, ());
    let mut app = AppClient::default();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );

    let app_surf = app
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&app_qh, ());
    let app_xdg =
        app.wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&app_surf, &app_qh, ());
    let _app_top = app_xdg.get_toplevel(&app_qh, ());
    app_surf.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );
    let (_af, _ap, app_buf) = create_solid_shm_buffer(
        app.shm.as_ref().expect("wl_shm"),
        &app_qh,
        800,
        600,
        [80, 120, 200, 255],
    );
    app_surf.attach(Some(&app_buf), 0, 0);
    app_surf.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );

    // 2. Trusted kylver-shell bar client mounted at top of output.
    let (srv_shell, cli_shell) = UnixStream::pair().expect("shell pair");
    display
        .handle()
        .insert_client(srv_shell, Arc::new(ClientState::trusted_shell()))
        .expect("insert trusted shell");
    let shell_conn = Connection::from_socket(cli_shell).expect("shell conn");
    let mut shell_queue = shell_conn.new_event_queue::<ShellBarClient>();
    let shell_qh = shell_queue.handle();
    let _shell_reg = shell_conn.display().get_registry(&shell_qh, ());
    let mut shell = ShellBarClient::default();
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell,
    );

    let bar_surf = shell
        .compositor
        .as_ref()
        .expect("shell wl_compositor")
        .create_surface(&shell_qh, ());
    let bar_panel = shell
        .shell_manager
        .as_ref()
        .expect("kylver_shell_manager_v1")
        .create_panel(
            &bar_surf,
            None,
            PanelRole::Bar,
            PanelLayer::Bar,
            "bar:kylver-0".to_owned(),
            &shell_qh,
            (),
        );
    bar_panel.set_geometry(0, 0, 1280, 32);
    bar_panel.set_exclusive_zone(Edge::Top, 32);
    bar_panel.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
    bar_panel.set_visible(1);
    bar_surf.commit();
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell,
    );

    // 3. Lock client locks session and commits lock surface.
    let (srv_lock, cli_lock) = UnixStream::pair().expect("lock pair");
    display
        .handle()
        .insert_client(srv_lock, Arc::new(ClientState::default()))
        .expect("insert lock");
    let lock_conn = Connection::from_socket(cli_lock).expect("lock conn");
    let mut lock_queue = lock_conn.new_event_queue::<LockerClient>();
    let lock_qh = lock_queue.handle();
    let _lock_reg = lock_conn.display().get_registry(&lock_qh, ());
    let mut locker = LockerClient::default();
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );

    let lock = locker
        .lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .lock(&lock_qh, ());
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert!(!locker.locked);
    assert!(state.mark_all_outputs_locked_frame_presented());
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert!(locker.locked);
    let lock_surf = locker
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&lock_qh, ());
    let _lock_role = lock.get_lock_surface(
        &lock_surf,
        locker.output.as_ref().expect("wl_output"),
        &lock_qh,
        (),
    );
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    let (_, w, h) = locker.last_configure.expect("lock configure");
    let (_lf, _lp, lock_buf) = create_solid_shm_buffer(
        locker.shm.as_ref().expect("wl_shm"),
        &lock_qh,
        w,
        h,
        [20, 30, 50, 255],
    );
    lock_surf.attach(Some(&lock_buf), 0, 0);
    lock_surf.commit();
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert!(state.is_session_lock_secure());

    // Drain any pre-lock / focus-leave events, then reset counters.
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell,
    );
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    app.key_events = 0;
    app.pointer_events = 0;
    shell.key_events = 0;
    shell.pointer_events = 0;
    locker.key_events = 0;
    locker.pointer_events = 0;

    // 4. Inject keyboard press/release and pointer motion/clicks (both over bar y=10 and window y=300).
    state.handle_key_event(Keycode::new(38), KeyState::Pressed, 100);
    state.handle_key_event(Keycode::new(38), KeyState::Released, 110);
    state.apply_pointer_motion(Point::<f64, Logical>::from((640.0, 10.0)), 120);
    state.apply_pointer_button(0x110, ButtonState::Pressed, 125);
    state.apply_pointer_button(0x110, ButtonState::Released, 130);
    state.apply_pointer_motion(Point::<f64, Logical>::from((640.0, 300.0)), 140);
    state.apply_pointer_button(0x110, ButtonState::Pressed, 145);
    state.apply_pointer_button(0x110, ButtonState::Released, 150);

    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );
    pump(
        &mut display,
        &mut state,
        &shell_conn,
        &mut shell_queue,
        &mut shell,
    );
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );

    assert_eq!(
        app.key_events, 0,
        "background Wayland client must receive ZERO key events while locked"
    );
    assert_eq!(
        app.pointer_events, 0,
        "background Wayland client must receive ZERO pointer events while locked"
    );
    assert_eq!(
        shell.key_events, 0,
        "kylver-shell bar must receive ZERO key events while locked"
    );
    assert_eq!(
        shell.pointer_events, 0,
        "kylver-shell bar must receive ZERO pointer events while locked"
    );
    assert!(
        locker.key_events >= 2,
        "lock surface must receive keyboard press & release while locked, got {}",
        locker.key_events
    );
    assert!(
        locker.pointer_events >= 4,
        "lock surface must receive pointer motion & clicks while locked, got {}",
        locker.pointer_events
    );
}

// ---------------------------------------------------------------------------
// Test 3: Keybind, IPC & zwlr_screencopy_manager_v1 lockdown while locked
// ---------------------------------------------------------------------------

struct ScreencopyFrameProbeData {
    failed: Arc<AtomicBool>,
    non_failed_events: Arc<AtomicUsize>,
}

impl ObjectData for ScreencopyFrameProbeData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: Message<ObjectId, std::os::fd::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        let iface = ZwlrScreencopyFrameV1::interface();
        let event_name = iface
            .events
            .get(usize::from(msg.opcode))
            .map(|desc| desc.name);
        if event_name == Some("failed") {
            self.failed.store(true, Ordering::Release);
        } else {
            self.non_failed_events.fetch_add(1, Ordering::AcqRel);
        }
        None
    }

    fn destroyed(&self, _object_id: ObjectId) {}
}

struct ScreencopyManagerProbeData;

impl ObjectData for ScreencopyManagerProbeData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        _msg: Message<ObjectId, std::os::fd::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _object_id: ObjectId) {}
}

#[derive(Default)]
struct ScreencopyRegistryProbe {
    output: Option<WlOutput>,
    screencopy_global: Option<(u32, u32)>,
}

impl Dispatch<WlRegistry, ()> for ScreencopyRegistryProbe {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_output" && state.output.is_none() {
                state.output = Some(registry.bind(name, version.min(4), qh, ()));
            } else if interface == "zwlr_screencopy_manager_v1" {
                state.screencopy_global = Some((name, version));
            }
        }
    }
}
impl Dispatch<WlOutput, ()> for ScreencopyRegistryProbe {
    fn event(
        _: &mut Self,
        _: &WlOutput,
        _: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[test]
fn keybind_ipc_and_screencopy_lockdown_while_locked() {
    let tmp = TempDir::new().expect("tempdir");
    let wayland_sock = tmp.path().join("kylver-lockdown-e2e.sock");
    let control_sock = tmp.path().join("kylver-lockdown-ctl.sock");
    let layouts_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");
    let workflows_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../workflows");

    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(wayland_sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        layouts_dir: Some(layouts_dir),
        workflows_dir: Some(workflows_dir),
        control_socket: Some(control_sock.clone()),
        user_theme_path: Some(tmp.path().join("theme.toml")),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    // 1. Connect an app client and open a window.
    let app_stream = UnixStream::connect(handle.socket_path()).expect("connect app");
    let app_conn = Connection::from_socket(app_stream).expect("app conn");
    let mut app_queue = app_conn.new_event_queue::<AppClient>();
    let app_qh = app_queue.handle();
    let _app_reg = app_conn.display().get_registry(&app_qh, ());
    let mut app = AppClient::default();
    app_queue.roundtrip(&mut app).expect("app registry");

    let app_surf = app
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&app_qh, ());
    let app_xdg =
        app.wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&app_surf, &app_qh, ());
    let _app_top = app_xdg.get_toplevel(&app_qh, ());
    app_surf.commit();
    app_queue.roundtrip(&mut app).expect("app configure");
    let (_f, _p, app_buf) = create_solid_shm_buffer(
        app.shm.as_ref().expect("wl_shm"),
        &app_qh,
        640,
        480,
        [40, 80, 120, 255],
    );
    app_surf.attach(Some(&app_buf), 0, 0);
    app_surf.commit();
    app_queue.roundtrip(&mut app).expect("app commit");

    let before_snap = handle.compositor_snapshot().expect("snapshot before lock");
    assert_eq!(before_snap.windows.len(), 1, "app window must be open");

    // 2. Lock session via ext_session_lock_manager_v1.
    let lock_stream = UnixStream::connect(handle.socket_path()).expect("connect lock");
    let lock_conn = Connection::from_socket(lock_stream).expect("lock conn");
    let mut lock_queue = lock_conn.new_event_queue::<LockerClient>();
    let lock_qh = lock_queue.handle();
    let _lock_reg = lock_conn.display().get_registry(&lock_qh, ());
    let mut locker = LockerClient::default();
    lock_queue.roundtrip(&mut locker).expect("lock registry");

    let lock = locker
        .lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .lock(&lock_qh, ());
    let lock_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < lock_deadline && !locker.locked {
        lock_queue.roundtrip(&mut locker).expect("lock ack");
        if !locker.locked {
            thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(
        locker.locked,
        "headless backend frame tick must present locked frame and emit locked()"
    );

    let lock_surf = locker
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&lock_qh, ());
    let _lock_role = lock.get_lock_surface(
        &lock_surf,
        locker.output.as_ref().expect("wl_output"),
        &lock_qh,
        (),
    );
    lock_queue
        .roundtrip(&mut locker)
        .expect("lock surface configure");
    let (_, w, h) = locker.last_configure.expect("lock configure");
    let (_lf, _lp, lock_buf) = create_solid_shm_buffer(
        locker.shm.as_ref().expect("wl_shm"),
        &lock_qh,
        w,
        h,
        [10, 15, 25, 255],
    );
    lock_surf.attach(Some(&lock_buf), 0, 0);
    lock_surf.commit();
    lock_queue.roundtrip(&mut locker).expect("lock commit");

    // 3. Keybinds Mod+Space and Mod+W must do nothing while locked.
    handle
        .send_key_chord(KeyChord::new(
            KeyModifiers {
                mod_key: true,
                shift: false,
                ctrl: false,
            },
            "space",
        ))
        .expect("send Mod+Space");
    handle
        .send_key_chord(KeyChord::new(
            KeyModifiers {
                mod_key: true,
                shift: false,
                ctrl: false,
            },
            "w",
        ))
        .expect("send Mod+W");
    thread::sleep(Duration::from_millis(40));

    let locked_snap = handle.compositor_snapshot().expect("snapshot while locked");
    assert!(locked_snap.locked, "compositor must remain locked");
    assert_eq!(
        locked_snap.windows.len(),
        1,
        "Mod+W must NOT close window while locked"
    );

    // 4. Restricted ControlRequest variants must return "session is locked".
    let blocked_requests = [
        ControlRequest::WindowList,
        ControlRequest::Launcher {
            action: LauncherAction::Toggle,
            route: None,
            item_id: None,
        },
        ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target: CaptureTarget::FullScreen,
                include_cursor: false,
                copy_to_clipboard: false,
                save_path: None,
            },
        },
    ];
    for req in &blocked_requests {
        let resp = send_request(&control_sock, req).expect("send blocked IPC request");
        match resp {
            ControlResponse::Err { message } => {
                assert!(
                    message.contains("session is locked"),
                    "expected `session is locked` for {req:?}, got `{message}`"
                );
            }
            ControlResponse::Ok { .. } => {
                panic!("expected Err(session is locked) for {req:?}, got {resp:?}");
            }
        }
    }

    // Allowlisted requests (Status, Lock::Status, Dpms::Status) remain operational while locked.
    let lock_status = send_request(
        &control_sock,
        &ControlRequest::Lock {
            action: LockAction::Status,
        },
    )
    .expect("Lock::Status IPC");
    assert!(
        lock_status.is_ok(),
        "Lock::Status must succeed while locked"
    );
    let dpms_status = send_request(
        &control_sock,
        &ControlRequest::Dpms {
            action: DpmsAction::Status,
            output: None,
        },
    )
    .expect("Dpms::Status IPC");
    assert!(
        dpms_status.is_ok(),
        "Dpms::Status must succeed while locked"
    );

    // 5. Real `zwlr_screencopy_manager_v1::capture_output` over Wayland wire protocol must receive
    //    `zwlr_screencopy_frame_v1::failed` and zero buffer/ready events.
    let sc_stream = UnixStream::connect(handle.socket_path()).expect("connect screencopy client");
    let sc_conn = Connection::from_socket(sc_stream).expect("screencopy conn");
    let mut sc_queue = sc_conn.new_event_queue::<ScreencopyRegistryProbe>();
    let sc_qh = sc_queue.handle();
    let registry = sc_conn.display().get_registry(&sc_qh, ());
    let mut sc_probe = ScreencopyRegistryProbe::default();
    sc_queue
        .roundtrip(&mut sc_probe)
        .expect("screencopy registry roundtrip");

    let (mgr_name, mgr_ver) = sc_probe
        .screencopy_global
        .expect("zwlr_screencopy_manager_v1 global must be advertised");
    let wl_output = sc_probe.output.clone().expect("wl_output bound");

    // Bind `zwlr_screencopy_manager_v1` via raw wl_registry.bind (opcode 0) on the backend.
    let backend = sc_conn.backend();
    let mgr_iface = ZwlrScreencopyManagerV1::interface();
    let frame_iface = ZwlrScreencopyFrameV1::interface();
    let mgr_id = backend
        .send_request(
            Message {
                sender_id: registry.id(),
                opcode: 0, // wl_registry::bind
                args: [
                    Argument::Uint(mgr_name),
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("zwlr_screencopy_manager_v1").expect("cstr"),
                    ))),
                    Argument::Uint(mgr_ver.min(3)),
                    Argument::NewId(ObjectId::null()),
                ]
                .into_iter()
                .collect(),
            },
            Some(Arc::new(ScreencopyManagerProbeData)),
            Some((mgr_iface, mgr_ver.min(3))),
        )
        .expect("bind zwlr_screencopy_manager_v1");

    let failed_flag = Arc::new(AtomicBool::new(false));
    let non_failed_count = Arc::new(AtomicUsize::new(0));
    let _frame_id = backend
        .send_request(
            Message {
                sender_id: mgr_id,
                opcode: 0, // zwlr_screencopy_manager_v1::capture_output
                args: [
                    Argument::NewId(ObjectId::null()),
                    Argument::Int(0), // overlay_cursor = 0
                    Argument::Object(wl_output.id()),
                ]
                .into_iter()
                .collect(),
            },
            Some(Arc::new(ScreencopyFrameProbeData {
                failed: Arc::clone(&failed_flag),
                non_failed_events: Arc::clone(&non_failed_count),
            })),
            Some((frame_iface, mgr_ver.min(3))),
        )
        .expect("send zwlr_screencopy_manager_v1::capture_output");

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !failed_flag.load(Ordering::Acquire) {
        let _ = sc_queue.roundtrip(&mut sc_probe);
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        failed_flag.load(Ordering::Acquire),
        "zwlr_screencopy_manager_v1::capture_output MUST receive `failed` while session is locked"
    );
    assert_eq!(
        non_failed_count.load(Ordering::Acquire),
        0,
        "locked screencopy frame must emit zero buffer/ready events"
    );

    lock.unlock_and_destroy();
    let _ = lock_queue.roundtrip(&mut locker);
}

// ---------------------------------------------------------------------------
// Test 4: Crash-resilience dead-man switch + replacement locker reacquire
// ---------------------------------------------------------------------------

#[test]
fn crash_resilience_dead_man_switch_and_reacquire() {
    let ctx =
        VulkanHostContext::new_headless_fallback().expect("headless llvmpipe VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let out_w = 256_u32;
    let out_h = 160_u32;
    let target_tex = panel_host
        .context()
        .device()
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("lock-crash-e2e-target"),
            size: wgpu::Extent3d {
                width: out_w,
                height: out_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
    let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-lock-crash-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    // 1. Background red window.
    let (srv_app, cli_app) = UnixStream::pair().expect("app pair");
    display
        .handle()
        .insert_client(srv_app, Arc::new(ClientState::default()))
        .expect("insert app");
    let app_conn = Connection::from_socket(cli_app).expect("app conn");
    let mut app_queue = app_conn.new_event_queue::<AppClient>();
    let app_qh = app_queue.handle();
    let _app_reg = app_conn.display().get_registry(&app_qh, ());
    let mut app = AppClient::default();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );
    let app_surf = app
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&app_qh, ());
    let app_xdg =
        app.wm_base
            .as_ref()
            .expect("xdg_wm_base")
            .get_xdg_surface(&app_surf, &app_qh, ());
    let _app_top = app_xdg.get_toplevel(&app_qh, ());
    app_surf.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );
    let (_af, _ap, app_buf) = create_solid_shm_buffer(
        app.shm.as_ref().expect("wl_shm"),
        &app_qh,
        out_w,
        out_h,
        [235, 25, 25, 255],
    );
    app_surf.attach(Some(&app_buf), 0, 0);
    app_surf.commit();
    pump(
        &mut display,
        &mut state,
        &app_conn,
        &mut app_queue,
        &mut app,
    );
    settle_animations(&mut state);

    // 2. Locker 1 acquires lock & commits green surface, then crashes abruptly (drop socket).
    {
        let (srv_l1, cli_l1) = UnixStream::pair().expect("locker 1 pair");
        display
            .handle()
            .insert_client(srv_l1, Arc::new(ClientState::default()))
            .expect("insert locker 1");
        let l1_conn = Connection::from_socket(cli_l1).expect("locker 1 conn");
        let mut l1_queue = l1_conn.new_event_queue::<LockerClient>();
        let l1_qh = l1_queue.handle();
        let _l1_reg = l1_conn.display().get_registry(&l1_qh, ());
        let mut l1 = LockerClient::default();
        pump(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);

        let lock1 = l1
            .lock_manager
            .as_ref()
            .expect("ext_session_lock_manager_v1")
            .lock(&l1_qh, ());
        pump(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
        assert!(!l1.locked);
        assert!(state.mark_all_outputs_locked_frame_presented());
        pump(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
        assert!(l1.locked);

        let surf1 = l1
            .compositor
            .as_ref()
            .expect("wl_compositor")
            .create_surface(&l1_qh, ());
        let _role1 =
            lock1.get_lock_surface(&surf1, l1.output.as_ref().expect("wl_output"), &l1_qh, ());
        pump(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
        let (_, w, h) = l1.last_configure.expect("configure 1");
        let (_f1, _p1, buf1) = create_solid_shm_buffer(
            l1.shm.as_ref().expect("wl_shm"),
            &l1_qh,
            w,
            h,
            [20, 220, 60, 255],
        );
        surf1.attach(Some(&buf1), 0, 0);
        surf1.commit();
        pump(&mut display, &mut state, &l1_conn, &mut l1_queue, &mut l1);
        assert!(state.is_session_lock_secure());

        let px1 = render_and_readback(
            &mut scene,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
            out_w,
            out_h,
        );
        let center1 = pixel_at(&px1, out_w, out_w / 2, out_h / 2);
        assert!(
            center1[1] > 180 && center1[0] < 60,
            "expected green lock surface, got {center1:?}"
        );
        // Drop l1_conn WITHOUT calling unlock_and_destroy!
    }

    // 3. Server detects disconnect -> LockedCrashed, 100% solid black, IPC remains blocked!
    for _ in 0..4 {
        display.dispatch_clients(&mut state).expect("dispatch EOF");
        display.flush_clients().expect("flush");
    }
    let _ = state.poll_session_lock();
    assert_eq!(
        state.core.session_lock_phase(),
        SessionLockPhase::LockedCrashed,
        "dead locker must transition to LockedCrashed, NEVER Unlocked"
    );
    assert!(!state.is_session_lock_secure());

    let crashed_px = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    assert_all_pixels_solid_black(&crashed_px, "after locker crash");

    let ipc_tmp = TempDir::new().expect("ipc tempdir");
    let ctl_path = ipc_tmp.path().join("kylver-ctl.sock");
    let mut ipc_server = IpcServer::bind(ctl_path.clone()).expect("bind IpcServer");
    let client_handle = thread::spawn(move || send_request(&ctl_path, &ControlRequest::WindowList));
    let ipc_deadline = Instant::now() + Duration::from_secs(3);
    while !client_handle.is_finished() && Instant::now() < ipc_deadline {
        let _ = ipc_server.poll(&mut state);
        thread::sleep(Duration::from_millis(5));
    }
    let ipc_resp = client_handle
        .join()
        .expect("ipc client thread")
        .expect("send WindowList over IPC");
    let ControlResponse::Err { message } = ipc_resp else {
        panic!("expected Err(session is locked) during LockedCrashed, got {ipc_resp:?}");
    };
    assert!(
        message.contains("session is locked"),
        "expected session is locked error during LockedCrashed, got `{message}`"
    );

    // 4. Replacement Locker 2 connects on a fresh socket, acquires locked, commits, and unlocks.
    let (srv_l2, cli_l2) = UnixStream::pair().expect("locker 2 pair");
    display
        .handle()
        .insert_client(srv_l2, Arc::new(ClientState::default()))
        .expect("insert locker 2");
    let l2_conn = Connection::from_socket(cli_l2).expect("locker 2 conn");
    let mut l2_queue = l2_conn.new_event_queue::<LockerClient>();
    let l2_qh = l2_queue.handle();
    let _l2_reg = l2_conn.display().get_registry(&l2_qh, ());
    let mut l2 = LockerClient::default();
    pump(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);

    let lock2 = l2
        .lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .lock(&l2_qh, ());
    pump(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
    assert!(!l2.locked);
    assert!(state.mark_all_outputs_locked_frame_presented());
    pump(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
    assert!(
        l2.locked && !l2.finished,
        "replacement locker must acquire ext_session_lock_v1::locked cleanly after crash"
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);

    let surf2 = l2
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&l2_qh, ());
    let _role2 = lock2.get_lock_surface(&surf2, l2.output.as_ref().expect("wl_output"), &l2_qh, ());
    pump(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
    let (_, w, h) = l2.last_configure.expect("configure 2");
    let (_f2, _p2, buf2) = create_solid_shm_buffer(
        l2.shm.as_ref().expect("wl_shm"),
        &l2_qh,
        w,
        h,
        [40, 120, 240, 255],
    );
    surf2.attach(Some(&buf2), 0, 0);
    surf2.commit();
    pump(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
    assert!(state.is_session_lock_secure());

    lock2.unlock_and_destroy();
    pump(&mut display, &mut state, &l2_conn, &mut l2_queue, &mut l2);
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

    let restored_px = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    let center_restored = pixel_at(&restored_px, out_w, out_w / 2, out_h / 2);
    assert!(
        center_restored[0] > 200 && center_restored[1] < 50 && center_restored[2] < 50,
        "red client window must return after replacement locker unlocks, got {center_restored:?}"
    );
}

// ---------------------------------------------------------------------------
// Test 5: Real two-process built-in LockerSupervisor + `kylver-shell --locker`
// ---------------------------------------------------------------------------

#[test]
fn built_in_locker_supervisor_spawns_kylver_shell_locker_and_respawns_on_crash() {
    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");
    let sock_name = format!("kylver-locker-e2e-{}", std::process::id());
    let sock_path = tmp.path().join(&sock_name);

    let listener =
        ListeningSocket::bind_absolute(sock_path).expect("bind Wayland listening socket");
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        sock_name.clone(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let extra_env = vec![(
        "XDG_RUNTIME_DIR".to_owned(),
        tmp.path().to_string_lossy().into_owned(),
    )];
    let mut supervisor =
        LockerSupervisor::with_defaults(Some(shell_bin)).with_extra_args(["--no-watchers"]);

    // 1. Trigger lock -> LockerSupervisor spawns real `kylver-shell --locker --no-watchers`.
    state.dispatch(Action::LockSession);
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);

    let t0 = Instant::now();
    let first_outcome = supervisor.poll(&mut state, &sock_name, &extra_env, t0);
    let LockerPollOutcome::Spawned {
        pid: first_pid,
        spawn_count: 1,
    } = first_outcome
    else {
        panic!("expected Spawned(spawn_count=1), got {first_outcome:?}");
    };

    let mut clients = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline && !state.is_session_lock_secure() {
        while let Some(stream) = listener.accept().expect("accept client") {
            let client = display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
                .expect("insert locker client");
            clients.push(client);
        }
        display.dispatch_clients(&mut state).expect("dispatch");
        let _ = state.poll_session_lock();
        if state.core.is_locked() {
            let _ = state.mark_all_outputs_locked_frame_presented();
        }
        state.ack_headless_shell_frames();
        let _ = supervisor.poll(&mut state, &sock_name, &extra_env, Instant::now());
        display.flush_clients().expect("flush");
        thread::sleep(Duration::from_millis(10));
    }

    assert!(
        state.is_session_lock_secure(),
        "real `kylver-shell --locker` must lock and commit Rune lock surface within timeout (phase={:?})",
        state.core.session_lock_phase()
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);
    assert!(
        state
            .rune_surfaces
            .surfaces()
            .any(|rec| rec.last_frame_seq.is_some_and(|seq| seq >= 1)),
        "kylver-shell --locker must commit a GPU-free kylver_rune_surface_v1 memfd frame"
    );

    // 2. Forcibly SIGKILL the running locker child -> dead-man switch enters LockedCrashed and
    //    LockerSupervisor reaps, applies 200 ms backoff, and respawns a replacement locker.
    let kill_pid =
        Pid::from_raw(i32::try_from(first_pid).expect("pid fits i32")).expect("valid positive pid");
    kill_process(kill_pid, Signal::KILL).expect("SIGKILL first locker");

    let mut saw_crashed_retry = false;
    let crash_deadline = Instant::now() + Duration::from_secs(5);
    let mut retry_scheduled_at = Instant::now();
    while Instant::now() < crash_deadline {
        display.dispatch_clients(&mut state).expect("dispatch EOF");
        let _ = state.poll_session_lock();
        let now = Instant::now();
        let outcome = supervisor.poll(&mut state, &sock_name, &extra_env, now);
        if let LockerPollOutcome::ScheduledRetry { attempt, backoff } = outcome {
            assert_eq!(attempt, 1);
            assert_eq!(backoff, Duration::from_millis(200));
            retry_scheduled_at = now;
            saw_crashed_retry = true;
        }
        if saw_crashed_retry
            && state.core.session_lock_phase() == SessionLockPhase::LockedCrashed
            && !state.is_session_lock_secure()
        {
            break;
        }
        display.flush_clients().expect("flush");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        saw_crashed_retry
            && state.core.session_lock_phase() == SessionLockPhase::LockedCrashed
            && !state.is_session_lock_secure(),
        "LockerSupervisor must detect killed locker, enter LockedCrashed, and schedule 200ms retry (phase={:?}, saw_retry={saw_crashed_retry})",
        state.core.session_lock_phase()
    );

    // 3. Advance monotonic time past the 200 ms backoff -> supervisor respawns fresh locker.
    let respawn_outcome = supervisor.poll(
        &mut state,
        &sock_name,
        &extra_env,
        retry_scheduled_at + Duration::from_millis(210),
    );
    let LockerPollOutcome::Spawned {
        pid: second_pid,
        spawn_count: 2,
    } = respawn_outcome
    else {
        panic!("expected replacement Spawned(spawn_count=2), got {respawn_outcome:?}");
    };
    assert_ne!(
        first_pid, second_pid,
        "replacement locker must be a fresh OS process"
    );

    let respawn_deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < respawn_deadline && !state.is_session_lock_secure() {
        while let Some(stream) = listener.accept().expect("accept replacement locker") {
            let client = display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
                .expect("insert replacement locker client");
            clients.push(client);
        }
        display.dispatch_clients(&mut state).expect("dispatch");
        let _ = state.poll_session_lock();
        if state.core.is_locked() {
            let _ = state.mark_all_outputs_locked_frame_presented();
        }
        state.ack_headless_shell_frames();
        let _ = supervisor.poll(&mut state, &sock_name, &extra_env, Instant::now());
        display.flush_clients().expect("flush");
        thread::sleep(Duration::from_millis(10));
    }

    assert!(
        state.is_session_lock_secure(),
        "respawned `kylver-shell --locker` must re-acquire lock and commit lock surface (phase={:?})",
        state.core.session_lock_phase()
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);

    // 4. Clean teardown stops and reaps the replacement locker child.
    supervisor.shutdown(Duration::from_secs(2));
    assert!(supervisor.child_pid().is_none());
}

// ---------------------------------------------------------------------------
// Test 6 & 7: Lock screen text rendering regression tests (Issue #56)
// ---------------------------------------------------------------------------

fn count_bright_pixels_in_rect(
    rgba: &[u8],
    width: u32,
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    threshold: u8,
) -> usize {
    let mut lit = 0_usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let px = pixel_at(rgba, width, x, y);
            if px[3] > 200 && (px[0] >= threshold || px[1] >= threshold || px[2] >= threshold) {
                lit += 1;
            }
        }
    }
    lit
}

fn warm_recycled_renderer_with_text(panel_host: &mut MemfdPanelHost, label: &'static str) {
    use kylver_gpu::PanelId;
    use rune::{TextStyle, text};

    fn bar_view(label: &&'static str, _: &mut Cx<&'static str>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(Color {
                r: 0.05,
                g: 0.05,
                b: 0.08,
                a: 1.0,
            })
            .child(
                text(*label)
                    .font(TextStyle::new(24.0, 600.0))
                    .color(Color::WHITE),
            )
    }

    let mut bar_rt = Runtime::new(label, bar_view, (800.0, 48.0), Env::new(true, 1.0));
    bar_rt.set_font_smoothing(FontSmoothing::Off);
    let _ = bar_rt.frame(0.0);
    let layout =
        RingLayout::new(4096, rune::text::ATLAS_SIZE, rune::text::ATLAS_SIZE).expect("ring layout");
    let writer = ShmRingWriter::create("repro-bar", layout).expect("writer");
    let reader = kylver_protocol::shm_ring::ShmRingReader::from_fd(
        writer.try_clone_fd().expect("clone"),
        writer.byte_size(),
    )
    .expect("reader");
    let inst_count = writer
        .write_slot_instances(0, bytemuck::cast_slice(bar_rt.instances.as_slice()))
        .expect("write bar instances");
    let atlas_h = (bar_rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize)) as u32;
    let (y0, y1) = bar_rt.text.atlas.dirty.take().unwrap_or((0, atlas_h));
    let y1 = y1.min(atlas_h);
    writer
        .write_slot_atlas_rows(
            0,
            y0,
            y1,
            &bar_rt.text.atlas.data[(y0 as usize * rune::text::ATLAS_SIZE as usize)
                ..(y1 as usize * rune::text::ATLAS_SIZE as usize)],
        )
        .expect("write bar atlas");
    let bar_id = PanelId(1);
    panel_host
        .register_panel(bar_id, "bar:warm", 800, 48)
        .expect("register bar");
    panel_host.attach_ring(bar_id, reader).expect("attach bar");
    let meta = kylver_protocol::shm_ring::FrameCommitMeta {
        slot_idx: 0,
        frame_seq: 1,
        instance_count: inst_count,
        atlas_dirty_y_start: y0,
        atlas_dirty_y_end: y1,
        atlas_width: rune::text::ATLAS_SIZE,
        atlas_height: atlas_h,
        glass: kylver_protocol::shm_ring::PanelGlassSpec::default(),
        wants_next_frame: false,
    };
    panel_host.ingest_commit(bar_id, &meta).expect("render bar");
    assert!(panel_host.release_panel_renderer(bar_id));
    assert_eq!(panel_host.memory_stats().idle_pooled_renderers, 1);
}

#[test]
fn kylver_shell_locker_text_renders_crisply_with_recycled_renderer_and_pointer_burst() {
    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");
    let sock_name = format!("kylver-locker-text-e2e-{}", std::process::id());
    let sock_path = tmp.path().join(&sock_name);

    let listener =
        ListeningSocket::bind_absolute(sock_path).expect("bind Wayland listening socket");
    let out_w = 1280_u32;
    let out_h = 720_u32;
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        sock_name.clone(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let vulkan_ctx = VulkanHostContext::new_headless_fallback().expect("init VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(vulkan_ctx);
    panel_host.set_max_idle_renderers(1);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    let target_tex = panel_host
        .context()
        .device()
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("lock-text-e2e-target"),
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
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
    let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

    // Populate the 1-slot idle Renderer pool with StatusBar glyphs so any missed lock-screen
    // glyph atlas upload would sample stale StatusBar texels and render garbled text.
    warm_recycled_renderer_with_text(
        &mut panel_host,
        "STATUS BAR WORKSPACE 1 2 3 CPU 99% MEM 88% NETWORK WIFI VOLUME",
    );

    let extra_env = vec![(
        "XDG_RUNTIME_DIR".to_owned(),
        tmp.path().to_string_lossy().into_owned(),
    )];
    let mut supervisor =
        LockerSupervisor::with_defaults(Some(shell_bin)).with_extra_args(["--no-watchers"]);
    state.dispatch(Action::LockSession);
    let _ = supervisor.poll(&mut state, &sock_name, &extra_env, Instant::now());

    // Place pointer inside the lock surface so `on_lock_surface_commit` immediately delivers
    // `wl_pointer::Enter` before the first VSync render.
    state.pointer_location = Point::from((640.0, 360.0));

    let mut clients = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        while let Some(stream) = listener.accept().expect("accept client") {
            let client = display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
                .expect("insert locker client");
            clients.push(client);
        }
        display.dispatch_clients(&mut state).expect("dispatch");
        let _ = state.poll_session_lock();
        if state.core.is_locked() {
            let _ = state.mark_all_outputs_locked_frame_presented();
        }
        display.flush_clients().expect("flush");
        if state.is_session_lock_secure() {
            // Allow any follow-up events (`Locked`, `wl_pointer::Enter`, `wl_keyboard::Enter`)
            // to round-trip back from the locker before the first compositor render.
            thread::sleep(Duration::from_millis(80));
            display
                .dispatch_clients(&mut state)
                .expect("dispatch burst");
            let _ = state.poll_session_lock();
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert!(
        state.is_session_lock_secure(),
        "kylver-shell --locker must secure lock surface within timeout"
    );

    // Regression check 1: NativeSessionLocker must obey `frame_done` backpressure and never
    // overwrite its first unconsumed frame (`seq=1` carrying `0..Y1` dirty glyph atlas rows).
    let pending_commit = state
        .rune_surfaces
        .surfaces()
        .find_map(|rec| rec.pending_commit)
        .expect("lock rune surface must have pending initial commit before first render");
    assert_eq!(
        pending_commit.frame_seq, 1,
        "locker must wait for frame_done before committing frame 2"
    );
    assert!(
        pending_commit.atlas_dirty_y_end > pending_commit.atlas_dirty_y_start,
        "initial lock commit must carry non-empty dirty R8 glyph atlas rows: {pending_commit:?}"
    );
    let expected_atlas_rows = pending_commit.atlas_dirty_y_end;

    // Render frame 1 via StageBSceneHost (checking out the recycled StatusBar Renderer).
    let rgba_frame1 = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    state.rune_surfaces.flush_frame_dones();
    display.flush_clients().expect("flush frame_done");

    let lock_panel_id = state
        .rune_surfaces
        .surfaces()
        .next()
        .expect("lock rune surface")
        .id;
    let lock_panel = panel_host
        .panel(lock_panel_id)
        .expect("lock panel registered on MemfdPanelHost");
    assert!(
        lock_panel.atlas().max_seen_row() >= expected_atlas_rows,
        "lock panel MirrorAtlas must ingest initial glyph rows (expected >= {expected_atlas_rows}, got {})",
        lock_panel.atlas().max_seen_row()
    );

    // Regression check 2: verify crisp lit text pixels in hero clock, auth card, top-right badge,
    // and bottom power pills (which previously went blank/garbled when atlas rows were dropped).
    let hero_clock_lit = count_bright_pixels_in_rect(&rgba_frame1, out_w, 460, 180, 820, 310, 150);
    assert!(
        hero_clock_lit > 1000,
        "hero clock digits must render bright crisp glyph pixels, got {hero_clock_lit}"
    );
    let power_pills_lit = count_bright_pixels_in_rect(&rgba_frame1, out_w, 440, 650, 840, 710, 150);
    assert!(
        power_pills_lit > 120,
        "bottom power action pills (Suspend/Reboot/Shutdown) must render visible text/icons, got {power_pills_lit}"
    );
    let top_badge_lit = count_bright_pixels_in_rect(&rgba_frame1, out_w, 1140, 15, 1265, 70, 140);
    assert!(
        top_badge_lit > 20,
        "top-right XKB status strip must render visible badge text/icon, got {top_badge_lit}"
    );

    // Regression check 3: after `frame_done`, any deferred follow-up commit (from `wl_pointer::Enter`
    // / `Locked`) must arrive cleanly and preserve identical crisp text pixels.
    let follow_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < follow_deadline && !state.rune_surfaces.has_pending_commits() {
        display.dispatch_clients(&mut state).expect("dispatch");
        display.flush_clients().expect("flush");
        thread::sleep(Duration::from_millis(10));
    }
    if state.rune_surfaces.has_pending_commits() {
        let rgba_frame2 = render_and_readback(
            &mut scene,
            &mut state,
            &mut panel_host,
            &target_tex,
            &target_view,
            out_w,
            out_h,
        );
        state.rune_surfaces.flush_frame_dones();
        display.flush_clients().expect("flush");

        let hero_clock_lit_2 =
            count_bright_pixels_in_rect(&rgba_frame2, out_w, 460, 180, 820, 310, 150);
        let power_pills_lit_2 =
            count_bright_pixels_in_rect(&rgba_frame2, out_w, 440, 650, 840, 710, 150);
        assert!(
            hero_clock_lit_2 > 1000 && power_pills_lit_2 > 120,
            "deferred follow-up lock frame must keep crisp glyphs (clock={hero_clock_lit_2}, pills={power_pills_lit_2})"
        );
    }

    supervisor.shutdown(Duration::from_secs(2));
}

#[test]
fn coalesced_rune_surface_commits_preserve_dirty_glyph_atlas_rows_on_recycled_renderer() {
    use rune::{TextStyle, text};

    fn lock_label_view(label: &&'static str, _: &mut Cx<&'static str>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(Color {
                r: 0.08,
                g: 0.11,
                b: 0.16,
                a: 1.0,
            })
            .center()
            .child(
                text(*label)
                    .font(TextStyle::new(36.0, 600.0))
                    .color(Color::WHITE),
            )
    }

    let out_w = 400_u32;
    let out_h = 160_u32;

    // 1. Render a clean single-commit reference frame of `"LOCKED 09:42"` on an isolated host.
    let mut ref_rt = Runtime::new(
        "LOCKED 09:42",
        lock_label_view,
        (out_w as f32, out_h as f32),
        Env::new(true, 1.0),
    );
    ref_rt.set_font_smoothing(FontSmoothing::Off);
    let _ = ref_rt.frame(0.0);
    let layout =
        RingLayout::new(4096, rune::text::ATLAS_SIZE, rune::text::ATLAS_SIZE).expect("ring layout");
    let ref_writer = ShmRingWriter::create("lock-ref-text", layout).expect("ref writer");
    let inst_bytes: &[u8] = bytemuck::cast_slice(ref_rt.instances.as_slice());
    let inst_count = ref_writer
        .write_slot_instances(0, inst_bytes)
        .expect("write slot 0 instances");
    let _ = ref_writer
        .write_slot_instances(1, inst_bytes)
        .expect("write slot 1 instances");
    let atlas_h = (ref_rt.text.atlas.data.len() / (rune::text::ATLAS_SIZE as usize)) as u32;
    let (dirty_y0, dirty_y1) = ref_rt.text.atlas.dirty.take().expect("initial dirty rows");
    let dirty_y1 = dirty_y1.min(atlas_h);
    assert!(dirty_y1 > dirty_y0);
    ref_writer
        .write_slot_atlas_rows(
            0,
            dirty_y0,
            dirty_y1,
            &ref_rt.text.atlas.data[(dirty_y0 as usize * rune::text::ATLAS_SIZE as usize)
                ..(dirty_y1 as usize * rune::text::ATLAS_SIZE as usize)],
        )
        .expect("write slot 0 atlas rows");

    let reference_rgba = {
        let ctx = VulkanHostContext::new_headless_fallback().expect("ref VulkanHostContext");
        let mut host = MemfdPanelHost::new_offscreen(ctx);
        let reader = kylver_protocol::shm_ring::ShmRingReader::from_fd(
            ref_writer.try_clone_fd().expect("clone ref fd"),
            ref_writer.byte_size(),
        )
        .expect("ref reader");
        let pid = kylver_gpu::PanelId(99);
        host.register_panel(pid, "ref-lock", out_w, out_h)
            .expect("register ref");
        host.attach_ring(pid, reader).expect("attach ref");
        let meta = kylver_protocol::shm_ring::FrameCommitMeta {
            slot_idx: 0,
            frame_seq: 1,
            instance_count: inst_count,
            atlas_dirty_y_start: dirty_y0,
            atlas_dirty_y_end: dirty_y1,
            atlas_width: rune::text::ATLAS_SIZE,
            atlas_height: atlas_h,
            glass: kylver_protocol::shm_ring::PanelGlassSpec::default(),
            wants_next_frame: false,
        };
        host.ingest_commit(pid, &meta).expect("render ref");
        host.panel(pid)
            .and_then(|p| p.output())
            .and_then(kylver_gpu::PanelRenderOutput::as_pixels)
            .expect("ref pixels")
            .to_vec()
    };
    assert!(
        count_bright_pixels_in_rect(&reference_rgba, out_w, 0, 0, out_w, out_h, 180) > 150,
        "reference LOCKED 09:42 frame must contain crisp text pixels"
    );

    // 2. Now connect a lock client to KylverState with a warm recycled StatusBar Renderer in
    //    MemfdPanelHost, and burst TWO back-to-back commits BEFORE the compositor renders:
    //    - Commit 1 (slot 0, seq 1, dirty=dirty_y0..dirty_y1)
    //    - Commit 2 (slot 1, seq 2, dirty=0..0)
    //    The compositor MUST retain Commit 1's dirty atlas rows in `superseded_atlas_commits` and
    //    sync them into `MirrorAtlas` before encoding Commit 2 so the output matches byte-for-byte!
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-coalesced-atlas-test".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("state");

    let ctx = VulkanHostContext::new_headless_fallback().expect("VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    panel_host.set_max_idle_renderers(1);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
    warm_recycled_renderer_with_text(&mut panel_host, "STATUS BAR GARBAGE TEST TEXT 1234567890");

    let target_tex = panel_host
        .context()
        .device()
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("coalesced-atlas-target"),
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
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
    let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
    let _client = display
        .handle()
        .insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(client_sock).expect("client conn");
    let mut queue = conn.new_event_queue::<LockerClient>();
    let qh = queue.handle();
    let mut locker = LockerClient::default();
    let _reg = conn.display().get_registry(&qh, ());
    pump(&mut display, &mut state, &conn, &mut queue, &mut locker);

    let lock_mgr = locker
        .lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let comp = locker.compositor.clone().expect("wl_compositor");
    let out = locker.output.clone().expect("wl_output");
    let rune_mgr = locker
        .rune_manager
        .clone()
        .expect("kylver_rune_surface_manager_v1");

    let lock = lock_mgr.lock(&qh, ());
    let wl_surface = comp.create_surface(&qh, ());
    let _lock_surface = lock.get_lock_surface(&wl_surface, &out, &qh, ());
    let rune_surface = rune_mgr.attach_surface(&wl_surface, &qh, ());
    pump(&mut display, &mut state, &conn, &mut queue, &mut locker);
    assert!(!locker.locked);
    assert!(state.mark_all_outputs_locked_frame_presented());
    pump(&mut display, &mut state, &conn, &mut queue, &mut locker);
    assert!(locker.locked);

    let (_serial, cw, ch) = locker.last_configure.expect("lock configure");
    assert_eq!((cw, ch), (out_w, out_h));
    rune_surface.attach_ring(ref_writer.as_fd(), ref_writer.byte_size_u32());
    // Burst Commit 1 (slot 0, dirty rows) AND Commit 2 (slot 1, 0..0 dirty rows) before render!
    rune_surface.commit_frame(
        0,
        1,
        inst_count,
        dirty_y0,
        dirty_y1,
        rune::text::ATLAS_SIZE,
        atlas_h,
        out_w,
        out_h,
        0,
        255,
        0,
    );
    rune_surface.commit_frame(
        1,
        2,
        inst_count,
        0,
        0,
        rune::text::ATLAS_SIZE,
        atlas_h,
        out_w,
        out_h,
        0,
        255,
        0,
    );
    wl_surface.commit();
    pump(&mut display, &mut state, &conn, &mut queue, &mut locker);
    assert!(state.is_session_lock_secure());

    // Compositor must hold Commit 2 as pending AND Commit 1 in `superseded_atlas_commits`,
    // without prematurely releasing Commit 1's ring slot via `frame_done` before `MemfdPanelHost`
    // reads it!
    let rec = state
        .rune_surfaces
        .surfaces()
        .next()
        .expect("rune surface record");
    assert_eq!(rec.pending_commit.map(|c| c.frame_seq), Some(2));
    assert_eq!(rec.superseded_atlas_commits.len(), 1);
    assert_eq!(rec.superseded_atlas_commits[0].frame_seq, 1);
    assert!(
        locker.frame_dones.is_empty(),
        "compositor must not prematurely emit frame_done for retained superseded commit before reading its ring slot, got {:?}",
        locker.frame_dones
    );

    let actual_rgba = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    assert_eq!(
        actual_rgba, reference_rgba,
        "coalesced commits between VSyncs must preserve Commit 1 dirty atlas rows with zero stale glyph bleed"
    );

    // Once rendered and flushed, both Commit 1 (superseded) and Commit 2 (rendered) must receive
    // `frame_done` in ascending sequence order.
    state.rune_surfaces.flush_frame_dones();
    pump(&mut display, &mut state, &conn, &mut queue, &mut locker);
    assert_eq!(
        locker.frame_dones,
        vec![(0, 1), (1, 2)],
        "both retained superseded commit and latest commit must be acknowledged after render"
    );

    lock.unlock_and_destroy();
    pump(&mut display, &mut state, &conn, &mut queue, &mut locker);
}

// ---------------------------------------------------------------------------
// Test 8: ext-session-lock-v1 locked() waits for every active output to present
//         a locked frame (Issue #74)
// ---------------------------------------------------------------------------

#[test]
fn ext_session_lock_defers_locked_until_every_active_output_presents_locked_frame() {
    use kylver_protocol::ipc::OutputSummary;

    // Part A: Deterministic two-output Wayland + llvmpipe verification.
    let ctx =
        VulkanHostContext::new_headless_fallback().expect("headless llvmpipe VulkanHostContext");
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let mut scene = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");

    let out_w = 256_u32;
    let out_h = 160_u32;
    let target_tex = panel_host
        .context()
        .device()
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("issue-74-locked-present-target"),
            size: wgpu::Extent3d {
                width: out_w,
                height: out_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
    let target_view = target_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let mut display: Display<KylverState> = Display::new().expect("Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-issue-74-e2e".to_owned(),
        Size::new(out_w as i32, out_h as i32),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");
    let out1 = state.primary_output().expect("primary output").id;
    let out2 = state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: out_w,
        height: out_h,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: out_w as i32,
        y: 0,
        transform: 0,
        enabled: true,
        ..OutputSummary::default()
    });

    let (srv_lock, cli_lock) = UnixStream::pair().expect("lock socket pair");
    display
        .handle()
        .insert_client(srv_lock, Arc::new(ClientState::default()))
        .expect("insert lock client");
    let lock_conn = Connection::from_socket(cli_lock).expect("lock conn");
    let mut lock_queue = lock_conn.new_event_queue::<LockerClient>();
    let lock_qh = lock_queue.handle();
    let _lock_reg = lock_conn.display().get_registry(&lock_qh, ());
    let mut locker = LockerClient::default();
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );

    let lock_mgr = locker
        .lock_manager
        .clone()
        .expect("ext_session_lock_manager_v1");
    let lock = lock_mgr.lock(&lock_qh, ());
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );

    // Before either output presents a locked frame, locked() MUST stay deferred.
    assert!(
        !locker.locked,
        "locked() must NOT be sent immediately on lock() before locked frames present"
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);

    // Render and present solid-black locked frame on output 1 ONLY -> still deferred!
    let px_out1 = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    assert_all_pixels_solid_black(&px_out1, "output 1 locked frame");
    assert!(!state.mark_output_locked_frame_presented(out1));
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert!(
        !locker.locked,
        "locked() must NOT be sent after only output 1 presents while output 2 is pending"
    );

    // Render and present solid-black locked frame on output 2 -> NOW locked() fires!
    let px_out2 = render_and_readback(
        &mut scene,
        &mut state,
        &mut panel_host,
        &target_tex,
        &target_view,
        out_w,
        out_h,
    );
    assert_all_pixels_solid_black(&px_out2, "output 2 locked frame");
    assert!(state.mark_output_locked_frame_presented(out2));
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert!(
        locker.locked,
        "locked() must fire once both active outputs have presented locked frames"
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);

    lock.unlock_and_destroy();
    pump(
        &mut display,
        &mut state,
        &lock_conn,
        &mut lock_queue,
        &mut locker,
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);

    // Part B: Real multi-output headless backend emits locked() after its frame present tick.
    let tmp = TempDir::new().expect("tempdir");
    let sock_path = tmp.path().join("kylver-issue-74-headless.sock");
    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock_path.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    let _virtual_out2 = handle
        .add_virtual_output(OutputSummary {
            name: "HEADLESS-2".to_owned(),
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1280,
            y: 0,
            transform: 0,
            enabled: true,
            ..OutputSummary::default()
        })
        .expect("add second virtual output");

    let stream = UnixStream::connect(handle.socket_path()).expect("connect headless locker");
    let conn = Connection::from_socket(stream).expect("headless lock conn");
    let mut queue = conn.new_event_queue::<LockerClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut h_locker = LockerClient::default();
    queue.roundtrip(&mut h_locker).expect("headless registry");

    let h_lock = h_locker
        .lock_manager
        .as_ref()
        .expect("ext_session_lock_manager_v1")
        .lock(&qh, ());
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !h_locker.locked {
        queue
            .roundtrip(&mut h_locker)
            .expect("wait headless locked");
        if !h_locker.locked {
            thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(
        h_locker.locked && !h_locker.finished,
        "multi-output headless backend must deliver locked() after frame present tick"
    );

    h_lock.unlock_and_destroy();
    queue.roundtrip(&mut h_locker).expect("headless unlock");
    handle.stop().expect("stop headless compositor");
}

// ---------------------------------------------------------------------------
// Test 9: 4K (3840x2160) session lock with blurred still wallpaper (Issue #199)
// ---------------------------------------------------------------------------

#[test]
fn kylver_shell_locker_locks_4k_output_with_blurred_still_wallpaper_without_ring_rejection() {
    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");

    let cfg_home = tmp.path().join("config");
    let data_home = tmp.path().join("data");
    let state_home = tmp.path().join("state");
    let runtime_dir = tmp.path().join("runtime");
    let kylver_cfg = cfg_home.join("kylver");
    std::fs::create_dir_all(&kylver_cfg).expect("mkdir config/kylver");
    std::fs::create_dir_all(&data_home).expect("mkdir data");
    std::fs::create_dir_all(&state_home).expect("mkdir state");
    std::fs::create_dir_all(&runtime_dir).expect("mkdir runtime");

    // Seed a real still wallpaper image + `theme.toml` + `shell.toml` (`blur_wallpaper = true`).
    let wall_path = kylver_cfg.join("still-4k.png");
    let wall_img = image::ImageBuffer::from_fn(640, 360, |x, y| {
        image::Rgba([((x * 255) / 640) as u8, ((y * 255) / 360) as u8, 170, 255])
    });
    wall_img.save(&wall_path).expect("save still wallpaper png");
    let escaped_wall = wall_path.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        kylver_cfg.join("theme.toml"),
        format!("wallpaper = \"{escaped_wall}\"\n"),
    )
    .expect("write theme.toml");
    std::fs::write(
        kylver_cfg.join("shell.toml"),
        "[lock]\nblur_wallpaper = true\n",
    )
    .expect("write shell.toml");

    let sock_name = format!("kylver-locker-4k-e2e-{}", std::process::id());
    let sock_path = runtime_dir.join(&sock_name);

    let listener =
        ListeningSocket::bind_absolute(sock_path).expect("bind Wayland listening socket");
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        sock_name.clone(),
        Size::new(3840, 2160),
        false,
        None,
        None,
        None,
    )
    .expect("init 4K KylverState");

    let extra_env = vec![
        (
            "XDG_RUNTIME_DIR".to_owned(),
            runtime_dir.to_string_lossy().into_owned(),
        ),
        (
            "XDG_CONFIG_HOME".to_owned(),
            cfg_home.to_string_lossy().into_owned(),
        ),
        (
            "XDG_DATA_HOME".to_owned(),
            data_home.to_string_lossy().into_owned(),
        ),
        (
            "XDG_STATE_HOME".to_owned(),
            state_home.to_string_lossy().into_owned(),
        ),
        (
            "XDG_DATA_DIRS".to_owned(),
            data_home.to_string_lossy().into_owned(),
        ),
        ("HOME".to_owned(), tmp.path().to_string_lossy().into_owned()),
    ];

    // Spawn real `kylver-shell --locker` WITHOUT `--no-watchers` so it loads our isolated
    // `theme.toml` (with still wallpaper) and `shell.toml` (`blur_wallpaper = true`).
    let mut supervisor = LockerSupervisor::with_defaults(Some(shell_bin));

    state.dispatch(Action::LockSession);
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);

    let spawned = supervisor.poll(&mut state, &sock_name, &extra_env, Instant::now());
    assert!(
        matches!(spawned, LockerPollOutcome::Spawned { spawn_count: 1, .. }),
        "expected initial Spawned outcome, got {spawned:?}"
    );

    let mut clients = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline && !state.is_session_lock_secure() {
        while let Some(stream) = listener.accept().expect("accept 4K locker client") {
            let client = display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
                .expect("insert 4K locker client");
            clients.push(client);
        }
        display.dispatch_clients(&mut state).expect("dispatch");
        let _ = state.poll_session_lock();
        if state.core.is_locked() {
            let _ = state.mark_all_outputs_locked_frame_presented();
        }
        state.ack_headless_shell_frames();
        let _ = supervisor.poll(&mut state, &sock_name, &extra_env, Instant::now());
        display.flush_clients().expect("flush");
        thread::sleep(Duration::from_millis(10));
    }

    assert!(
        state.is_session_lock_secure(),
        "4K kylver-shell --locker with blurred still wallpaper must become lock-secure immediately (phase={:?})",
        state.core.session_lock_phase()
    );
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);

    let rune_rec = state
        .rune_surfaces
        .surfaces()
        .find(|rec| rec.last_frame_seq.is_some_and(|seq| seq >= 1))
        .expect("expected committed kylver_rune_surface_v1 record on 4K lock output");
    assert_eq!(
        (rune_rec.logical_width, rune_rec.logical_height),
        (3840, 2160)
    );
    let layout = rune_rec
        .ring_layout
        .expect("4K lock surface must have a validated attached memfd ring");
    assert!(
        layout.image_region_bytes() > 0 && layout.image_region_bytes() <= 4 * 1024 * 1024,
        "4K lock surface with still wallpaper must upload compact blurred wallpaper via v2 ImageAtlas (<= 4 MiB per slot), got {} bytes",
        layout.image_region_bytes()
    );
    assert!(
        layout.total_byte_size() <= 24 * 1024 * 1024,
        "4K blurred lock ring must stay compact (<= 24 MiB), not 73 MiB; got {} bytes",
        layout.total_byte_size()
    );

    supervisor.shutdown(Duration::from_secs(2));
    assert!(supervisor.child_pid().is_none());
}

// ---------------------------------------------------------------------------
// Test 10: Stalled Rune frame_done triggers automatic wl_shm fallback recovery
// ---------------------------------------------------------------------------

#[test]
fn kylver_shell_locker_recovers_to_wl_shm_when_rune_frame_done_never_arrives() {
    let shell_bin = resolve_or_build_shell_binary();
    let tmp = TempDir::new().expect("tempdir");
    let sock_name = format!("kylver-locker-ack-timeout-e2e-{}", std::process::id());
    let sock_path = tmp.path().join(&sock_name);

    let listener =
        ListeningSocket::bind_absolute(sock_path).expect("bind Wayland listening socket");
    let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
    // `track_renderer_buffers = true` suppresses automatic headless `frame_done` acknowledgements
    // so we can deterministically simulate a stalled/rejected Rune commit whose `frame_done`
    // never arrives.
    let mut state = KylverState::new(
        display.handle(),
        sock_name.clone(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("init KylverState");

    let extra_env = vec![(
        "XDG_RUNTIME_DIR".to_owned(),
        tmp.path().to_string_lossy().into_owned(),
    )];
    let mut supervisor =
        LockerSupervisor::with_defaults(Some(shell_bin)).with_extra_args(["--no-watchers"]);

    state.dispatch(Action::LockSession);
    let spawned = supervisor.poll(&mut state, &sock_name, &extra_env, Instant::now());
    assert!(
        matches!(spawned, LockerPollOutcome::Spawned { spawn_count: 1, .. }),
        "expected initial Spawned outcome, got {spawned:?}"
    );

    let mut clients = Vec::new();
    let mut saw_initial_rune_commit = false;
    let mut recovered_to_shm = false;
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        while let Some(stream) = listener.accept().expect("accept locker client") {
            let client = display
                .handle()
                .insert_client(stream, Arc::new(ClientState::default()))
                .expect("insert locker client");
            clients.push(client);
        }
        display.dispatch_clients(&mut state).expect("dispatch");
        let _ = state.poll_session_lock();
        if state.core.is_locked() {
            let _ = state.mark_all_outputs_locked_frame_presented();
        }
        // Intentionally DO NOT call `ack_headless_shell_frames()` or `flush_frame_dones()`!
        let _ = supervisor.poll(&mut state, &sock_name, &extra_env, Instant::now());
        display.flush_clients().expect("flush");

        let has_rune_surface = state.rune_surfaces.surfaces().next().is_some();
        if has_rune_surface
            && state
                .rune_surfaces
                .surfaces()
                .any(|rec| rec.pending_commit.is_some())
        {
            saw_initial_rune_commit = true;
        }
        if saw_initial_rune_commit && !has_rune_surface && state.is_session_lock_secure() {
            recovered_to_shm = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }

    assert!(
        saw_initial_rune_commit,
        "locker should initially attempt a kylver_rune_surface_v1 commit"
    );
    assert!(
        recovered_to_shm,
        "locker must recover from unacknowledged Rune frame_done by destroying kylver_rune_surface_v1 and committing a wl_shm lock buffer"
    );
    assert!(state.is_session_lock_secure());
    assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locked);

    supervisor.shutdown(Duration::from_secs(2));
    assert!(supervisor.child_pid().is_none());
}
