// SPDX-License-Identifier: MIT

//! End-to-end integration tests for desktop & gaming Wayland protocols:
//! - `xdg_toplevel` `set_maximized` / `unset_maximized` round-trip, usable-area geometry & floating
//!   geometry restoration
//! - `xdg_dialog_v1` modal child creation, auto-float above parent, focus redirection on parent
//!   click, and parent focus restoration on modal destroy
//! - `xdg_system_bell_v1` background-window urgency and rapid-burst rate-limiting
//! - `ext_foreign_toplevel_list_v1` live create, title/app_id rename, and close lifecycle
//! - `wp_presentation_time`, `wp_tearing_control_v1` (including `tearing_control_exists`), and
//!   `wp_content_type_v1` wire round-trips
//! - XDG workspace placement, remapping, size hints, geometry and stale buffers

mod common;

#[path = "desktop_and_gaming_protocols/anchors.rs"]
mod anchors;
#[path = "desktop_and_gaming_protocols/children.rs"]
mod children;
#[path = "desktop_and_gaming_protocols/fixture.rs"]
mod fixture;
#[path = "desktop_and_gaming_protocols/floating.rs"]
mod floating;
#[path = "desktop_and_gaming_protocols/focus.rs"]
mod focus;
#[path = "desktop_and_gaming_protocols/foreign.rs"]
mod foreign;
#[path = "desktop_and_gaming_protocols/gaming.rs"]
mod gaming;
#[path = "desktop_and_gaming_protocols/geometry.rs"]
mod geometry;
#[path = "desktop_and_gaming_protocols/maximize.rs"]
mod maximize;
#[path = "desktop_and_gaming_protocols/remap.rs"]
mod remap;
#[path = "desktop_and_gaming_protocols/size_hints.rs"]
mod size_hints;

use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum,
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
            wp_content_type_manager_v1::WpContentTypeManagerV1, wp_content_type_v1::WpContentTypeV1,
        },
        presentation_time::client::{
            wp_presentation::{self, WpPresentation},
            wp_presentation_feedback::{self, WpPresentationFeedback},
        },
        tearing_control::v1::client::{
            wp_tearing_control_manager_v1::WpTearingControlManagerV1,
            wp_tearing_control_v1::WpTearingControlV1,
        },
    },
    xdg::{
        dialog::v1::client::{xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1},
        shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        system_bell::v1::client::xdg_system_bell_v1::XdgSystemBellV1,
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
    deferred_serials: std::collections::HashMap<wayland_client::backend::ObjectId, u32>,
    configure_count: usize,
    defer_ack: bool,
    last_size: (i32, i32),
    states_by_toplevel: std::collections::HashMap<wayland_client::backend::ObjectId, Vec<u32>>,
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

wayland_client::delegate_noop!(DesktopClient: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(DesktopClient: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(DesktopClient: ignore wl_subcompositor::WlSubcompositor);
wayland_client::delegate_noop!(DesktopClient: ignore wl_subsurface::WlSubsurface);
wayland_client::delegate_noop!(DesktopClient: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(DesktopClient: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(DesktopClient: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(DesktopClient: ignore wl_output::WlOutput);
wayland_client::delegate_noop!(DesktopClient: ignore XdgWmDialogV1);
wayland_client::delegate_noop!(DesktopClient: ignore XdgDialogV1);
wayland_client::delegate_noop!(DesktopClient: ignore XdgSystemBellV1);
wayland_client::delegate_noop!(DesktopClient: ignore WpTearingControlManagerV1);
wayland_client::delegate_noop!(DesktopClient: ignore WpTearingControlV1);
wayland_client::delegate_noop!(DesktopClient: ignore WpContentTypeManagerV1);
wayland_client::delegate_noop!(DesktopClient: ignore WpContentTypeV1);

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
            state.configure_count += 1;
            if state.defer_ack {
                state
                    .deferred_serials
                    .insert(wayland_client::Proxy::id(xdg_surf), serial);
            } else {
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
            let flags = states
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&c| u32::from_ne_bytes(c))
                .collect();
            state
                .states_by_toplevel
                .insert(wayland_client::Proxy::id(toplevel), flags);
        }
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

// Preserve the original libtest names and --exact filters.
#[test]
fn xdg_toplevel_set_and_unset_maximized_round_trip_usable_area_and_restore_geometry() {
    focus::maximize_and_restore();
}

#[test]
fn xdg_dialog_v1_modal_auto_floats_redirects_parent_click_and_restores_parent_focus() {
    focus::redirect_parent_click();
}

#[test]
fn xdg_system_bell_v1_marks_unfocused_window_urgent_and_rate_limits_rapid_bursts() {
    focus::ring_background_bell();
}

#[test]
fn ext_foreign_toplevel_list_v1_tracks_create_rename_and_close_end_to_end() {
    foreign::track_editor();
}

#[test]
fn wp_presentation_time_tearing_control_and_content_type_wire_round_trips() {
    gaming::wire_round_trips();
}

#[test]
fn child_windows_open_on_parent_workspace_and_preserve_active_workspace_focus() {
    children::preserve_workspace_focus();
}

#[test]
fn child_windows_open_on_parent_output_and_workspace_in_multi_monitor() {
    children::preserve_output_focus();
}

#[test]
fn child_window_on_inactive_parent_workspace_preserves_active_fullscreen_and_lock_guard() {
    children::preserve_fullscreen_and_lock();
}

#[test]
fn maximized_window_child_dialogs_new_windows_and_focus_cycling_stay_visible() {
    for layout_id in ["kylver.dwindle", "kylver.master", "kylver.scroll"] {
        focus::check_maximized_visibility(layout_id);
    }
}

#[test]
fn background_child_preserves_active_workspace_maximized_window() {
    children::preserve_maximized();
}

#[test]
fn interactive_resize_enforces_xdg_toplevel_min_and_max_size() {
    size_hints::interactive();
}

#[test]
fn keyboard_resize_enforces_xdg_toplevel_min_size_across_tiled_layouts() {
    for layout_id in ["kylver.dwindle", "kylver.master", "kylver.scroll"] {
        size_hints::keyboard(layout_id);
    }
}

#[test]
fn xdg_toplevel_null_buffer_unmap_reflows_layout_moves_focus_and_cleanly_remaps() {
    for layout_id in ["kylver.dwindle", "kylver.master", "kylver.scroll"] {
        remap::reflow(layout_id);
    }
}

#[test]
fn xdg_toplevel_initial_empty_commit_and_renderer_buffer_unmap_remap_preserve_modal_parent() {
    remap::modal_with_renderer_buffers();
}

#[test]
fn xdg_toplevel_unmapped_maximize_and_fullscreen_advertise_state_and_send_configure() {
    remap::pre_remap_requests();
}

/// Regression test for issue #164: `xdg_surface.set_window_geometry` must be clamped to the
/// surface-tree bounding box (root + mapped subsurfaces) before computing `window_geometry_offset`,
/// `committed_size`, fixed-size floating frame bounds, and configures.
#[test]
fn xdg_window_geometry_clamps_to_surface_tree_bounds_preserving_csd_and_subsurfaces() {
    for float_before_commit in [true, false] {
        geometry::clamp_root(float_before_commit);
    }
    geometry::preserve_shadows_and_subsurfaces();
}

/// Regression test for issue #138: floating Wayland windows (both in `kylver.floating` and
/// toggled floating in `kylver.dwindle`) must re-frame when the client commits a new size on its
/// own, while never fighting an active interactive grab, unacked compositor resize configure,
/// fullscreen, or maximized state.
#[test]
fn floating_window_reframes_on_client_self_resize_without_fighting_grabs_or_pending_configures() {
    for layout_id in ["kylver.floating", "kylver.dwindle"] {
        floating::self_resize(layout_id);
    }
}

/// Regression test for issue #143: resizing a floating window from TOP_LEFT, TOP, or LEFT must
/// anchor stale buffer content to the fixed opposite edge(s) during the grab AND after `EndGrab`
/// until the client commits the new size, while BOTTOM_RIGHT stays top-left anchored.
#[test]
fn floating_top_and_left_resize_anchors_stale_content_to_fixed_edges_until_commit() {
    anchors::retain_until_commit();
    anchors::clear_on_transition();
}

#[test]
fn explicit_test_config_temp_dir_persists_with_desktop_and_cleans_up_on_drop() {
    let desktop = fixture::Desktop::with_layout("kylver.floating");
    let config_dir = desktop
        .state
        .theme_store
        .user_path()
        .expect("explicit theme path")
        .parent()
        .expect("temp config dir")
        .to_path_buf();
    assert!(config_dir.join("theme.toml").is_file());
    assert!(config_dir.join("keybinds.toml").is_file());
    assert!(config_dir.join("layouts.toml").is_file());
    drop(desktop);
    assert!(!config_dir.exists());
}
