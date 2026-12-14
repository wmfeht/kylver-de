//! End-to-end integration tests for desktop & gaming Wayland protocols:
//! - `xdg_toplevel` `set_maximized` / `unset_maximized` round-trip, usable-area geometry & floating
//!   geometry restoration
//! - `xdg_dialog_v1` modal child creation, auto-float above parent, focus redirection on parent
//!   click, and parent focus restoration on modal destroy
//! - `xdg_system_bell_v1` background-window urgency and rapid-burst rate-limiting
//! - `ext_foreign_toplevel_list_v1` live create, title/app_id rename, and close lifecycle
//! - `wp_presentation_time`, `wp_tearing_control_v1` (including `tearing_control_exists`), and
//!   `wp_content_type_v1` wire round-trips

use std::{
    fs::File,
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_compositor::{
    BackendKind, CompositorConfig, ShellOwnershipMode,
    focus::FocusTarget,
    presentation::{
        CLOCK_MONOTONIC_ID, PendingPresentationFeedbacks, compose_presentation_flags,
        compute_presentation_refresh, mode_frame_interval, surface_content_type,
        surface_presentation_hint, surface_wants_async_flip,
    },
    spawn_headless,
    ssd_input::desired_window_content_insets,
    state::{ClientState, KylverState},
};
use kylver_core::{Action, Rect, Size};
use kylver_protocol::ipc::{OutputModeSummary, OutputSummary};
use kylver_ssd::SsdNegotiationPolicy;
use rustix::fs::MemfdFlags;
use smithay::{
    backend::input::ButtonState,
    reexports::{
        wayland_protocols::wp::{
            content_type::v1::server::wp_content_type_v1 as server_ct,
            presentation_time::server::wp_presentation_feedback as server_pres_fb,
            tearing_control::v1::server::{
                wp_tearing_control_manager_v1 as server_tearing_mgr,
                wp_tearing_control_v1 as server_tearing,
            },
        },
        wayland_server::Display,
    },
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    protocol::{
        wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_subcompositor,
        wl_subsurface, wl_surface,
    },
};
use wayland_protocols::{
    ext::foreign_toplevel_list::v1::client::{
        ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
        ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
    },
    wp::{
        content_type::v1::client::{
            wp_content_type_manager_v1::{self, WpContentTypeManagerV1},
            wp_content_type_v1::{self, WpContentTypeV1},
        },
        presentation_time::client::{
            wp_presentation::{self, WpPresentation},
            wp_presentation_feedback::{self, WpPresentationFeedback},
        },
        tearing_control::v1::client::{
            wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
            wp_tearing_control_v1::{self, WpTearingControlV1},
        },
    },
    xdg::{
        dialog::v1::client::{
            xdg_dialog_v1::{self, XdgDialogV1},
            xdg_wm_dialog_v1::{self, XdgWmDialogV1},
        },
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        system_bell::v1::client::xdg_system_bell_v1::{self, XdgSystemBellV1},
    },
};

// ---------------------------------------------------------------------------
// Shared Desktop & Gaming Wayland client state
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct PresentationRecord {
    sync_outputs: usize,
    presented: Option<(u32, u32, u32, u32, u32, u32, u32)>,
    discarded: bool,
}

#[derive(Default)]
struct DesktopClient {
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<xdg_wm_base::XdgWmBase>,
    wm_dialog: Option<XdgWmDialogV1>,
    system_bell: Option<XdgSystemBellV1>,
    presentation: Option<WpPresentation>,
    presentation_clock_id: Option<u32>,
    tearing_mgr: Option<WpTearingControlManagerV1>,
    content_type_mgr: Option<WpContentTypeManagerV1>,
    outputs: Vec<wl_output::WlOutput>,
    last_configure_serial: Option<u32>,
    configure_count: usize,
    defer_ack: bool,
    last_size: (i32, i32),
    last_states: Vec<u32>,
    configure_sizes_by_toplevel:
        std::collections::HashMap<wayland_client::backend::ObjectId, Vec<(i32, i32)>>,
    feedbacks: Vec<PresentationRecord>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for DesktopClient {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(5), qh, ())),
                "wl_subcompositor" => {
                    state.subcompositor = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(5), qh, ())),
                "xdg_wm_dialog_v1" => {
                    state.wm_dialog = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "xdg_system_bell_v1" => {
                    state.system_bell = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wp_presentation" => {
                    state.presentation = Some(reg.bind(name, version.min(2), qh, ()));
                }
                "wp_tearing_control_manager_v1" => {
                    state.tearing_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wp_content_type_manager_v1" => {
                    state.content_type_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wl_output" => {
                    state.outputs.push(reg.bind(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &wl_compositor::WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_subcompositor::WlSubcompositor, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &wl_subcompositor::WlSubcompositor,
        _: wl_subcompositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_subsurface::WlSubsurface, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &wl_subsurface::WlSubsurface,
        _: wl_subsurface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm::WlShm, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &wl_output::WlOutput,
        _: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for DesktopClient {
    fn event(
        state: &mut Self,
        xdg_surf: &xdg_surface::XdgSurface,
        ev: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            state.last_configure_serial = Some(serial);
            state.configure_count += 1;
            if !state.defer_ack {
                xdg_surf.ack_configure(serial);
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for DesktopClient {
    fn event(
        state: &mut Self,
        toplevel: &xdg_toplevel::XdgToplevel,
        ev: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = ev
        {
            state.last_size = (width, height);
            state
                .configure_sizes_by_toplevel
                .entry(wayland_client::Proxy::id(toplevel))
                .or_default()
                .push((width, height));
            state.last_states = states
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&c| u32::from_ne_bytes(c))
                .collect();
        }
    }
}

impl Dispatch<XdgWmDialogV1, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &XdgWmDialogV1,
        _: xdg_wm_dialog_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgDialogV1, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &XdgDialogV1,
        _: xdg_dialog_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgSystemBellV1, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &XdgSystemBellV1,
        _: xdg_system_bell_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpPresentation, ()> for DesktopClient {
    fn event(
        state: &mut Self,
        _: &WpPresentation,
        ev: wp_presentation::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = ev {
            state.presentation_clock_id = Some(clk_id);
        }
    }
}

impl Dispatch<WpPresentationFeedback, usize> for DesktopClient {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        ev: wp_presentation_feedback::Event,
        &slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rec) = state.feedbacks.get_mut(slot) else {
            return;
        };
        match ev {
            wp_presentation_feedback::Event::SyncOutput { .. } => {
                rec.sync_outputs += 1;
            }
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                refresh,
                seq_hi,
                seq_lo,
                flags,
            } => {
                let raw_flags = match flags {
                    WEnum::Value(k) => k.bits(),
                    WEnum::Unknown(v) => v,
                };
                rec.presented = Some((
                    tv_sec_hi, tv_sec_lo, tv_nsec, refresh, seq_hi, seq_lo, raw_flags,
                ));
            }
            wp_presentation_feedback::Event::Discarded => {
                rec.discarded = true;
            }
            _ => {}
        }
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &WpTearingControlManagerV1,
        _: wp_tearing_control_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpTearingControlV1, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &WpTearingControlV1,
        _: wp_tearing_control_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpContentTypeManagerV1, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &WpContentTypeManagerV1,
        _: wp_content_type_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WpContentTypeV1, ()> for DesktopClient {
    fn event(
        _: &mut Self,
        _: &WpContentTypeV1,
        _: wp_content_type_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

fn pump_desktop(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    clients: &mut [(
        &Connection,
        &mut EventQueue<DesktopClient>,
        &mut DesktopClient,
    )],
) {
    for _ in 0..4 {
        for (conn, _, _) in clients.iter() {
            let _ = conn.flush();
        }
        display.dispatch_clients(state).expect("dispatch");
        display.flush_clients().expect("flush");
        for (_, queue, client) in clients.iter_mut() {
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(*client).expect("dispatch pending");
        }
    }
}

fn setup_inproc_client(
    size: Size,
) -> (
    Display<KylverState>,
    KylverState,
    Connection,
    EventQueue<DesktopClient>,
    DesktopClient,
) {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-desktop-gaming".to_owned(),
        size,
        false,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;

    let (srv, cli) = UnixStream::pair().expect("socketpair");
    display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("client conn");
    let mut queue = conn.new_event_queue::<DesktopClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut client = DesktopClient::default();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    (display, state, conn, queue, client)
}

fn attach_solid_shm(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<DesktopClient>,
    surface: &wl_surface::WlSurface,
    width: i32,
    height: i32,
) -> (File, wl_shm_pool::WlShmPool, wl_buffer::WlBuffer) {
    let fd = rustix::fs::memfd_create("kylver-desktop-shm", MemfdFlags::CLOEXEC).expect("memfd");
    let mut file = File::from(fd);
    let stride = width * 4;
    let byte_len = usize::try_from(stride * height).expect("positive buffer bytes");
    file.write_all(&vec![0xff_u8; byte_len]).expect("write shm");
    let pool = shm.create_pool(file.as_fd(), stride * height, qh, ());
    let buffer = pool.create_buffer(0, width, height, stride, wl_shm::Format::Argb8888, qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage_buffer(0, 0, width, height);
    surface.commit();
    (file, pool, buffer)
}

// ---------------------------------------------------------------------------
// 1. `xdg_toplevel` `set_maximized` / `unset_maximized` round-trip
// ---------------------------------------------------------------------------

#[test]
fn xdg_toplevel_set_and_unset_maximized_round_trip_usable_area_and_restore_geometry() {
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_inproc_client(Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));

    let qh = queue.handle();
    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let shm = client.shm.clone().expect("wl_shm");

    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let toplevel = xdg.get_toplevel(&qh, ());
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _buf = attach_solid_shm(&shm, &qh, &surf, 640, 420);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let win_id = *state.windows.keys().next().expect("window mapped");
    let floating_rect = Rect::new(180.0, 120.0, 640.0, 420.0);
    state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: floating_rect,
    });
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let maximized_bit = u32::from(xdg_toplevel::State::Maximized);
    assert!(
        !client.last_states.contains(&maximized_bit),
        "floating window must start unmaximized"
    );

    // Request `set_maximized` -> expect `State::Maximized`, usable-area rect `(0, 36, 1600, 864)`,
    // and content size matching usable area minus SSD insets.
    let cfg_before = client.configure_count;
    toplevel.set_maximized();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    assert!(client.configure_count > cfg_before);
    assert!(
        client.last_states.contains(&maximized_bit),
        "xdg_toplevel::configure must advertise State::Maximized"
    );
    let win_max = state.core.window(win_id).expect("maximized window");
    assert!(win_max.maximized);
    assert_eq!(
        win_max.desired_pose.rect,
        Rect::new(0.0, 36.0, 1600.0, 864.0)
    );
    assert_eq!(win_max.pre_maximize_floating_rect, Some(floating_rect));

    let insets = desired_window_content_insets(&state, win_id, SsdNegotiationPolicy::default());
    assert_eq!(
        client.last_size,
        (
            (1600.0 - insets.left - insets.right).round() as i32,
            (864.0 - insets.top - insets.bottom).round() as i32,
        ),
        "maximized configure dimensions must match usable output area minus SSD chrome"
    );

    // Request `unset_maximized` -> clears `State::Maximized` and restores exact floating geometry.
    let cfg_unmax = client.configure_count;
    toplevel.unset_maximized();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    assert!(client.configure_count > cfg_unmax);
    assert!(
        !client.last_states.contains(&maximized_bit),
        "unset_maximized must remove State::Maximized from configure"
    );
    let win_restored = state.core.window(win_id).expect("restored window");
    assert!(!win_restored.maximized);
    assert_eq!(win_restored.pre_maximize_floating_rect, None);
    assert_eq!(
        win_restored.desired_pose.rect, floating_rect,
        "unset_maximized must restore exact pre-maximize floating geometry"
    );
}

// ---------------------------------------------------------------------------
// 2. `xdg_dialog_v1` modal child stacking, focus redirection & restoration
// ---------------------------------------------------------------------------

#[test]
fn xdg_dialog_v1_modal_auto_floats_redirects_parent_click_and_restores_parent_focus() {
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_inproc_client(Size::new(1600, 900));
    state.dispatch(Action::SetTopInset(36));

    let qh = queue.handle();
    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1 bound");

    // Create and map parent window P at (160, 100, 900, 600).
    let p_surf = comp.create_surface(&qh, ());
    let p_xdg = wm.get_xdg_surface(&p_surf, &qh, ());
    let p_tl = p_xdg.get_toplevel(&qh, ());
    p_tl.set_title("parent-app".to_owned());
    p_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _p_buf = attach_solid_shm(&shm, &qh, &p_surf, 900, 600);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let parent_id = *state.windows.keys().next().expect("parent window");
    let parent_rect = Rect::new(160.0, 100.0, 900.0, 600.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // Create modal child M with `set_parent(P)` + `xdg_dialog_v1::set_modal()`.
    let m_surf = comp.create_surface(&qh, ());
    let m_xdg = wm.get_xdg_surface(&m_surf, &qh, ());
    let m_tl = m_xdg.get_toplevel(&qh, ());
    m_tl.set_title("modal-confirm".to_owned());
    m_tl.set_parent(Some(&p_tl));
    let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
    m_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _m_buf = attach_solid_shm(&shm, &qh, &m_surf, 360, 220);
    m_dlg.set_modal();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let modal_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id)
        .expect("modal window");

    // Settle layout animations so pointer hit-testing matches final poses.
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // Modal must auto-float above parent, be linked as modal child, and hold focus.
    let m_win = state.core.window(modal_id).expect("modal window state");
    assert!(m_win.floating, "modal child must auto-float");
    assert_eq!(state.modal_parent_window(modal_id), Some(parent_id));
    assert_eq!(state.topmost_modal_descendant(parent_id), Some(modal_id));
    assert_eq!(state.core.focused_window(), Some(modal_id));

    let p_pose = state.visual_pose(parent_id).expect("parent pose");
    let m_pose = state.visual_pose(modal_id).expect("modal pose");
    assert!(
        m_pose.z_index >= p_pose.z_index,
        "modal z_index ({}) must be >= parent z_index ({})",
        m_pose.z_index,
        p_pose.z_index
    );

    // Click directly on an exposed corner of parent window P (outside modal M's bounds):
    // focus MUST redirect back to modal M (parent P must NOT steal focus!).
    let click_x = f64::from(parent_rect.x + 24.0);
    let click_y = f64::from(parent_rect.y + parent_rect.height - 24.0);
    state.apply_pointer_motion((click_x, click_y).into(), 100);
    state.apply_pointer_button(0x110, ButtonState::Pressed, 101);
    state.apply_pointer_button(0x110, ButtonState::Released, 102);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    assert_eq!(
        state.core.focused_window(),
        Some(modal_id),
        "clicking parent window while modal child is open MUST redirect focus to modal child"
    );
    assert!(
        state.last_visual_bell().is_some(),
        "clicking modal-blocked parent should pulse visual bell"
    );

    // Destroy modal child M -> parent P automatically regains focus!
    m_dlg.destroy();
    m_tl.destroy();
    m_xdg.destroy();
    m_surf.destroy();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    assert!(!state.has_active_modal_child(parent_id));
    assert_eq!(
        state.core.focused_window(),
        Some(parent_id),
        "destroying modal child MUST restore focus to parent window"
    );
}

// ---------------------------------------------------------------------------
// 3. `xdg_system_bell_v1` urgency + rapid-burst rate limiting
// ---------------------------------------------------------------------------

#[test]
fn xdg_system_bell_v1_marks_unfocused_window_urgent_and_rate_limits_rapid_bursts() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-bell-test".to_owned(),
        Size::new(1280, 720),
        false,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;

    // Client A (focused) and Client B (unfocused background window).
    let (srv_a, cli_a) = UnixStream::pair().expect("pair A");
    display
        .handle()
        .insert_client(srv_a, Arc::new(ClientState::default()))
        .expect("insert A");
    let conn_a = Connection::from_socket(cli_a).expect("conn A");
    let mut q_a = conn_a.new_event_queue::<DesktopClient>();
    let qh_a = q_a.handle();
    let _reg_a = conn_a.display().get_registry(&qh_a, ());
    let mut c_a = DesktopClient::default();

    let (srv_b, cli_b) = UnixStream::pair().expect("pair B");
    display
        .handle()
        .insert_client(srv_b, Arc::new(ClientState::default()))
        .expect("insert B");
    let conn_b = Connection::from_socket(cli_b).expect("conn B");
    let mut q_b = conn_b.new_event_queue::<DesktopClient>();
    let qh_b = q_b.handle();
    let _reg_b = conn_b.display().get_registry(&qh_b, ());
    let mut c_b = DesktopClient::default();

    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn_a, &mut q_a, &mut c_a), (&conn_b, &mut q_b, &mut c_b)],
    );

    let surf_a = c_a
        .compositor
        .as_ref()
        .expect("comp A")
        .create_surface(&qh_a, ());
    let xdg_a = c_a
        .wm_base
        .as_ref()
        .expect("wm A")
        .get_xdg_surface(&surf_a, &qh_a, ());
    let _tl_a = xdg_a.get_toplevel(&qh_a, ());
    surf_a.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn_a, &mut q_a, &mut c_a)],
    );
    let w_a = state.core.focused_window().expect("w_a");

    state.dispatch(Action::SwitchWorkspace(2));
    let surf_b = c_b
        .compositor
        .as_ref()
        .expect("comp B")
        .create_surface(&qh_b, ());
    let xdg_b = c_b
        .wm_base
        .as_ref()
        .expect("wm B")
        .get_xdg_surface(&surf_b, &qh_b, ());
    let _tl_b = xdg_b.get_toplevel(&qh_b, ());
    surf_b.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    let w_b = state.core.focused_window().expect("w_b");
    assert_ne!(w_a, w_b);

    // Focus w_a on workspace 1 so w_b is unfocused on workspace 2.
    state.dispatch(Action::SwitchWorkspace(1));
    state.dispatch(Action::FocusWindow { id: w_a });
    assert_eq!(state.system_bell_count(), 0);

    // First bell ring on unfocused w_b: accepted, sets urgent, pulses visual bell.
    let bell_b = c_b
        .system_bell
        .as_ref()
        .expect("xdg_system_bell_v1 bound")
        .clone();
    bell_b.ring(Some(&surf_b));
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );

    assert_eq!(state.system_bell_count(), 1);
    assert!(state.last_visual_bell().is_some());
    assert_eq!(state.take_pending_bell_event(), Some(Some(w_b)));
    assert!(
        state.core.window(w_b).expect("w_b").urgent,
        "bell on unfocused window must set urgent == true"
    );
    assert!(
        state.core.workspace_has_urgent(2),
        "workspace 2 must report urgent == true after background bell"
    );

    // Rapid burst of 5 consecutive bell rings from the same client MUST be rate-limited!
    for _ in 0..5 {
        bell_b.ring(Some(&surf_b));
    }
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn_b, &mut q_b, &mut c_b)],
    );
    assert_eq!(
        state.system_bell_count(),
        1,
        "rapid burst of xdg_system_bell_v1::ring must be rate-limited"
    );
    assert_eq!(state.take_pending_bell_event(), None);

    // Focusing w_b clears its urgency.
    state.dispatch(Action::SwitchWorkspace(2));
    state.dispatch(Action::FocusWindow { id: w_b });
    assert!(!state.core.window(w_b).expect("w_b").urgent);
    assert!(!state.core.workspace_has_urgent(2));
}

// ---------------------------------------------------------------------------
// 4. `ext_foreign_toplevel_list_v1` live create, rename & close lifecycle
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct ObservedForeignHandle {
    identifier: Option<String>,
    title: Option<String>,
    app_id: Option<String>,
    done_count: usize,
    closed: bool,
}

#[derive(Default)]
struct ForeignListObserver {
    list: Option<ExtForeignToplevelListV1>,
    handles: Vec<(ExtForeignToplevelHandleV1, ObservedForeignHandle)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for ForeignListObserver {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "ext_foreign_toplevel_list_v1"
        {
            state.list = Some(reg.bind(name, version.min(1), qh, ()));
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for ForeignListObserver {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        ev: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
            state
                .handles
                .push((toplevel, ObservedForeignHandle::default()));
        }
    }

    wayland_client::event_created_child!(
        ForeignListObserver,
        ExtForeignToplevelListV1,
        [
            ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
        ]
    );
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for ForeignListObserver {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        ev: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((_, rec)) = state.handles.iter_mut().find(|(h, _)| h == handle) else {
            return;
        };
        match ev {
            ext_foreign_toplevel_handle_v1::Event::Identifier { identifier } => {
                rec.identifier = Some(identifier);
            }
            ext_foreign_toplevel_handle_v1::Event::Title { title } => {
                rec.title = Some(title);
            }
            ext_foreign_toplevel_handle_v1::Event::AppId { app_id } => {
                rec.app_id = Some(app_id);
            }
            ext_foreign_toplevel_handle_v1::Event::Done => {
                rec.done_count += 1;
            }
            ext_foreign_toplevel_handle_v1::Event::Closed => {
                rec.closed = true;
            }
            _ => {}
        }
    }
}

#[test]
fn ext_foreign_toplevel_list_v1_tracks_create_rename_and_close_end_to_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sock = dir.path().join("kylver-foreign-tl.sock");
    let handle = spawn_headless(CompositorConfig {
        backend: BackendKind::Headless,
        socket_name: Some(sock.to_string_lossy().into_owned()),
        initial_size: Size::new(1280, 720),
        shell_ownership: ShellOwnershipMode::Disabled,
        ..CompositorConfig::default()
    })
    .expect("spawn headless compositor");

    // 1. Connect observer binding `ext_foreign_toplevel_list_v1`.
    let obs_conn = Connection::from_socket(
        UnixStream::connect(handle.socket_path()).expect("connect observer"),
    )
    .expect("obs conn");
    let mut obs_q = obs_conn.new_event_queue::<ForeignListObserver>();
    let obs_qh = obs_q.handle();
    let _obs_reg = obs_conn.display().get_registry(&obs_qh, ());
    let mut observer = ForeignListObserver::default();
    obs_q.roundtrip(&mut observer).expect("observer registry");
    assert!(
        observer.list.is_some(),
        "unsandboxed observer must bind ext_foreign_toplevel_list_v1"
    );

    // 2. Connect app client and map a toplevel with initial title & app_id.
    let app_conn =
        Connection::from_socket(UnixStream::connect(handle.socket_path()).expect("connect app"))
            .expect("app conn");
    let mut app_q = app_conn.new_event_queue::<DesktopClient>();
    let app_qh = app_q.handle();
    let _app_reg = app_conn.display().get_registry(&app_qh, ());
    let mut app = DesktopClient::default();
    app_q.roundtrip(&mut app).expect("app registry");

    let surf = app
        .compositor
        .as_ref()
        .expect("wl_compositor")
        .create_surface(&app_qh, ());
    let xdg = app
        .wm_base
        .as_ref()
        .expect("xdg_wm_base")
        .get_xdg_surface(&surf, &app_qh, ());
    let toplevel = xdg.get_toplevel(&app_qh, ());
    toplevel.set_title("Initial Editor".to_owned());
    toplevel.set_app_id("org.kylver.Editor".to_owned());
    surf.commit();
    app_q.roundtrip(&mut app).expect("initial commit");
    let _buf = attach_solid_shm(app.shm.as_ref().expect("wl_shm"), &app_qh, &surf, 64, 64);
    app_q.roundtrip(&mut app).expect("attach commit");

    // Observer receives create + identifier + title + app_id + done.
    let dl = Instant::now() + Duration::from_secs(2);
    while Instant::now() < dl {
        obs_q.roundtrip(&mut observer).expect("obs create poll");
        if observer.handles.iter().any(|(_, r)| {
            r.identifier.is_some()
                && r.title.as_deref() == Some("Initial Editor")
                && r.app_id.as_deref() == Some("org.kylver.Editor")
                && r.done_count >= 1
        }) {
            break;
        }
    }
    assert_eq!(observer.handles.len(), 1);
    let initial_done = observer.handles[0].1.done_count;
    assert_eq!(
        observer.handles[0].1.title.as_deref(),
        Some("Initial Editor")
    );
    assert_eq!(
        observer.handles[0].1.app_id.as_deref(),
        Some("org.kylver.Editor")
    );
    assert!(observer.handles[0].1.identifier.is_some());
    assert!(!observer.handles[0].1.closed);

    // 3. Rename both title and app_id -> observer receives updated metadata + fresh `done`.
    toplevel.set_title("Renamed Editor".to_owned());
    toplevel.set_app_id("org.kylver.EditorV2".to_owned());
    surf.commit();
    app_q.roundtrip(&mut app).expect("rename commit");

    let rename_dl = Instant::now() + Duration::from_secs(2);
    while Instant::now() < rename_dl {
        obs_q.roundtrip(&mut observer).expect("obs rename poll");
        let rec = &observer.handles[0].1;
        if rec.title.as_deref() == Some("Renamed Editor")
            && rec.app_id.as_deref() == Some("org.kylver.EditorV2")
            && rec.done_count > initial_done
        {
            break;
        }
    }
    assert_eq!(
        observer.handles[0].1.title.as_deref(),
        Some("Renamed Editor")
    );
    assert_eq!(
        observer.handles[0].1.app_id.as_deref(),
        Some("org.kylver.EditorV2")
    );
    assert!(observer.handles[0].1.done_count > initial_done);

    // 4. Close/destroy toplevel -> observer receives `closed`.
    toplevel.destroy();
    xdg.destroy();
    surf.destroy();
    app_q.roundtrip(&mut app).expect("destroy commit");

    let close_dl = Instant::now() + Duration::from_secs(2);
    while !observer.handles[0].1.closed && Instant::now() < close_dl {
        obs_q.roundtrip(&mut observer).expect("obs close poll");
    }
    assert!(
        observer.handles[0].1.closed,
        "observer must receive ext_foreign_toplevel_handle_v1::closed on window destroy"
    );

    handle.stop().expect("stop headless compositor");
}

// ---------------------------------------------------------------------------
// 5. `wp_presentation_time`, `wp_tearing_control_v1`, and `wp_content_type_v1`
// ---------------------------------------------------------------------------

#[test]
fn wp_presentation_time_tearing_control_and_content_type_wire_round_trips() {
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_inproc_client(Size::new(1920, 1080));
    let qh = queue.handle();

    // --- Part A: `wp_presentation_time` ---
    assert_eq!(
        client.presentation_clock_id,
        Some(CLOCK_MONOTONIC_ID),
        "wp_presentation must advertise CLOCK_MONOTONIC by default"
    );
    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let pres = client.presentation.clone().expect("wp_presentation");
    let tearing_mgr = client
        .tearing_mgr
        .clone()
        .expect("wp_tearing_control_manager_v1");
    let ct_mgr = client
        .content_type_mgr
        .clone()
        .expect("wp_content_type_manager_v1");

    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let _tl = xdg.get_toplevel(&qh, ());
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let win_id = *state.windows.keys().next().expect("window registered");
    let output_id = state.core.focused_output();
    let server_surface = state
        .windows
        .get(&win_id)
        .and_then(|w| w.wl_surface())
        .expect("server wl_surface");

    // Request presentation feedback, commit, collect on compositor, and deliver with Direct
    // Scanout + hardware VBlank metadata.
    let fb_slot = client.feedbacks.len();
    client.feedbacks.push(PresentationRecord::default());
    let _fb1 = pres.feedback(&surf, &qh, fb_slot);
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let batch = PendingPresentationFeedbacks::collect_for_output(
        &state, output_id, None, true, true, false,
    );
    assert_eq!(
        batch.len(),
        1,
        "committed presentation feedback must be drained"
    );
    let ts = Duration::new(1234, 567_890_123);
    let interval = mode_frame_interval(144_000);
    let refresh = compute_presentation_refresh(interval, false);
    let expected_flags = compose_presentation_flags(true, true, false);
    let smithay_out = state
        .primary_output()
        .expect("primary output")
        .wl_output
        .clone();
    batch.deliver_with_flags(&smithay_out, ts, refresh, 42, expected_flags);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let rec1 = &client.feedbacks[fb_slot];
    assert_eq!(rec1.sync_outputs, 1);
    assert!(!rec1.discarded);
    let (sec_hi, sec_lo, nsec, refresh_ns, seq_hi, seq_lo, flags_bits) =
        rec1.presented.expect("presented event must be delivered");
    assert_eq!((u64::from(sec_hi) << 32) | u64::from(sec_lo), 1234);
    assert_eq!(nsec, 567_890_123);
    assert_eq!(
        u64::from(refresh_ns),
        u64::try_from(interval.as_nanos()).expect("interval fits u64")
    );
    assert_eq!((u64::from(seq_hi) << 32) | u64::from(seq_lo), 42);
    assert_eq!(
        flags_bits,
        (server_pres_fb::Kind::HwClock
            | server_pres_fb::Kind::HwCompletion
            | server_pres_fb::Kind::Vsync
            | server_pres_fb::Kind::ZeroCopy)
            .bits()
    );

    // Dropping an undelivered `PendingPresentationFeedbacks` batch emits `discarded`.
    let fb_drop_slot = client.feedbacks.len();
    client.feedbacks.push(PresentationRecord::default());
    let _fb2 = pres.feedback(&surf, &qh, fb_drop_slot);
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let dropped_batch = PendingPresentationFeedbacks::collect_for_output(
        &state, output_id, None, true, false, false,
    );
    assert_eq!(dropped_batch.len(), 1);
    drop(dropped_batch);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert!(
        client.feedbacks[fb_drop_slot].discarded,
        "dropped presentation batch must deliver wp_presentation_feedback::discarded"
    );

    // --- Part B: `wp_content_type_v1` ---
    assert_eq!(surface_content_type(&server_surface), server_ct::Type::None);
    let ct = ct_mgr.get_surface_content_type(&surf, &qh, ());
    ct.set_content_type(wp_content_type_v1::Type::Game);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        surface_content_type(&server_surface),
        server_ct::Type::None,
        "wp_content_type_v1 must be double-buffered until wl_surface::commit"
    );
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(surface_content_type(&server_surface), server_ct::Type::Game);

    state.dispatch(Action::ToggleFullscreen);
    assert_eq!(
        state.active_fullscreen_content_type(output_id),
        server_ct::Type::Game
    );
    ct.set_content_type(wp_content_type_v1::Type::Video);
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        state.active_fullscreen_content_type(output_id),
        server_ct::Type::Video
    );
    ct.destroy();
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(surface_content_type(&server_surface), server_ct::Type::None);

    // --- Part C: `wp_tearing_control_v1` (including `tearing_control_exists` error) ---
    assert_eq!(
        surface_presentation_hint(&server_surface),
        server_tearing::PresentationHint::Vsync
    );
    assert!(!surface_wants_async_flip(&server_surface));

    let tc1 = tearing_mgr.get_tearing_control(&surf, &qh, ());
    tc1.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert!(
        !surface_wants_async_flip(&server_surface),
        "wp_tearing_control_v1 hint must be double-buffered until wl_surface::commit"
    );
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        surface_presentation_hint(&server_surface),
        server_tearing::PresentationHint::Async
    );
    assert!(surface_wants_async_flip(&server_surface));

    // Explicit `set_presentation_hint(Vsync)` is also double-buffered and reverts on commit.
    tc1.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Vsync);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert!(
        surface_wants_async_flip(&server_surface),
        "reverting to Vsync must stay double-buffered until wl_surface::commit"
    );
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        surface_presentation_hint(&server_surface),
        server_tearing::PresentationHint::Vsync
    );
    assert!(!surface_wants_async_flip(&server_surface));

    // Re-enable Async, then destroy + commit reverts cleanly to Vsync, and re-attaching succeeds.
    tc1.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert!(surface_wants_async_flip(&server_surface));

    tc1.destroy();
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert!(!surface_wants_async_flip(&server_surface));

    let tc2 = tearing_mgr.get_tearing_control(&surf, &qh, ());
    tc2.set_presentation_hint(wp_tearing_control_v1::PresentationHint::Async);
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert!(surface_wants_async_flip(&server_surface));
    assert!(conn.protocol_error().is_none());

    // Creating a second `wp_tearing_control_v1` on the same surface raises `tearing_control_exists`.
    let _tc_dup = tearing_mgr.get_tearing_control(&surf, &qh, ());
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let err = conn.protocol_error().expect(
        "duplicate wp_tearing_control_v1 must trigger tearing_control_exists protocol error",
    );
    assert_eq!(
        err.code,
        server_tearing_mgr::Error::TearingControlExists as u32
    );
    assert_eq!(err.object_interface, "wp_tearing_control_manager_v1");
    let _ = tc2.id();
}

// ---------------------------------------------------------------------------
// 7. Issue #78: Child windows (modal & non-modal) open on their parent's
//    workspace & output without stealing focus on the active workspace
// ---------------------------------------------------------------------------

fn find_window_by_title(state: &KylverState, title: &str) -> kylver_core::WindowId {
    state
        .core
        .window_order()
        .iter()
        .copied()
        .find(|&id| state.core.window(id).is_some_and(|w| w.title == title))
        .unwrap_or_else(|| panic!("expected window with title {title:?}"))
}

#[test]
fn child_windows_open_on_parent_workspace_and_preserve_active_workspace_focus() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-child-ws-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;
    state.dispatch(Action::SetTopInset(36));

    let (srv, cli) = UnixStream::pair().expect("pair");
    display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("conn");
    let mut queue = conn.new_event_queue::<DesktopClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut client = DesktopClient::default();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let comp = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

    // 1. Map parent P on workspace 1 at an off-center floating rect so centering on P
    //    is clearly distinguishable from centering on workspace 2's usable area.
    let p_surf = comp.create_surface(&qh, ());
    let p_xdg = wm.get_xdg_surface(&p_surf, &qh, ());
    let p_tl = p_xdg.get_toplevel(&qh, ());
    p_tl.set_title("parent-ws1".to_owned());
    p_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _p_buf = attach_solid_shm(&shm, &qh, &p_surf, 760, 500);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let parent_id = *state.windows.keys().next().expect("parent window");
    let parent_rect = Rect::new(80.0, 70.0, 760.0, 500.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }

    // 2. Switch to workspace 2 and map two windows (W2a, W2b), explicitly focusing the older W2a
    //    so naive fallback to the last window in order cannot mask focus restoration bugs.
    state.dispatch(Action::SwitchWorkspace(2));
    assert_eq!(state.core.active_workspace(), 2);

    let w2a_surf = comp.create_surface(&qh, ());
    let w2a_xdg = wm.get_xdg_surface(&w2a_surf, &qh, ());
    let w2a_tl = w2a_xdg.get_toplevel(&qh, ());
    w2a_tl.set_title("ws2-a".to_owned());
    w2a_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _w2a_buf = attach_solid_shm(&shm, &qh, &w2a_surf, 640, 480);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let w2a_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id)
        .expect("w2a");

    let w2b_surf = comp.create_surface(&qh, ());
    let w2b_xdg = wm.get_xdg_surface(&w2b_surf, &qh, ());
    let w2b_tl = w2b_xdg.get_toplevel(&qh, ());
    w2b_tl.set_title("ws2-b".to_owned());
    w2b_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _w2b_buf = attach_solid_shm(&shm, &qh, &w2b_surf, 640, 480);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let w2b_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id && id != w2a_id)
        .expect("w2b");

    state.dispatch(Action::FocusWindow { id: w2a_id });
    assert_eq!(state.core.focused_window(), Some(w2a_id));
    let w2a_server_surf = state
        .windows
        .get(&w2a_id)
        .and_then(kylver_compositor::xwayland::ManagedWindow::wl_surface)
        .expect("w2a server surface");

    // 3. While workspace 2 is active, client creates modal child M (`set_parent(P)` +
    //    `xdg_dialog_v1::set_modal()`) and non-modal child T (`set_parent(P)` only).
    let m_surf = comp.create_surface(&qh, ());
    let m_xdg = wm.get_xdg_surface(&m_surf, &qh, ());
    let m_tl = m_xdg.get_toplevel(&qh, ());
    m_tl.set_title("modal-child".to_owned());
    m_tl.set_parent(Some(&p_tl));
    let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
    m_dlg.set_modal();
    m_surf.commit();

    let t_surf = comp.create_surface(&qh, ());
    let t_xdg = wm.get_xdg_surface(&t_surf, &qh, ());
    let t_tl = t_xdg.get_toplevel(&qh, ());
    t_tl.set_title("non-modal-child".to_owned());
    t_tl.set_parent(Some(&p_tl));
    t_surf.commit();

    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _m_buf = attach_solid_shm(&shm, &qh, &m_surf, 360, 220);
    let _t_buf = attach_solid_shm(&shm, &qh, &t_surf, 480, 320);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let modal_id = find_window_by_title(&state, "modal-child");
    let non_modal_id = find_window_by_title(&state, "non-modal-child");

    // Both M and T MUST be placed on workspace 1 (parent P's workspace), NOT workspace 2!
    let m_win = state.core.window(modal_id).expect("modal window");
    let t_win = state.core.window(non_modal_id).expect("non-modal window");
    assert_eq!(
        m_win.workspace, 1,
        "modal child M must open on parent's workspace 1, not active workspace 2"
    );
    assert_eq!(
        t_win.workspace, 1,
        "non-modal child T must open on parent's workspace 1, not active workspace 2"
    );
    assert!(m_win.floating, "modal child M must auto-float");
    assert!(
        m_win.urgent,
        "background modal child M must be marked urgent"
    );
    assert!(
        !m_win.activated,
        "background modal child M must not be activated"
    );
    assert!(
        !t_win.activated,
        "background non-modal child T must not be activated"
    );

    // M MUST be centered on P's rect (80, 70, 760, 500) -> center (460, 320), clamped inside
    // workspace 1's usable rect [0..1600, 36..900].
    let m_rect = m_win.floating_rect.expect("modal floating rect");
    let expected_cx = parent_rect.x + parent_rect.width * 0.5;
    let expected_cy = parent_rect.y + parent_rect.height * 0.5;
    let actual_cx = m_rect.x + m_rect.width * 0.5;
    let actual_cy = m_rect.y + m_rect.height * 0.5;
    assert!(
        (actual_cx - expected_cx).abs() <= 1.0 && (actual_cy - expected_cy).abs() <= 1.0,
        "modal M center ({actual_cx}, {actual_cy}) must align with parent P center ({expected_cx}, {expected_cy}), rect={m_rect:?}"
    );
    assert!(m_rect.x >= 0.0 && m_rect.x + m_rect.width <= 1600.0);
    assert!(m_rect.y >= 36.0 && m_rect.y + m_rect.height <= 900.0);

    // Neither M nor T may steal focus on active workspace 2: W2a MUST retain keyboard focus!
    assert_eq!(state.core.active_workspace(), 2);
    assert_eq!(
        state.core.focused_window(),
        Some(w2a_id),
        "W2a on active workspace 2 must keep core focus"
    );
    assert_eq!(
        state.keyboard.current_focus(),
        Some(FocusTarget::Wayland(w2a_server_surf)),
        "W2a on active workspace 2 must keep Wayland keyboard focus"
    );
    assert!(state.core.window(w2a_id).expect("w2a").activated);

    // 4. Reverse order: `set_modal()` BEFORE `set_parent(P)` before first buffer commit must
    //    also relocate to workspace 1, re-center on P, and keep W2a focused.
    let m2_surf = comp.create_surface(&qh, ());
    let m2_xdg = wm.get_xdg_surface(&m2_surf, &qh, ());
    let m2_tl = m2_xdg.get_toplevel(&qh, ());
    m2_tl.set_title("modal-before-parent".to_owned());
    let m2_dlg = wm_dialog.get_xdg_dialog(&m2_tl, &qh, ());
    m2_dlg.set_modal();
    m2_tl.set_parent(Some(&p_tl));
    m2_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _m2_buf = attach_solid_shm(&shm, &qh, &m2_surf, 360, 220);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let modal2_id = find_window_by_title(&state, "modal-before-parent");
    let m2_win = state.core.window(modal2_id).expect("modal2");
    assert_eq!(m2_win.workspace, 1);
    let m2_rect = m2_win.floating_rect.expect("modal2 floating rect");
    let m2_cx = m2_rect.x + m2_rect.width * 0.5;
    let m2_cy = m2_rect.y + m2_rect.height * 0.5;
    assert!(
        (m2_cx - expected_cx).abs() <= 1.0 && (m2_cy - expected_cy).abs() <= 1.0,
        "reverse-order modal M2 center ({m2_cx}, {m2_cy}) must align with parent P center ({expected_cx}, {expected_cy})"
    );
    assert_eq!(state.core.focused_window(), Some(w2a_id));

    // Destroy M2 so only P, M, T remain on workspace 1 for the switch-back check.
    m2_dlg.destroy();
    m2_tl.destroy();
    m2_xdg.destroy();
    m2_surf.destroy();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(state.core.focused_window(), Some(w2a_id));

    // 5. Already-mapped window W2b manually on workspace 2 calling `set_parent(P)` later must
    //    NOT be teleported away from workspace 2!
    w2b_tl.set_parent(Some(&p_tl));
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        state.core.window(w2b_id).expect("w2b").workspace,
        2,
        "already-mapped window must NOT be teleported across workspaces on late set_parent"
    );

    // 6. Switching back to workspace 1 shows P, M, T properly and focuses modal M.
    state.dispatch(Action::SwitchWorkspace(1));
    assert_eq!(state.core.active_workspace(), 1);
    assert_eq!(state.core.window(parent_id).expect("p").workspace, 1);
    assert_eq!(state.core.window(modal_id).expect("m").workspace, 1);
    assert_eq!(state.core.window(non_modal_id).expect("t").workspace, 1);
    assert_eq!(
        state.core.focused_window(),
        Some(modal_id),
        "switching back to workspace 1 should focus modal child M of P"
    );
    assert!(
        !state.core.window(modal_id).expect("m").urgent,
        "focusing modal M upon switching to workspace 1 must clear urgency"
    );

    let _ = (w2a_tl, m_dlg, m_tl, t_tl);
}

#[test]
fn child_windows_open_on_parent_output_and_workspace_in_multi_monitor() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-child-multimon-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;
    state.dispatch(Action::SetTopInset(36));

    let out1 = state.core.focused_output();
    let out2 = state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        focused: false,
        x: 1600,
        y: 0,
        transform: 0,
        physical_width_mm: 530,
        physical_height_mm: 300,
        internal: false,
        make: "Kylver".to_owned(),
        model: "Side-24".to_owned(),
        serial: "HDMI1-0002".to_owned(),
        description: "Kylver Side-24 (HDMI-A-1)".to_owned(),
        mirror_of: None,
        available_modes: vec![OutputModeSummary {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
        }],
        enabled: true,
        active_workspace: 2,
        gamma_controlled: false,
        ..OutputSummary::default()
    });
    assert_ne!(out1, out2);
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out2,
        workspace: 2,
    });
    state.dispatch(Action::FocusOutput { id: out1 });

    let (srv, cli) = UnixStream::pair().expect("pair");
    display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("conn");
    let mut queue = conn.new_event_queue::<DesktopClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut client = DesktopClient::default();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let comp = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

    // Map parent P on output 1 / workspace 1 at (120, 100, 800, 500).
    let p_surf = comp.create_surface(&qh, ());
    let p_xdg = wm.get_xdg_surface(&p_surf, &qh, ());
    let p_tl = p_xdg.get_toplevel(&qh, ());
    p_tl.set_title("out1-parent".to_owned());
    p_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _p_buf = attach_solid_shm(&shm, &qh, &p_surf, 800, 500);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let parent_id = *state.windows.keys().next().expect("parent");
    let parent_rect = Rect::new(120.0, 100.0, 800.0, 500.0);
    state.dispatch(Action::SetFloatingRect {
        id: parent_id,
        rect: parent_rect,
    });
    assert_eq!(state.core.output_for_window(parent_id), Some(out1));
    assert_eq!(state.core.window(parent_id).expect("p").workspace, 1);

    // Focus output 2 (displaying workspace 2) and map W2 on output 2 / workspace 2.
    state.dispatch(Action::FocusOutput { id: out2 });
    assert_eq!(state.core.focused_output(), out2);
    assert_eq!(state.core.active_workspace(), 2);

    let w2_surf = comp.create_surface(&qh, ());
    let w2_xdg = wm.get_xdg_surface(&w2_surf, &qh, ());
    let w2_tl = w2_xdg.get_toplevel(&qh, ());
    w2_tl.set_title("out2-win".to_owned());
    w2_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _w2_buf = attach_solid_shm(&shm, &qh, &w2_surf, 800, 600);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let w2_id = state
        .windows
        .keys()
        .copied()
        .find(|&id| id != parent_id)
        .expect("w2");
    assert_eq!(state.core.output_for_window(w2_id), Some(out2));
    assert_eq!(state.core.focused_window(), Some(w2_id));

    // Create modal child M and non-modal child T of P while output 2 / ws 2 is focused.
    let m_surf = comp.create_surface(&qh, ());
    let m_xdg = wm.get_xdg_surface(&m_surf, &qh, ());
    let m_tl = m_xdg.get_toplevel(&qh, ());
    m_tl.set_title("out1-modal".to_owned());
    m_tl.set_parent(Some(&p_tl));
    let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
    m_dlg.set_modal();
    m_surf.commit();

    let t_surf = comp.create_surface(&qh, ());
    let t_xdg = wm.get_xdg_surface(&t_surf, &qh, ());
    let t_tl = t_xdg.get_toplevel(&qh, ());
    t_tl.set_title("out1-nonmodal".to_owned());
    t_tl.set_parent(Some(&p_tl));
    t_surf.commit();

    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _m_buf = attach_solid_shm(&shm, &qh, &m_surf, 360, 220);
    let _t_buf = attach_solid_shm(&shm, &qh, &t_surf, 480, 320);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let modal_id = find_window_by_title(&state, "out1-modal");
    let non_modal_id = find_window_by_title(&state, "out1-nonmodal");

    // Both children must land on output 1 / workspace 1!
    assert_eq!(state.core.window(modal_id).expect("m").workspace, 1);
    assert_eq!(state.core.output_for_window(modal_id), Some(out1));
    assert_eq!(state.core.window(non_modal_id).expect("t").workspace, 1);
    assert_eq!(state.core.output_for_window(non_modal_id), Some(out1));

    // Modal M must be centered on P inside output 1's usable rect [0..1600, 36..900].
    let m_rect = state
        .core
        .window(modal_id)
        .expect("m")
        .floating_rect
        .expect("m floating rect");
    let expected_cx = parent_rect.x + parent_rect.width * 0.5;
    let expected_cy = parent_rect.y + parent_rect.height * 0.5;
    let actual_cx = m_rect.x + m_rect.width * 0.5;
    let actual_cy = m_rect.y + m_rect.height * 0.5;
    assert!(
        (actual_cx - expected_cx).abs() <= 1.0 && (actual_cy - expected_cy).abs() <= 1.0,
        "multi-monitor modal M center ({actual_cx}, {actual_cy}) must align with parent P center ({expected_cx}, {expected_cy}), rect={m_rect:?}"
    );
    assert!(m_rect.x >= 0.0 && m_rect.x + m_rect.width <= 1600.0);

    // Output 2 and W2 must retain focus (no output hijack!).
    assert_eq!(state.core.focused_output(), out2);
    assert_eq!(state.core.active_workspace(), 2);
    assert_eq!(state.core.focused_window(), Some(w2_id));

    // Even when output 2's workspace is empty (focused == None), creating a modal child of P
    // on output 1 must NOT hijack focused_output away from output 2!
    w2_tl.destroy();
    w2_xdg.destroy();
    w2_surf.destroy();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(state.core.focused_output(), out2);
    assert_eq!(state.core.focused_window(), None);

    let m3_surf = comp.create_surface(&qh, ());
    let m3_xdg = wm.get_xdg_surface(&m3_surf, &qh, ());
    let m3_tl = m3_xdg.get_toplevel(&qh, ());
    m3_tl.set_title("out1-modal-empty-out2".to_owned());
    m3_tl.set_parent(Some(&p_tl));
    let m3_dlg = wm_dialog.get_xdg_dialog(&m3_tl, &qh, ());
    m3_dlg.set_modal();
    m3_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let modal3_id = find_window_by_title(&state, "out1-modal-empty-out2");
    assert_eq!(state.core.window(modal3_id).expect("m3").workspace, 1);
    assert_eq!(state.core.output_for_window(modal3_id), Some(out1));
    assert_eq!(
        state.core.focused_output(),
        out2,
        "modal on output 1 must not hijack focused_output from empty output 2"
    );
    assert_eq!(state.core.focused_window(), None);

    let _ = (m_dlg, m_tl, t_tl, m3_dlg, m3_tl);
}

#[test]
fn child_window_on_inactive_parent_workspace_preserves_active_fullscreen_and_lock_guard() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-child-fs-preserve-test".to_owned(),
        Size::new(1600, 900),
        false,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;
    state.dispatch(Action::SetTopInset(36));

    let (srv, cli) = UnixStream::pair().expect("pair");
    display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("conn");
    let mut queue = conn.new_event_queue::<DesktopClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut client = DesktopClient::default();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let comp = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

    // 1. Map parent P on workspace 1.
    let p_surf = comp.create_surface(&qh, ());
    let p_xdg = wm.get_xdg_surface(&p_surf, &qh, ());
    let p_tl = p_xdg.get_toplevel(&qh, ());
    p_tl.set_title("parent-ws1".to_owned());
    p_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _p_buf = attach_solid_shm(&shm, &qh, &p_surf, 800, 600);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let parent_id = find_window_by_title(&state, "parent-ws1");

    // 2. Switch to workspace 2 and fullscreen W2.
    state.dispatch(Action::SwitchWorkspace(2));
    let w2_surf = comp.create_surface(&qh, ());
    let w2_xdg = wm.get_xdg_surface(&w2_surf, &qh, ());
    let w2_tl = w2_xdg.get_toplevel(&qh, ());
    w2_tl.set_title("ws2-fullscreen".to_owned());
    w2_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _w2_buf = attach_solid_shm(&shm, &qh, &w2_surf, 1600, 900);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let w2_id = find_window_by_title(&state, "ws2-fullscreen");
    state.dispatch(Action::SetFullscreen {
        id: w2_id,
        fullscreen: true,
    });
    assert!(state.core.window(w2_id).expect("w2").fullscreen);
    assert_eq!(state.core.focused_window(), Some(w2_id));
    assert_eq!(state.core.last_fullscreen_focus(2), Some(w2_id));

    // 3. Create both a modal child M and a non-modal child T of ws1 parent P in a single burst
    //    (creating both toplevels BEFORE calling set_parent on either!).
    let m_surf = comp.create_surface(&qh, ());
    let m_xdg = wm.get_xdg_surface(&m_surf, &qh, ());
    let m_tl = m_xdg.get_toplevel(&qh, ());
    m_tl.set_title("ws1-modal-bg".to_owned());

    let t_surf = comp.create_surface(&qh, ());
    let t_xdg = wm.get_xdg_surface(&t_surf, &qh, ());
    let t_tl = t_xdg.get_toplevel(&qh, ());
    t_tl.set_title("ws1-nonmodal-bg".to_owned());

    m_tl.set_parent(Some(&p_tl));
    let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
    m_dlg.set_modal();
    m_surf.commit();

    t_tl.set_parent(Some(&p_tl));
    t_surf.commit();

    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _m_buf = attach_solid_shm(&shm, &qh, &m_surf, 360, 220);
    let _t_buf = attach_solid_shm(&shm, &qh, &t_surf, 480, 320);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let m_id = find_window_by_title(&state, "ws1-modal-bg");
    let t_id = find_window_by_title(&state, "ws1-nonmodal-bg");
    assert_eq!(state.core.window(m_id).expect("m").workspace, 1);
    assert_eq!(state.core.window(t_id).expect("t").workspace, 1);

    // W2 on active workspace 2 MUST remain fullscreen and focused at FULLSCREEN_Z!
    let w2 = state.core.window(w2_id).expect("w2");
    assert!(
        w2.fullscreen,
        "fullscreen window on active workspace 2 must stay fullscreen when a workspace 1 child opens"
    );
    assert_eq!(state.core.focused_window(), Some(w2_id));
    assert_eq!(state.core.last_fullscreen_focus(2), Some(w2_id));
    assert_eq!(w2.desired_pose.z_index, 500);
    assert_eq!(state.core.window(parent_id).expect("p").workspace, 1);

    // 4. While session-locked, a blocked MoveWindowsToWorkspace on an unmapped child must NOT
    //    drop its pending placement before set_parent arrives.
    state.dispatch(Action::LockSession);
    let lock_surf = comp.create_surface(&qh, ());
    let lock_xdg = wm.get_xdg_surface(&lock_surf, &qh, ());
    let lock_tl = lock_xdg.get_toplevel(&qh, ());
    lock_tl.set_title("locked-child".to_owned());
    lock_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let lock_child_id = find_window_by_title(&state, "locked-child");
    state.dispatch(Action::MoveWindowsToWorkspace {
        windows: vec![lock_child_id],
        workspace: 3,
    });
    assert_eq!(
        state
            .core
            .window(lock_child_id)
            .expect("lock_child")
            .workspace,
        2,
        "MoveWindowsToWorkspace is a blocked no-op while session-locked"
    );

    lock_tl.set_parent(Some(&p_tl));
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        state
            .core
            .window(lock_child_id)
            .expect("lock_child")
            .workspace,
        1,
        "blocked MoveWindowsToWorkspace while locked must not prevent set_parent relocation to ws 1"
    );
    assert_eq!(state.core.focused_window(), None);

    let _ = (w2_tl, m_dlg, m_tl, t_tl, lock_tl);
}

fn settle_reconciler(state: &mut KylverState) {
    for _ in 0..180 {
        if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
            break;
        }
    }
}

#[test]
fn maximized_window_child_dialogs_new_windows_and_focus_cycling_stay_visible() {
    let layouts_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../layouts");

    for layout_id in ["kylver.dwindle", "kylver.master", "kylver.scroll"] {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            format!("wayland-max-vis-{layout_id}"),
            Size::new(1600, 900),
            false,
            Some(&layouts_root),
            None,
            Some(layout_id),
        )
        .expect("KylverState");
        state.headless_mode = true;
        assert_eq!(state.core.active_layout_id(), layout_id);

        let (srv, cli) = UnixStream::pair().expect("pair");
        display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli).expect("conn");
        let mut queue = conn.new_event_queue::<DesktopClient>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = DesktopClient::default();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );

        let comp = client.compositor.clone().expect("wl_compositor");
        let shm = client.shm.clone().expect("wl_shm");
        let wm = client.wm_base.clone().expect("xdg_wm_base");
        let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

        // 1. Map window A and `set_maximized` it.
        let a_surf = comp.create_surface(&qh, ());
        let a_xdg = wm.get_xdg_surface(&a_surf, &qh, ());
        let a_tl = a_xdg.get_toplevel(&qh, ());
        a_tl.set_title("win-a".to_owned());
        a_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let _a_buf = attach_solid_shm(&shm, &qh, &a_surf, 800, 600);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let a_id = find_window_by_title(&state, "win-a");

        a_tl.set_maximized();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        settle_reconciler(&mut state);
        assert!(state.core.window(a_id).expect("a").maximized, "{layout_id}");
        assert_eq!(
            state.visual_pose(a_id).expect("a pose").rect,
            Rect::new(0.0, 0.0, 1600.0, 900.0),
            "{layout_id}"
        );

        // 2. Map non-modal child B with `set_parent(A)` (400x200).
        //    B must take focus, A must unmaximize, and clicking B's center must hit B (not A!).
        let b_surf = comp.create_surface(&qh, ());
        let b_xdg = wm.get_xdg_surface(&b_surf, &qh, ());
        let b_tl = b_xdg.get_toplevel(&qh, ());
        b_tl.set_title("child-b".to_owned());
        b_tl.set_parent(Some(&a_tl));
        b_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let _b_buf = attach_solid_shm(&shm, &qh, &b_surf, 400, 200);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        settle_reconciler(&mut state);
        let b_id = find_window_by_title(&state, "child-b");
        assert_eq!(state.core.focused_window(), Some(b_id), "{layout_id}");
        assert!(
            !state.core.window(a_id).expect("a").maximized,
            "{layout_id}: mapping non-modal child B must unmaximize parent A"
        );
        let b_rect = state.visual_pose(b_id).expect("b pose").rect;
        let b_cx = f64::from(b_rect.x + b_rect.width * 0.5);
        let b_cy = f64::from(b_rect.y + b_rect.height * 0.5);
        state.apply_pointer_motion((b_cx, b_cy).into(), 100);
        state.apply_pointer_button(0x110, ButtonState::Pressed, 101);
        state.apply_pointer_button(0x110, ButtonState::Released, 102);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state.core.focused_window(),
            Some(b_id),
            "{layout_id}: clicking non-modal child B center ({b_cx}, {b_cy}) must keep focus on B, not buried under A"
        );

        // 3. Re-maximize A, then map plain new window C -> C must be visible and clickable.
        a_tl.set_maximized();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        settle_reconciler(&mut state);
        assert!(state.core.window(a_id).expect("a").maximized, "{layout_id}");

        let c_surf = comp.create_surface(&qh, ());
        let c_xdg = wm.get_xdg_surface(&c_surf, &qh, ());
        let c_tl = c_xdg.get_toplevel(&qh, ());
        c_tl.set_title("plain-c".to_owned());
        c_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let _c_buf = attach_solid_shm(&shm, &qh, &c_surf, 500, 300);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        settle_reconciler(&mut state);
        let c_id = find_window_by_title(&state, "plain-c");
        assert_eq!(state.core.focused_window(), Some(c_id), "{layout_id}");
        assert!(
            !state.core.window(a_id).expect("a").maximized,
            "{layout_id}: mapping plain window C must unmaximize A"
        );
        let c_rect = state.visual_pose(c_id).expect("c pose").rect;
        let c_cx = f64::from(c_rect.x + c_rect.width * 0.5);
        let c_cy = f64::from(c_rect.y + c_rect.height * 0.5);
        state.apply_pointer_motion((c_cx, c_cy).into(), 200);
        state.apply_pointer_button(0x110, ButtonState::Pressed, 201);
        state.apply_pointer_button(0x110, ButtonState::Released, 202);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state.core.focused_window(),
            Some(c_id),
            "{layout_id}: clicking plain new window C center must hit C"
        );

        // 4. Re-maximize A, then FocusNext -> A unmaximizes and newly focused window is clickable.
        a_tl.set_maximized();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        settle_reconciler(&mut state);
        assert!(state.core.window(a_id).expect("a").maximized, "{layout_id}");

        state.dispatch(Action::FocusNext);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        settle_reconciler(&mut state);
        let cycled_id = state.core.focused_window().expect("cycled focus");
        assert_ne!(cycled_id, a_id, "{layout_id}");
        assert!(
            !state.core.window(a_id).expect("a").maximized,
            "{layout_id}: FocusNext from maximized A must unmaximize A"
        );
        let cyc_rect = state.visual_pose(cycled_id).expect("cycled pose").rect;
        let cyc_cx = f64::from(cyc_rect.x + cyc_rect.width * 0.5);
        let cyc_cy = f64::from(cyc_rect.y + cyc_rect.height * 0.5);
        state.apply_pointer_motion((cyc_cx, cyc_cy).into(), 300);
        state.apply_pointer_button(0x110, ButtonState::Pressed, 301);
        state.apply_pointer_button(0x110, ButtonState::Released, 302);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state.core.focused_window(),
            Some(cycled_id),
            "{layout_id}: clicking FocusNext target center must hit it"
        );

        // 5. Re-maximize A, then open a modal child M (`set_parent(A)` + `set_modal()`).
        //    A MUST stay maximized underneath while M floats visibly centered above A!
        a_tl.set_maximized();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        settle_reconciler(&mut state);
        assert!(state.core.window(a_id).expect("a").maximized, "{layout_id}");

        let m_surf = comp.create_surface(&qh, ());
        let m_xdg = wm.get_xdg_surface(&m_surf, &qh, ());
        let m_tl = m_xdg.get_toplevel(&qh, ());
        m_tl.set_title("modal-m".to_owned());
        m_tl.set_parent(Some(&a_tl));
        let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
        m_dlg.set_modal();
        m_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let _m_buf = attach_solid_shm(&shm, &qh, &m_surf, 400, 240);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        settle_reconciler(&mut state);

        let m_id = find_window_by_title(&state, "modal-m");
        assert_eq!(state.core.focused_window(), Some(m_id), "{layout_id}");
        assert!(
            state.core.window(m_id).expect("m").floating,
            "{layout_id}: modal child M must auto-float"
        );
        assert!(
            state.core.window(a_id).expect("a").maximized,
            "{layout_id}: modal child M must NOT needlessly unmaximize parent A"
        );
        let a_pose = state.visual_pose(a_id).expect("a pose");
        let m_pose = state.visual_pose(m_id).expect("m pose");
        assert!(
            m_pose.z_index > a_pose.z_index,
            "{layout_id}: modal z ({}) must be strictly above maximized parent z ({})",
            m_pose.z_index,
            a_pose.z_index
        );
        let m_cx = f64::from(m_pose.rect.x + m_pose.rect.width * 0.5);
        let m_cy = f64::from(m_pose.rect.y + m_pose.rect.height * 0.5);
        state.apply_pointer_motion((m_cx, m_cy).into(), 400);
        state.apply_pointer_button(0x110, ButtonState::Pressed, 401);
        state.apply_pointer_button(0x110, ButtonState::Released, 402);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state.core.focused_window(),
            Some(m_id),
            "{layout_id}: clicking modal M over maximized A must focus M"
        );

        // Destroying modal M restores focus to parent A while A stays maximized!
        m_dlg.destroy();
        m_tl.destroy();
        m_xdg.destroy();
        m_surf.destroy();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(state.core.focused_window(), Some(a_id), "{layout_id}");
        assert!(
            state.core.window(a_id).expect("a").maximized,
            "{layout_id}: parent A must stay maximized after modal M closes"
        );

        let _ = (a_tl, b_tl, c_tl);
    }
}

#[test]
fn background_child_preserves_active_workspace_maximized_window() {
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_inproc_client(Size::new(1600, 900));
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

    // 1. Map parent P on workspace 1.
    let p_surf = comp.create_surface(&qh, ());
    let p_xdg = wm.get_xdg_surface(&p_surf, &qh, ());
    let p_tl = p_xdg.get_toplevel(&qh, ());
    p_tl.set_title("ws1-parent".to_owned());
    p_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _p_buf = attach_solid_shm(&shm, &qh, &p_surf, 800, 500);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let parent_id = find_window_by_title(&state, "ws1-parent");

    // 2. Switch to workspace 2, map W2, and maximize W2.
    state.dispatch(Action::SwitchWorkspace(2));
    let w2_surf = comp.create_surface(&qh, ());
    let w2_xdg = wm.get_xdg_surface(&w2_surf, &qh, ());
    let w2_tl = w2_xdg.get_toplevel(&qh, ());
    w2_tl.set_title("ws2-maximized".to_owned());
    w2_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _w2_buf = attach_solid_shm(&shm, &qh, &w2_surf, 1600, 900);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let w2_id = find_window_by_title(&state, "ws2-maximized");
    w2_tl.set_maximized();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert!(state.core.window(w2_id).expect("w2").maximized);
    assert_eq!(state.core.focused_window(), Some(w2_id));
    assert_eq!(state.core.last_maximized_focus(2), Some(w2_id));

    // 3. Create non-modal child T and modal child M of ws1 parent P in a burst while ws2 is active.
    let t_surf = comp.create_surface(&qh, ());
    let t_xdg = wm.get_xdg_surface(&t_surf, &qh, ());
    let t_tl = t_xdg.get_toplevel(&qh, ());
    t_tl.set_title("ws1-nonmodal".to_owned());

    let m_surf = comp.create_surface(&qh, ());
    let m_xdg = wm.get_xdg_surface(&m_surf, &qh, ());
    let m_tl = m_xdg.get_toplevel(&qh, ());
    m_tl.set_title("ws1-modal".to_owned());

    t_tl.set_parent(Some(&p_tl));
    t_surf.commit();

    // Reverse order for M: `set_modal()` BEFORE `set_parent(P)`.
    let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
    m_dlg.set_modal();
    m_tl.set_parent(Some(&p_tl));
    m_surf.commit();

    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _t_buf = attach_solid_shm(&shm, &qh, &t_surf, 400, 250);
    let _m_buf = attach_solid_shm(&shm, &qh, &m_surf, 360, 220);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let t_id = find_window_by_title(&state, "ws1-nonmodal");
    let m_id = find_window_by_title(&state, "ws1-modal");
    assert_eq!(state.core.window(t_id).expect("t").workspace, 1);
    assert_eq!(state.core.window(m_id).expect("m").workspace, 1);
    assert_eq!(state.core.window(parent_id).expect("p").workspace, 1);

    // W2 on active workspace 2 MUST remain maximized and focused!
    let w2 = state.core.window(w2_id).expect("w2");
    assert!(
        w2.maximized,
        "maximized window on active workspace 2 must stay maximized when a workspace 1 child opens"
    );
    assert_eq!(state.core.focused_window(), Some(w2_id));
    assert_eq!(state.core.last_maximized_focus(2), Some(w2_id));

    let _ = (p_tl, w2_tl, t_tl, m_dlg, m_tl);
}

#[test]
fn interactive_resize_enforces_xdg_toplevel_min_and_max_size() {
    use kylver_core::ResizeEdges;

    let (mut display, mut state, conn, mut queue, mut client) =
        setup_inproc_client(Size::new(1600, 900));
    state.dispatch(Action::SetWorkspaceLayout("kylver.floating".to_owned()));
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("wl_compositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm = client.wm_base.clone().expect("xdg_wm_base");

    // 1. Fixed-size window (`min == max == 250x250`): cannot be dragged smaller and receives no
    //    bogus configure below 250x250.
    let f_surf = comp.create_surface(&qh, ());
    let f_xdg = wm.get_xdg_surface(&f_surf, &qh, ());
    let f_tl = f_xdg.get_toplevel(&qh, ());
    f_tl.set_title("fixed-250".to_owned());
    f_tl.set_min_size(250, 250);
    f_tl.set_max_size(250, 250);
    f_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _f_buf = attach_solid_shm(&shm, &qh, &f_surf, 250, 250);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let fixed_id = find_window_by_title(&state, "fixed-250");
    let fixed_insets = kylver_compositor::ssd_input::desired_window_content_insets(
        &state,
        fixed_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let expected_fixed_w = 250.0 + fixed_insets.left + fixed_insets.right;
    let expected_fixed_h = 250.0 + fixed_insets.top + fixed_insets.bottom;
    let fixed_before = state
        .core
        .window(fixed_id)
        .expect("fixed")
        .desired_pose
        .rect;
    assert_eq!(fixed_before.width, expected_fixed_w);
    assert_eq!(fixed_before.height, expected_fixed_h);

    let f_obj = wayland_client::Proxy::id(&f_tl);
    client
        .configure_sizes_by_toplevel
        .entry(f_obj.clone())
        .or_default()
        .clear();

    let br_x = fixed_before.x + fixed_before.width;
    let br_y = fixed_before.y + fixed_before.height;
    state.dispatch(Action::BeginResize {
        window: fixed_id,
        pointer: (br_x, br_y),
        edges: Some(ResizeEdges {
            left: false,
            right: true,
            top: false,
            bottom: true,
        }),
    });
    state.dispatch(Action::UpdateGrab {
        pointer: (br_x - 150.0, br_y - 120.0),
    });
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let fixed_during = state
        .core
        .window(fixed_id)
        .expect("fixed")
        .desired_pose
        .rect;
    assert_eq!(fixed_during.width, expected_fixed_w);
    assert_eq!(fixed_during.height, expected_fixed_h);
    state.dispatch(Action::EndGrab);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    for &(cw, ch) in client
        .configure_sizes_by_toplevel
        .get(&f_obj)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        assert_eq!(
            (cw, ch),
            (250, 250),
            "fixed-size window must never get a configure other than 250x250"
        );
    }

    // Floating keyboard resize must also leave fixed-size window unchanged.
    state.dispatch(Action::ResizeFocused {
        dx: -64.0,
        dy: -64.0,
    });
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let fixed_after_kb = state
        .core
        .window(fixed_id)
        .expect("fixed")
        .desired_pose
        .rect;
    assert_eq!(fixed_after_kb.width, expected_fixed_w);
    assert_eq!(fixed_after_kb.height, expected_fixed_h);

    // 2. Min-size window (`set_min_size(500, 400)`, no max): drag bottom-right (-800, -450)
    //    must clamp frame to 500x400 + SSD insets and configure to 500x400.
    let m_surf = comp.create_surface(&qh, ());
    let m_xdg = wm.get_xdg_surface(&m_surf, &qh, ());
    let m_tl = m_xdg.get_toplevel(&qh, ());
    m_tl.set_title("min-500x400".to_owned());
    m_tl.set_min_size(500, 400);
    m_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let m_obj = wayland_client::Proxy::id(&m_tl);
    let initial_cfg = *client
        .configure_sizes_by_toplevel
        .get(&m_obj)
        .and_then(|v| v.last())
        .expect("initial configure for min-500x400");
    let _m_buf = attach_solid_shm(
        &shm,
        &qh,
        &m_surf,
        initial_cfg.0.max(500),
        initial_cfg.1.max(400),
    );
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let min_id = find_window_by_title(&state, "min-500x400");
    let min_insets = kylver_compositor::ssd_input::desired_window_content_insets(
        &state,
        min_id,
        kylver_ssd::SsdNegotiationPolicy::default(),
    );
    let min_before = state.core.window(min_id).expect("min").desired_pose.rect;
    client
        .configure_sizes_by_toplevel
        .entry(m_obj.clone())
        .or_default()
        .clear();

    let mbr_x = min_before.x + min_before.width;
    let mbr_y = min_before.y + min_before.height;
    state.dispatch(Action::BeginResize {
        window: min_id,
        pointer: (mbr_x, mbr_y),
        edges: Some(ResizeEdges {
            left: false,
            right: true,
            top: false,
            bottom: true,
        }),
    });
    state.dispatch(Action::UpdateGrab {
        pointer: (mbr_x - 800.0, mbr_y - 450.0),
    });
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let min_during = state.core.window(min_id).expect("min").desired_pose.rect;
    assert_eq!(min_during.width, 500.0 + min_insets.left + min_insets.right);
    assert_eq!(
        min_during.height,
        400.0 + min_insets.top + min_insets.bottom
    );
    state.dispatch(Action::EndGrab);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let min_after = state.core.window(min_id).expect("min").desired_pose.rect;
    assert_eq!(min_after.width, 500.0 + min_insets.left + min_insets.right);
    assert_eq!(min_after.height, 400.0 + min_insets.top + min_insets.bottom);
    let min_cfgs = client
        .configure_sizes_by_toplevel
        .get(&m_obj)
        .expect("min configures");
    assert!(!min_cfgs.is_empty());
    for &(cw, ch) in min_cfgs {
        assert!(
            cw >= 500 && ch >= 400,
            "configure {cw}x{ch} went below min_size 500x400"
        );
    }
    assert_eq!(*min_cfgs.last().expect("last"), (500, 400));

    // 3. Bounded window (`min 500x400`, `max 700x550`) dragged from top-left: must clamp both
    //    min and max AND keep the anchored bottom-right edge fixed (no window slide/drift).
    m_tl.set_max_size(700, 550);
    m_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    state.dispatch(Action::SetFloatingRect {
        id: min_id,
        rect: Rect::new(
            200.0,
            150.0,
            600.0 + min_insets.left + min_insets.right,
            480.0 + min_insets.top + min_insets.bottom,
        ),
    });
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let tl_start = state
        .core
        .window(min_id)
        .expect("bounded")
        .desired_pose
        .rect;
    let anchor_r = tl_start.x + tl_start.width;
    let anchor_b = tl_start.y + tl_start.height;
    client
        .configure_sizes_by_toplevel
        .entry(m_obj.clone())
        .or_default()
        .clear();

    state.dispatch(Action::BeginResize {
        window: min_id,
        pointer: (tl_start.x, tl_start.y),
        edges: Some(ResizeEdges {
            left: true,
            right: false,
            top: true,
            bottom: false,
        }),
    });
    // Shrink past min via top-left edge.
    state.dispatch(Action::UpdateGrab {
        pointer: (tl_start.x + 400.0, tl_start.y + 400.0),
    });
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let tl_min = state
        .core
        .window(min_id)
        .expect("bounded")
        .desired_pose
        .rect;
    assert_eq!(tl_min.width, 500.0 + min_insets.left + min_insets.right);
    assert_eq!(tl_min.height, 400.0 + min_insets.top + min_insets.bottom);
    assert!((tl_min.x + tl_min.width - anchor_r).abs() < 0.01);
    assert!((tl_min.y + tl_min.height - anchor_b).abs() < 0.01);

    // Grow past max via top-left edge.
    state.dispatch(Action::UpdateGrab {
        pointer: (tl_start.x - 400.0, tl_start.y - 400.0),
    });
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let tl_max = state
        .core
        .window(min_id)
        .expect("bounded")
        .desired_pose
        .rect;
    assert_eq!(tl_max.width, 700.0 + min_insets.left + min_insets.right);
    assert_eq!(tl_max.height, 550.0 + min_insets.top + min_insets.bottom);
    assert!((tl_max.x + tl_max.width - anchor_r).abs() < 0.01);
    assert!((tl_max.y + tl_max.height - anchor_b).abs() < 0.01);
    state.dispatch(Action::EndGrab);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    for &(cw, ch) in client
        .configure_sizes_by_toplevel
        .get(&m_obj)
        .expect("bounded configures")
    {
        assert!(
            (500..=700).contains(&cw) && (400..=550).contains(&ch),
            "bounded configure {cw}x{ch} outside [500..=700] x [400..=550]"
        );
    }

    let _ = (f_tl, m_tl);
}

#[test]
fn keyboard_resize_enforces_xdg_toplevel_min_size_across_tiled_layouts() {
    for layout_id in ["kylver.dwindle", "kylver.master", "kylver.scroll"] {
        let (mut display, mut state, conn, mut queue, mut client) =
            setup_inproc_client(Size::new(1600, 900));
        state.dispatch(Action::SetWorkspaceLayout(layout_id.to_owned()));
        let qh = queue.handle();
        let comp = client.compositor.clone().expect("wl_compositor");
        let shm = client.shm.clone().expect("wl_shm");
        let wm = client.wm_base.clone().expect("xdg_wm_base");

        let w1_surf = comp.create_surface(&qh, ());
        let w1_xdg = wm.get_xdg_surface(&w1_surf, &qh, ());
        let w1_tl = w1_xdg.get_toplevel(&qh, ());
        w1_tl.set_title("tiled-w1".to_owned());
        w1_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let _w1_buf = attach_solid_shm(&shm, &qh, &w1_surf, 700, 800);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );

        let w2_surf = comp.create_surface(&qh, ());
        let w2_xdg = wm.get_xdg_surface(&w2_surf, &qh, ());
        let w2_tl = w2_xdg.get_toplevel(&qh, ());
        w2_tl.set_title("tiled-w2".to_owned());
        w2_tl.set_min_size(700, 600);
        w2_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let _w2_buf = attach_solid_shm(&shm, &qh, &w2_surf, 700, 800);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );

        let w2_id = find_window_by_title(&state, "tiled-w2");
        assert_eq!(
            state.core.focused_window(),
            Some(w2_id),
            "{layout_id}: W2 must be focused"
        );
        let w2_obj = wayland_client::Proxy::id(&w2_tl);
        client
            .configure_sizes_by_toplevel
            .entry(w2_obj.clone())
            .or_default()
            .clear();

        let steps = [
            (-64.0, 0.0, 10usize),
            (64.0, 0.0, 10usize),
            (0.0, -64.0, 5usize),
            (0.0, 64.0, 5usize),
        ];
        for (dx, dy, count) in steps {
            for step in 0..count {
                state.dispatch(Action::ResizeFocused { dx, dy });
                pump_desktop(
                    &mut display,
                    &mut state,
                    &mut [(&conn, &mut queue, &mut client)],
                );
                let insets = kylver_compositor::ssd_input::desired_window_content_insets(
                    &state,
                    w2_id,
                    kylver_ssd::SsdNegotiationPolicy::default(),
                );
                let pose = state.core.window(w2_id).expect("w2").desired_pose.rect;
                let min_outer_w = 700.0 + insets.left + insets.right;
                let min_outer_h = 600.0 + insets.top + insets.bottom;
                assert!(
                    pose.width >= min_outer_w - 0.5,
                    "{layout_id} step ({dx},{dy})#{step}: W2 pose width {} dropped below min outer {min_outer_w}",
                    pose.width
                );
                assert!(
                    pose.height >= min_outer_h - 0.5,
                    "{layout_id} step ({dx},{dy})#{step}: W2 pose height {} dropped below min outer {min_outer_h}",
                    pose.height
                );
                if let Some(&(cw, ch)) = client
                    .configure_sizes_by_toplevel
                    .get(&w2_obj)
                    .and_then(|v| v.last())
                {
                    assert!(
                        cw >= 700,
                        "{layout_id} step ({dx},{dy})#{step}: W2 configure width {cw} dropped below min_size 700"
                    );
                    assert!(
                        ch >= 600,
                        "{layout_id} step ({dx},{dy})#{step}: W2 configure height {ch} dropped below min_size 600"
                    );
                }
            }
        }

        // Verify ALL recorded configures for W2 respected 700x600.
        for &(cw, ch) in client
            .configure_sizes_by_toplevel
            .get(&w2_obj)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            assert!(
                cw >= 700 && ch >= 600,
                "{layout_id}: recorded configure {cw}x{ch} violated min_size 700x600"
            );
        }

        let _ = (w1_tl, w2_tl);
    }
}

#[test]
fn xdg_toplevel_null_buffer_unmap_reflows_layout_moves_focus_and_cleanly_remaps() {
    use kylver_compositor::ssd_input::build_ssd_window_spec;
    use smithay::wayland::seat::WaylandFocus;

    for layout_id in ["kylver.dwindle", "kylver.master", "kylver.scroll"] {
        let (mut display, mut state, conn, mut queue, mut client) =
            setup_inproc_client(Size::new(1600, 900));
        state.dispatch(Action::SetWorkspaceLayout(layout_id.to_owned()));

        let qh = queue.handle();
        let comp = client.compositor.clone().expect("wl_compositor");
        let wm = client.wm_base.clone().expect("xdg_wm_base");
        let shm = client.shm.clone().expect("wl_shm");

        // Map W1.
        let w1_surf = comp.create_surface(&qh, ());
        let w1_xdg = wm.get_xdg_surface(&w1_surf, &qh, ());
        let w1_tl = w1_xdg.get_toplevel(&qh, ());
        w1_tl.set_title("unmap-w1".to_owned());
        w1_tl.set_app_id("org.kylver.unmap.w1".to_owned());
        w1_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let _w1_buf = attach_solid_shm(&shm, &qh, &w1_surf, 700, 800);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );

        // Map W2 with metadata & min_size hints; W2 receives focus.
        let w2_surf = comp.create_surface(&qh, ());
        let w2_xdg = wm.get_xdg_surface(&w2_surf, &qh, ());
        let w2_tl = w2_xdg.get_toplevel(&qh, ());
        w2_tl.set_title("unmap-w2".to_owned());
        w2_tl.set_app_id("org.kylver.unmap.w2".to_owned());
        w2_tl.set_min_size(320, 240);
        w2_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let _w2_buf1 = attach_solid_shm(&shm, &qh, &w2_surf, 700, 800);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        let w1_id = find_window_by_title(&state, "unmap-w1");
        let w2_id = find_window_by_title(&state, "unmap-w2");
        let w1_wl = state
            .windows
            .get(&w1_id)
            .and_then(|w| w.wl_surface())
            .expect("w1 wl_surface");
        let w2_wl = state
            .windows
            .get(&w2_id)
            .and_then(|w| w.wl_surface())
            .expect("w2 wl_surface");

        assert_eq!(state.windows.len(), 2, "{layout_id}: both W1 and W2 mapped");
        assert_eq!(
            state.core.focused_window(),
            Some(w2_id),
            "{layout_id}: W2 must be focused before unmap"
        );
        assert_eq!(
            state
                .keyboard
                .current_focus()
                .and_then(|f| f.wl_surface().map(|s| s.into_owned())),
            Some(w2_wl.clone()),
            "{layout_id}: keyboard focus must be on W2 before unmap"
        );
        assert!(
            build_ssd_window_spec(&state, w2_id, None).is_some(),
            "{layout_id}: W2 must have an SSD spec before unmap"
        );
        assert!(state.foreign_toplevels.contains(w2_id));
        let w1_rect_before = state.core.window(w1_id).expect("w1").desired_pose.rect;

        // Unmap W2 by attaching a null buffer and committing (without destroying role object).
        w2_surf.attach(None, 0, 0);
        w2_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        assert_eq!(
            state.windows.len(),
            1,
            "{layout_id}: W2 must be unmanaged after null-buffer commit"
        );
        assert!(!state.windows.contains_key(&w2_id));
        assert!(state.core.window(w2_id).is_none());
        assert!(
            !state.foreign_toplevels.contains(w2_id),
            "{layout_id}: foreign toplevel handle for unmapped W2 must be removed"
        );
        assert_eq!(
            state.core.focused_window(),
            Some(w1_id),
            "{layout_id}: focus must move to W1 after W2 unmaps"
        );
        assert_eq!(
            state
                .keyboard
                .current_focus()
                .and_then(|f| f.wl_surface().map(|s| s.into_owned())),
            Some(w1_wl.clone()),
            "{layout_id}: keyboard focus must move to W1 after W2 unmaps"
        );
        let visible_ids: Vec<_> = state
            .reconciler
            .visible_windows(&state.core)
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(
            visible_ids,
            vec![w1_id],
            "{layout_id}: reconciler visible list must contain only W1"
        );
        assert!(
            build_ssd_window_spec(&state, w2_id, None).is_none(),
            "{layout_id}: unmapped W2 must have no SSD spec"
        );
        let w1_rect_after = state.core.window(w1_id).expect("w1").desired_pose.rect;
        if layout_id != "kylver.scroll" {
            assert!(
                w1_rect_after.width > w1_rect_before.width + 100.0,
                "{layout_id}: W1 must reflow to fill space freed by W2 (before={}, after={})",
                w1_rect_before.width,
                w1_rect_after.width
            );
        }

        // A redundant null-buffer commit while already unmapped must be a harmless no-op.
        w2_surf.attach(None, 0, 0);
        w2_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(state.windows.len(), 1);
        assert_eq!(state.core.focused_window(), Some(w1_id));

        // Remap W2 via the standard xdg-shell sequence:
        // 1) Initial empty commit -> fresh configure (auto-acked by DesktopClient)
        let configures_before_remap = client.configure_count;
        w2_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert!(
            client.configure_count > configures_before_remap,
            "{layout_id}: remapping W2 via initial commit must deliver a fresh configure"
        );
        assert_eq!(
            state.windows.len(),
            1,
            "{layout_id}: W2 must stay out of layout until it commits a non-null buffer"
        );
        assert_eq!(state.core.focused_window(), Some(w1_id));

        // 2) Attach a new non-null buffer and commit -> W2 cleanly remaps into the layout.
        let _w2_buf2 = attach_solid_shm(&shm, &qh, &w2_surf, 700, 800);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        for _ in 0..180 {
            if !state.reconciler.reconcile(&state.core, 1.0 / 60.0) {
                break;
            }
        }

        assert_eq!(
            state.windows.len(),
            2,
            "{layout_id}: W2 must remap cleanly after attaching a new buffer"
        );
        let w2_remapped_id = find_window_by_title(&state, "unmap-w2");
        let remapped_win = state.core.window(w2_remapped_id).expect("remapped w2");
        assert_eq!(remapped_win.title, "unmap-w2");
        assert_eq!(remapped_win.app_id, "org.kylver.unmap.w2");
        assert_eq!(remapped_win.size_hints.min_width, 320);
        assert_eq!(remapped_win.size_hints.min_height, 240);
        assert_eq!(
            state.core.focused_window(),
            Some(w2_remapped_id),
            "{layout_id}: remapped W2 must regain focus"
        );
        assert_eq!(
            state
                .keyboard
                .current_focus()
                .and_then(|f| f.wl_surface().map(|s| s.into_owned())),
            Some(w2_wl.clone()),
            "{layout_id}: remapped W2 must regain keyboard focus"
        );
        assert!(state.foreign_toplevels.contains(w2_remapped_id));
        assert!(build_ssd_window_spec(&state, w2_remapped_id, None).is_some());
        if layout_id != "kylver.scroll" {
            let w1_rect_remapped = state.core.window(w1_id).expect("w1").desired_pose.rect;
            assert!(
                w1_rect_remapped.width < w1_rect_after.width - 100.0,
                "{layout_id}: W1 must re-tile when W2 remaps (alone={}, remapped={})",
                w1_rect_after.width,
                w1_rect_remapped.width
            );
        }

        // Unmap W2 again, then destroy the already-unmapped toplevel -> clean no-op, no panic.
        w2_surf.attach(None, 0, 0);
        w2_surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(state.windows.len(), 1);
        w2_tl.destroy();
        w2_xdg.destroy();
        w2_surf.destroy();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(state.windows.len(), 1);
        assert_eq!(state.core.focused_window(), Some(w1_id));
        assert_eq!(
            state
                .keyboard
                .current_focus()
                .and_then(|f| f.wl_surface().map(|s| s.into_owned())),
            Some(w1_wl)
        );

        let _ = (w1_tl, w1_xdg, w1_surf);
    }
}

#[test]
fn xdg_toplevel_initial_empty_commit_and_renderer_buffer_unmap_remap_preserve_modal_parent() {
    let mut display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-unmap-renderer-buffers".to_owned(),
        Size::new(1600, 900),
        true,
        None,
        None,
        None,
    )
    .expect("KylverState");
    state.headless_mode = true;

    let (srv, cli) = UnixStream::pair().expect("socketpair");
    display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(cli).expect("client conn");
    let mut queue = conn.new_event_queue::<DesktopClient>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let mut client = DesktopClient::default();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );

    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let shm = client.shm.clone().expect("wl_shm");
    let wm_dialog = client.wm_dialog.clone().expect("xdg_wm_dialog_v1");

    // 1. Initial empty commit before buffer attach must NOT trigger spurious unmap.
    let p_surf = comp.create_surface(&qh, ());
    let p_xdg = wm.get_xdg_surface(&p_surf, &qh, ());
    let p_tl = p_xdg.get_toplevel(&qh, ());
    p_tl.set_title("parent-win".to_owned());
    let cfgs_before_initial = client.configure_count;
    p_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        state.windows.len(),
        1,
        "initial empty commit must not unmap a newly created toplevel"
    );
    assert!(client.configure_count > cfgs_before_initial);
    let _p_buf = attach_solid_shm(&shm, &qh, &p_surf, 800, 600);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let parent_id = find_window_by_title(&state, "parent-win");

    // 2. Create modal child M with `set_parent(P)` + `set_modal()`, map a single buffer frame.
    let m_surf = comp.create_surface(&qh, ());
    let m_xdg = wm.get_xdg_surface(&m_surf, &qh, ());
    let m_tl = m_xdg.get_toplevel(&qh, ());
    m_tl.set_title("modal-child".to_owned());
    m_tl.set_parent(Some(&p_tl));
    let m_dlg = wm_dialog.get_xdg_dialog(&m_tl, &qh, ());
    m_dlg.set_modal();
    m_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _m_buf1 = attach_solid_shm(&shm, &qh, &m_surf, 360, 220);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let m_id = find_window_by_title(&state, "modal-child");
    assert!(state.modal_windows.contains(&m_id));
    assert_eq!(state.core.focused_window(), Some(m_id));

    // 3. Unmap M after a single buffer commit with `track_renderer_buffers = true` -> M is
    //    unmanaged, removed from modal_windows, and focus returns to parent P.
    m_surf.attach(None, 0, 0);
    m_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(state.windows.len(), 1);
    assert!(!state.modal_windows.contains(&m_id));
    assert_eq!(state.core.focused_window(), Some(parent_id));

    // 4. Remap M (empty commit -> fresh configure -> buffer attach) -> M regains modal + parent!
    let cfgs_before_remap = client.configure_count;
    m_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert!(
        client.configure_count > cfgs_before_remap,
        "remap initial commit with track_renderer_buffers=true must send a fresh configure"
    );
    let _m_buf2 = attach_solid_shm(&shm, &qh, &m_surf, 360, 220);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let m_remapped = find_window_by_title(&state, "modal-child");
    assert_eq!(state.windows.len(), 2);
    assert!(
        state.modal_windows.contains(&m_remapped),
        "remapped modal dialog must preserve xdg_dialog_v1 modal state"
    );
    assert_eq!(state.core.focused_window(), Some(m_remapped));
    assert!(
        state
            .core
            .window(m_remapped)
            .expect("remapped modal")
            .floating,
        "remapped modal dialog must stay floating"
    );

    let _ = (p_tl, m_tl, m_dlg);
}

#[test]
fn xdg_toplevel_unmapped_maximize_and_fullscreen_advertise_state_and_send_configure() {
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_inproc_client(Size::new(1600, 900));
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("wl_compositor");
    let wm = client.wm_base.clone().expect("xdg_wm_base");
    let shm = client.shm.clone().expect("wl_shm");

    // Map then unmap a toplevel via null-buffer commit.
    let surf = comp.create_surface(&qh, ());
    let xdg = wm.get_xdg_surface(&surf, &qh, ());
    let tl = xdg.get_toplevel(&qh, ());
    tl.set_title("remap-state-win".to_owned());
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let _buf1 = attach_solid_shm(&shm, &qh, &surf, 640, 480);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(state.windows.len(), 1);

    surf.attach(None, 0, 0);
    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert!(state.windows.is_empty());

    let maximized_state = xdg_toplevel::State::Maximized as u32;
    let fullscreen_state = xdg_toplevel::State::Fullscreen as u32;

    // 1. Requesting set_maximized BEFORE the remap initial commit must NOT send a premature
    //    configure, and the initial remap commit MUST advertise Maximized immediately.
    let cfgs_before = client.configure_count;
    tl.set_maximized();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        client.configure_count, cfgs_before,
        "set_maximized while unmapped before initial commit must not emit a premature configure"
    );

    surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        client.configure_count,
        cfgs_before + 1,
        "initial remap commit must emit exactly one configure"
    );
    assert!(
        client.last_states.contains(&maximized_state),
        "initial remap configure must immediately advertise Maximized, got {:?}",
        client.last_states
    );

    // 2. Requesting fullscreen / unfullscreen / unset_maximized BETWEEN initial remap commit
    //    and buffer attach must each emit a configure reply reflecting the updated state.
    let cfgs_after_initial = client.configure_count;
    tl.set_fullscreen(None);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        client.configure_count,
        cfgs_after_initial + 1,
        "set_fullscreen after initial remap commit must emit a configure reply"
    );
    assert!(
        client.last_states.contains(&fullscreen_state),
        "configure reply must advertise Fullscreen, got {:?}",
        client.last_states
    );

    let cfgs_after_fs = client.configure_count;
    tl.unset_fullscreen();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(
        client.configure_count,
        cfgs_after_fs + 1,
        "unset_fullscreen after initial remap commit must emit a configure reply"
    );
    assert!(
        !client.last_states.contains(&fullscreen_state)
            && client.last_states.contains(&maximized_state),
        "configure reply after unset_fullscreen must clear Fullscreen while keeping Maximized, got {:?}",
        client.last_states
    );

    let cfgs_after_unfs = client.configure_count;
    tl.unset_maximized();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(client.configure_count, cfgs_after_unfs + 1);
    assert!(
        !client.last_states.contains(&maximized_state),
        "configure reply after unset_maximized must clear Maximized, got {:?}",
        client.last_states
    );

    // Request fullscreen again before buffer attach and verify the remapped window is fullscreen.
    let cfgs_before_final_fs = client.configure_count;
    tl.set_fullscreen(None);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    assert_eq!(client.configure_count, cfgs_before_final_fs + 1);
    assert!(client.last_states.contains(&fullscreen_state));

    let _buf2 = attach_solid_shm(&shm, &qh, &surf, 1600, 900);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let remapped_id = find_window_by_title(&state, "remap-state-win");
    let win = state.core.window(remapped_id).expect("remapped window");
    assert!(
        win.fullscreen,
        "remapped window must honor pre-remap set_fullscreen request"
    );
    assert!(
        !win.maximized,
        "remapped window must honor pre-remap unset_maximized request"
    );
}

/// Regression test for issue #164: `xdg_surface.set_window_geometry` must be clamped to the
/// surface-tree bounding box (root + mapped subsurfaces) before computing `window_geometry_offset`,
/// `committed_size`, fixed-size floating frame bounds, and configures.
#[test]
fn xdg_window_geometry_clamps_to_surface_tree_bounds_preserving_csd_and_subsurfaces() {
    use kylver_compositor::state::{effective_window_geometry, window_geometry_offset};

    // 1. Fixed-size floating window with negative geometry offset above root and no subsurfaces:
    //    test BOTH floated before commit AND floated after commit.
    for float_before_commit in [true, false] {
        let (mut display, mut state, conn, mut queue, mut client) =
            setup_inproc_client(Size::new(1600, 900));
        state.dispatch(Action::SetWorkspaceLayout("kylver.dwindle".to_owned()));
        let qh = queue.handle();
        let comp = client.compositor.clone().expect("wl_compositor");
        let shm = client.shm.clone().expect("wl_shm");
        let wm = client.wm_base.clone().expect("xdg_wm_base");

        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let tl = xdg.get_toplevel(&qh, ());
        tl.set_title("issue-164-clamped".to_owned());
        surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let win_id = find_window_by_title(&state, "issue-164-clamped");
        let tl_obj = Proxy::id(&tl);

        if float_before_commit {
            state.dispatch(Action::ToggleFloating { id: win_id });
            pump_desktop(
                &mut display,
                &mut state,
                &mut [(&conn, &mut queue, &mut client)],
            );
        }

        // Attach 300x200 buffer, declare geometry (0, -50, 300, 250) and min = max = 300x250.
        xdg.set_window_geometry(0, -50, 300, 250);
        tl.set_min_size(300, 250);
        tl.set_max_size(300, 250);
        let _buf = attach_solid_shm(&shm, &qh, &surf, 300, 200);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );

        if !float_before_commit {
            // Toggling floating AFTER commit must immediately pre-sync floating SSD insets and
            // frame/configure at the clamped 300x200 content size without requiring a second
            // client buffer commit.
            state.dispatch(Action::ToggleFloating { id: win_id });
            pump_desktop(
                &mut display,
                &mut state,
                &mut [(&conn, &mut queue, &mut client)],
            );
        }

        let wl_surface = state
            .windows
            .get(&win_id)
            .and_then(|w| w.wl_surface())
            .expect("wl_surface");
        let eff_geo = effective_window_geometry(&wl_surface, None).expect("effective geometry");
        assert_eq!(
            (eff_geo.loc.x, eff_geo.loc.y, eff_geo.size.w, eff_geo.size.h),
            (0, 0, 300, 200),
            "float_before={float_before_commit}: effective geometry must clamp (0,-50,300,250) to (0,0,300,200)"
        );
        assert_eq!(
            window_geometry_offset(&wl_surface),
            (0, 0).into(),
            "float_before={float_before_commit}: clamped window_geometry_offset must be (0, 0)"
        );

        let win = state.core.window(win_id).expect("win");
        assert_eq!(win.committed_size, Size::new(300, 200));
        let insets = desired_window_content_insets(&state, win_id, SsdNegotiationPolicy::default());
        let expected_w = 300.0 + insets.left + insets.right;
        let expected_h = 200.0 + insets.top + insets.bottom;
        assert_eq!(
            win.desired_pose.rect.width, expected_w,
            "float_before={float_before_commit}: floating frame width must match clamped 300 + chrome"
        );
        assert_eq!(
            win.desired_pose.rect.height, expected_h,
            "float_before={float_before_commit}: floating frame height must match clamped 200 + chrome"
        );
        let last_cfg = *client
            .configure_sizes_by_toplevel
            .get(&tl_obj)
            .and_then(|v| v.last())
            .expect("configure");
        assert_eq!(
            last_cfg,
            (300, 200),
            "float_before={float_before_commit}: configure must match clamped 300x200 content"
        );
    }

    // 2. Positive CSD shadow inset (400x300 buffer, set_window_geometry(20, 20, 360, 260)) must
    //    remain completely unchanged, and a mapped subsurface extending above y=0 at (0, -30) must
    //    be included in the clamping bounding box.
    let (mut display, mut state, conn, mut queue, mut client) =
        setup_inproc_client(Size::new(1600, 900));
    state.dispatch(Action::SetWorkspaceLayout("kylver.floating".to_owned()));
    let qh = queue.handle();
    let comp = client.compositor.clone().expect("wl_compositor");
    let subcomp = client.subcompositor.clone().expect("wl_subcompositor");
    let shm = client.shm.clone().expect("wl_shm");
    let wm = client.wm_base.clone().expect("xdg_wm_base");

    // 2a. Positive CSD geometry inside 400x300 root buffer.
    let csd_surf = comp.create_surface(&qh, ());
    let csd_xdg = wm.get_xdg_surface(&csd_surf, &qh, ());
    let csd_tl = csd_xdg.get_toplevel(&qh, ());
    csd_tl.set_title("issue-164-csd".to_owned());
    csd_surf.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    csd_xdg.set_window_geometry(20, 20, 360, 260);
    let _csd_buf = attach_solid_shm(&shm, &qh, &csd_surf, 400, 300);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let csd_id = find_window_by_title(&state, "issue-164-csd");
    let csd_wl = state
        .windows
        .get(&csd_id)
        .and_then(|w| w.wl_surface())
        .expect("csd wl_surface");
    let csd_geo = effective_window_geometry(&csd_wl, None).expect("csd effective geo");
    assert_eq!(
        (csd_geo.loc.x, csd_geo.loc.y, csd_geo.size.w, csd_geo.size.h),
        (20, 20, 360, 260)
    );
    assert_eq!(window_geometry_offset(&csd_wl), (20, 20).into());
    assert_eq!(
        state.core.window(csd_id).expect("csd win").committed_size,
        Size::new(360, 260)
    );

    // 2b. Negative-offset subsurface at (0, -30) with size 300x30 above 300x200 root surface:
    //     set_window_geometry(0, -50, 300, 250) clamps to (0, -30, 300, 230).
    let sub_root = comp.create_surface(&qh, ());
    let sub_xdg = wm.get_xdg_surface(&sub_root, &qh, ());
    let sub_tl = sub_xdg.get_toplevel(&qh, ());
    sub_tl.set_title("issue-164-subsurface".to_owned());
    sub_root.commit();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let child_surf = comp.create_surface(&qh, ());
    let child_sub = subcomp.get_subsurface(&child_surf, &sub_root, &qh, ());
    child_sub.set_position(0, -30);
    let child_buf = attach_solid_shm(&shm, &qh, &child_surf, 300, 30);
    sub_xdg.set_window_geometry(0, -50, 300, 250);
    let root_buf = attach_solid_shm(&shm, &qh, &sub_root, 300, 200);
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let sub_id = find_window_by_title(&state, "issue-164-subsurface");
    let sub_wl = state
        .windows
        .get(&sub_id)
        .and_then(|w| w.wl_surface())
        .expect("sub wl_surface");
    let sub_geo = effective_window_geometry(&sub_wl, None).expect("sub effective geo");
    assert_eq!(
        (sub_geo.loc.x, sub_geo.loc.y, sub_geo.size.w, sub_geo.size.h),
        (0, -30, 300, 230),
        "subsurface extending to y=-30 must be included in surface tree bounding box"
    );
    assert_eq!(window_geometry_offset(&sub_wl), (0, -30).into());
    assert_eq!(
        state.core.window(sub_id).expect("sub win").committed_size,
        Size::new(300, 230)
    );

    // Destroying already-committed `wl_buffer` objects under `track_renderer_buffers == false`
    // must keep both the root surface and subsurface mapped via `CachedSurfaceBufferSize`.
    child_buf.2.destroy();
    root_buf.2.destroy();
    pump_desktop(
        &mut display,
        &mut state,
        &mut [(&conn, &mut queue, &mut client)],
    );
    let sub_geo_after_destroy =
        effective_window_geometry(&sub_wl, None).expect("effective geo after wl_buffer.destroy");
    assert_eq!(
        (
            sub_geo_after_destroy.loc.x,
            sub_geo_after_destroy.loc.y,
            sub_geo_after_destroy.size.w,
            sub_geo_after_destroy.size.h
        ),
        (0, -30, 300, 230),
        "destroying committed wl_buffers in headless mode must not drop mapped surface bounds"
    );
    assert_eq!(window_geometry_offset(&sub_wl), (0, -30).into());
    let _ = (
        csd_tl,
        sub_tl,
        child_sub,
        child_buf.0,
        child_buf.1,
        root_buf.0,
        root_buf.1,
    );
}

/// Regression test for issue #138: floating Wayland windows (both in `kylver.floating` and
/// toggled floating in `kylver.dwindle`) must re-frame when the client commits a new size on its
/// own, while never fighting an active interactive grab, unacked compositor resize configure,
/// fullscreen, or maximized state.
#[test]
fn floating_window_reframes_on_client_self_resize_without_fighting_grabs_or_pending_configures() {
    use kylver_core::ResizeEdges;

    for layout_id in ["kylver.floating", "kylver.dwindle"] {
        let (mut display, mut state, conn, mut queue, mut client) =
            setup_inproc_client(Size::new(1600, 900));
        state.dispatch(Action::SetWorkspaceLayout(layout_id.to_owned()));
        let qh = queue.handle();
        let comp = client.compositor.clone().expect("wl_compositor");
        let shm = client.shm.clone().expect("wl_shm");
        let wm = client.wm_base.clone().expect("xdg_wm_base");

        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let tl = xdg.get_toplevel(&qh, ());
        tl.set_title("self-resize".to_owned());
        surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let win_id = find_window_by_title(&state, "self-resize");
        let tl_obj = Proxy::id(&tl);

        if layout_id == "kylver.dwindle" {
            state.dispatch(Action::ToggleFloating { id: win_id });
            pump_desktop(
                &mut display,
                &mut state,
                &mut [(&conn, &mut queue, &mut client)],
            );
        }

        let initial_cfg = *client
            .configure_sizes_by_toplevel
            .get(&tl_obj)
            .and_then(|v| v.last())
            .expect("initial floating configure");
        let _init_buf = attach_solid_shm(&shm, &qh, &surf, initial_cfg.0, initial_cfg.1);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let insets = desired_window_content_insets(&state, win_id, SsdNegotiationPolicy::default());
        let extra_w = insets.left + insets.right;
        let extra_h = insets.top + insets.bottom;

        // 1. Client self-grows to 1368x797 with no new configure.
        let _grow_buf = attach_solid_shm(&shm, &qh, &surf, 1368, 797);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let grown_win = state.core.window(win_id).expect("grown");
        assert_eq!(grown_win.committed_size, Size::new(1368, 797));
        assert_eq!(
            grown_win.desired_pose.rect.width,
            1368.0 + extra_w,
            "{layout_id}: floating frame width must grow to 1368 + chrome"
        );
        assert_eq!(
            grown_win.desired_pose.rect.height,
            797.0 + extra_h,
            "{layout_id}: floating frame height must grow to 797 + chrome"
        );
        assert!(
            grown_win.desired_pose.rect.x >= 0.0
                && grown_win.desired_pose.rect.x + grown_win.desired_pose.rect.width <= 1600.0
                && grown_win.desired_pose.rect.y >= 0.0
                && grown_win.desired_pose.rect.y + grown_win.desired_pose.rect.height <= 900.0,
            "{layout_id}: grown floating frame must stay clamped inside output: {:?}",
            grown_win.desired_pose.rect
        );
        assert_eq!(
            client
                .configure_sizes_by_toplevel
                .get(&tl_obj)
                .and_then(|v| v.last())
                .copied(),
            Some((1368, 797)),
            "{layout_id}: configure must follow self-grown 1368x797 size"
        );

        // 2. Client self-shrinks to 300x200.
        let _shrink_buf = attach_solid_shm(&shm, &qh, &surf, 300, 200);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let shrunk_win = state.core.window(win_id).expect("shrunk");
        assert_eq!(shrunk_win.committed_size, Size::new(300, 200));
        assert_eq!(
            shrunk_win.desired_pose.rect.width,
            300.0 + extra_w,
            "{layout_id}: floating frame width must shrink to 300 + chrome"
        );
        assert_eq!(
            shrunk_win.desired_pose.rect.height,
            200.0 + extra_h,
            "{layout_id}: floating frame height must shrink to 200 + chrome"
        );
        assert_eq!(
            client
                .configure_sizes_by_toplevel
                .get(&tl_obj)
                .and_then(|v| v.last())
                .copied(),
            Some((300, 200)),
            "{layout_id}: configure must follow self-shrunk 300x200 size"
        );
        if layout_id == "kylver.floating" {
            assert!(
                !shrunk_win.floating,
                "self-resize in kylver.floating must not force win.floating = true"
            );
        }

        // 3. Stale commit while a compositor-initiated ResizeFocused configure is STILL unacked
        //    must NOT snap the floating frame back to the old size!
        client.defer_ack = true;
        state.dispatch(Action::ResizeFocused {
            dx: 200.0,
            dy: 100.0,
        });
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let kb_rect = state.core.window(win_id).expect("kb").desired_pose.rect;
        assert_eq!(kb_rect.width, 500.0 + extra_w);
        assert_eq!(kb_rect.height, 300.0 + extra_h);

        // Client commits stale 300x200 buffer BEFORE acking the ResizeFocused configure.
        let _stale_buf = attach_solid_shm(&shm, &qh, &surf, 300, 200);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let after_stale = state
            .core
            .window(win_id)
            .expect("after stale")
            .desired_pose
            .rect;
        assert_eq!(
            after_stale, kb_rect,
            "{layout_id}: stale unacked commit must not revert compositor ResizeFocused frame"
        );

        // Now ack the configure and commit the new 500x300 size -> settles cleanly.
        if let Some(serial) = client.last_configure_serial {
            xdg.ack_configure(serial);
        }
        client.defer_ack = false;
        let _acked_buf = attach_solid_shm(&shm, &qh, &surf, 500, 300);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state.core.window(win_id).expect("acked").desired_pose.rect,
            kb_rect
        );

        // 4. Active interactive resize grab must NOT be overridden by a client commit!
        let br_x = kb_rect.x + kb_rect.width;
        let br_y = kb_rect.y + kb_rect.height;
        state.dispatch(Action::BeginResize {
            window: win_id,
            pointer: (br_x, br_y),
            edges: Some(ResizeEdges::BOTTOM_RIGHT),
        });
        state.dispatch(Action::UpdateGrab {
            pointer: (br_x + 120.0, br_y + 80.0),
        });
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let grab_rect = state.core.window(win_id).expect("grab").desired_pose.rect;
        assert_eq!(grab_rect.width, 620.0 + extra_w);
        assert_eq!(grab_rect.height, 380.0 + extra_h);
        let _mid_grab_buf = attach_solid_shm(&shm, &qh, &surf, 500, 300);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state
                .core
                .window(win_id)
                .expect("still grabbed")
                .desired_pose
                .rect,
            grab_rect,
            "{layout_id}: active interactive resize grab must win over client commit"
        );
        state.dispatch(Action::EndGrab);
        let _final_buf = attach_solid_shm(&shm, &qh, &surf, 620, 380);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );

        // 5. Maximized and fullscreen floating windows must NOT re-frame on client commit.
        state.dispatch(Action::SetMaximized {
            id: win_id,
            maximized: true,
        });
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let max_rect = state.core.window(win_id).expect("max").desired_pose.rect;
        let _max_commit_buf = attach_solid_shm(&shm, &qh, &surf, 400, 300);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state
                .core
                .window(win_id)
                .expect("still max")
                .desired_pose
                .rect,
            max_rect,
            "{layout_id}: maximized floating window must not re-frame on client commit"
        );

        state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: true,
        });
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let fs_rect = state.core.window(win_id).expect("fs").desired_pose.rect;
        let _fs_commit_buf = attach_solid_shm(&shm, &qh, &surf, 400, 300);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state
                .core
                .window(win_id)
                .expect("still fs")
                .desired_pose
                .rect,
            fs_rect,
            "{layout_id}: fullscreen floating window must not re-frame on client commit"
        );

        let _ = tl;
    }
}

/// Regression test for issue #143: resizing a floating window from TOP_LEFT, TOP, or LEFT must
/// anchor stale buffer content to the fixed opposite edge(s) during the grab AND after `EndGrab`
/// until the client commits the new size, while BOTTOM_RIGHT stays top-left anchored.
#[test]
fn floating_top_and_left_resize_anchors_stale_content_to_fixed_edges_until_commit() {
    use kylver_compositor::state::ContentResizeAnchor;
    use kylver_core::ResizeEdges;

    let cases = [
        (
            "TOP_LEFT",
            ResizeEdges::TOP_LEFT,
            (-150.0_f32, -100.0_f32),
            ContentResizeAnchor {
                anchor_right: true,
                anchor_bottom: true,
            },
            (150.0_f32, 100.0_f32),
        ),
        (
            "TOP",
            ResizeEdges::TOP,
            (0.0, -100.0),
            ContentResizeAnchor {
                anchor_right: false,
                anchor_bottom: true,
            },
            (0.0, 100.0),
        ),
        (
            "LEFT",
            ResizeEdges::LEFT,
            (-150.0, 0.0),
            ContentResizeAnchor {
                anchor_right: true,
                anchor_bottom: false,
            },
            (150.0, 0.0),
        ),
        (
            "BOTTOM_RIGHT",
            ResizeEdges::BOTTOM_RIGHT,
            (150.0, 100.0),
            ContentResizeAnchor {
                anchor_right: false,
                anchor_bottom: false,
            },
            (0.0, 0.0),
        ),
    ];

    for (label, edges, (dx, dy), expected_anchor, (exp_off_x, exp_off_y)) in cases {
        let (mut display, mut state, conn, mut queue, mut client) =
            setup_inproc_client(Size::new(1600, 900));
        state.dispatch(Action::SetWorkspaceLayout("kylver.floating".to_owned()));
        let qh = queue.handle();
        let comp = client.compositor.clone().expect("wl_compositor");
        let shm = client.shm.clone().expect("wl_shm");
        let wm = client.wm_base.clone().expect("xdg_wm_base");

        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let tl = xdg.get_toplevel(&qh, ());
        tl.set_title(format!("anchor-{label}"));
        surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let win_id = find_window_by_title(&state, &format!("anchor-{label}"));
        let tl_obj = Proxy::id(&tl);
        let init_cfg = *client
            .configure_sizes_by_toplevel
            .get(&tl_obj)
            .and_then(|v| v.last())
            .expect("initial configure");
        let _init_buf = attach_solid_shm(&shm, &qh, &surf, init_cfg.0, init_cfg.1);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );

        let insets = desired_window_content_insets(&state, win_id, SsdNegotiationPolicy::default());
        let start_frame = state.core.window(win_id).expect("start").desired_pose.rect;
        let start_content = insets.content_rect(start_frame);
        let start_right = start_content.x + start_content.width;
        let start_bottom = start_content.y + start_content.height;

        // Defer acks to simulate a slow client that hasn't committed the resized buffer yet.
        client.defer_ack = true;
        let start_ptr = (start_frame.x + 2.0, start_frame.y + 2.0);
        state.dispatch(Action::BeginResize {
            window: win_id,
            pointer: start_ptr,
            edges: Some(edges),
        });
        state.dispatch(Action::UpdateGrab {
            pointer: (start_ptr.0 + dx, start_ptr.1 + dy),
        });
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );

        let mid_frame = state.core.window(win_id).expect("mid").desired_pose.rect;
        let mid_content = insets.content_rect(mid_frame);
        assert_eq!(
            state.content_resize_anchor(win_id),
            expected_anchor,
            "{label}: unexpected ContentResizeAnchor during grab"
        );
        let (off_x, off_y) = state.resize_anchor_offset_for_window(win_id, mid_content);
        assert!(
            (off_x - exp_off_x).abs() <= 0.5 && (off_y - exp_off_y).abs() <= 0.5,
            "{label}: expected anchor offset ({exp_off_x}, {exp_off_y}), got ({off_x}, {off_y})"
        );
        let placed_left = mid_content.x + off_x;
        let placed_top = mid_content.y + off_y;
        let placed_right = placed_left + init_cfg.0 as f32;
        let placed_bottom = placed_top + init_cfg.1 as f32;
        if edges.left {
            assert!(
                (placed_right - start_right).abs() <= 0.5,
                "{label}: fixed right edge must stay at {start_right}, got {placed_right}"
            );
        } else {
            assert!(
                (placed_left - start_content.x).abs() <= 0.5,
                "{label}: fixed left edge must stay at {}, got {placed_left}",
                start_content.x
            );
        }
        if edges.top {
            assert!(
                (placed_bottom - start_bottom).abs() <= 0.5,
                "{label}: fixed bottom edge must stay at {start_bottom}, got {placed_bottom}"
            );
        } else {
            assert!(
                (placed_top - start_content.y).abs() <= 0.5,
                "{label}: fixed top edge must stay at {}, got {placed_top}",
                start_content.y
            );
        }

        // EndGrab BEFORE client commits must retain anchor until the matching commit arrives.
        state.dispatch(Action::EndGrab);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state.content_resize_anchor(win_id),
            expected_anchor,
            "{label}: anchor must persist after EndGrab until client commits new size"
        );

        // Now client acks the configure and commits the new buffer size -> anchor clears cleanly!
        let new_cfg = *client
            .configure_sizes_by_toplevel
            .get(&tl_obj)
            .and_then(|v| v.last())
            .expect("resized configure");
        if let Some(serial) = client.last_configure_serial {
            xdg.ack_configure(serial);
        }
        client.defer_ack = false;
        let _new_buf = attach_solid_shm(&shm, &qh, &surf, new_cfg.0, new_cfg.1);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state.content_resize_anchor(win_id),
            ContentResizeAnchor::default(),
            "{label}: anchor must clear once client commits resized buffer"
        );
        assert_eq!(
            state.resize_anchor_offset_for_window(win_id, mid_content),
            (0.0, 0.0)
        );
        let _ = tl;
    }

    // Verify that a post-EndGrab pending TOP_LEFT anchor is cleared immediately across ALL
    // transitions out of floating resize (toggle fullscreen/maximize/floating, keyboard resize,
    // explicit SetFloatingRect, stash, and workspace layout switches).
    type AnchorTransition = (&'static str, fn(&mut KylverState, kylver_core::WindowId));
    let transition_cases: &[AnchorTransition] = &[
        ("ToggleMaximize", |s, _| s.dispatch(Action::ToggleMaximize)),
        ("ToggleFullscreen", |s, _| {
            s.dispatch(Action::ToggleFullscreen);
        }),
        ("ToggleFloating", |s, id| {
            s.dispatch(Action::ToggleFloating { id });
        }),
        ("ToggleFocusedFloating", |s, _| {
            s.dispatch(Action::ToggleFocusedFloating);
        }),
        ("ResizeFocused", |s, _| {
            s.dispatch(Action::ResizeFocused { dx: 40.0, dy: 20.0 });
        }),
        ("SetFloatingRect", |s, id| {
            s.dispatch(Action::SetFloatingRect {
                id,
                rect: Rect::new(100.0, 100.0, 600.0, 400.0),
            });
        }),
        ("StashFocused", |s, _| s.dispatch(Action::StashFocused)),
        ("StashWindow", |s, id| s.dispatch(Action::StashWindow(id))),
        ("SetWorkspaceLayout", |s, _| {
            s.dispatch(Action::SetWorkspaceLayout("kylver.dwindle".to_owned()));
        }),
        ("CycleWorkspaceLayout", |s, _| {
            s.dispatch(Action::CycleWorkspaceLayout);
        }),
    ];

    for (label, transition) in transition_cases {
        let (mut display, mut state, conn, mut queue, mut client) =
            setup_inproc_client(Size::new(1600, 900));
        state.dispatch(Action::SetWorkspaceLayout("kylver.floating".to_owned()));
        let qh = queue.handle();
        let comp = client.compositor.clone().expect("wl_compositor");
        let shm = client.shm.clone().expect("wl_shm");
        let wm = client.wm_base.clone().expect("xdg_wm_base");

        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let tl = xdg.get_toplevel(&qh, ());
        tl.set_title(format!("clear-anchor-{label}"));
        surf.commit();
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        let win_id = find_window_by_title(&state, &format!("clear-anchor-{label}"));
        let tl_obj = Proxy::id(&tl);
        let init_cfg = *client
            .configure_sizes_by_toplevel
            .get(&tl_obj)
            .and_then(|v| v.last())
            .expect("initial configure");
        let _init_buf = attach_solid_shm(&shm, &qh, &surf, init_cfg.0, init_cfg.1);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );

        let start_frame = state.core.window(win_id).expect("start").desired_pose.rect;
        client.defer_ack = true;
        let start_ptr = (start_frame.x + 2.0, start_frame.y + 2.0);
        state.dispatch(Action::BeginResize {
            window: win_id,
            pointer: start_ptr,
            edges: Some(ResizeEdges::TOP_LEFT),
        });
        state.dispatch(Action::UpdateGrab {
            pointer: (start_ptr.0 - 120.0, start_ptr.1 - 80.0),
        });
        state.dispatch(Action::EndGrab);
        pump_desktop(
            &mut display,
            &mut state,
            &mut [(&conn, &mut queue, &mut client)],
        );
        assert_eq!(
            state.content_resize_anchor(win_id),
            ContentResizeAnchor {
                anchor_right: true,
                anchor_bottom: true,
            },
            "{label}: expected retained TOP_LEFT anchor before transition"
        );

        transition(&mut state, win_id);
        assert_eq!(
            state.content_resize_anchor(win_id),
            ContentResizeAnchor::default(),
            "{label}: transition must clear stale pending resize anchor"
        );
        let _ = tl;
    }
}
