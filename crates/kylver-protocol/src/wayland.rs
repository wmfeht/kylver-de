// SPDX-License-Identifier: MIT

#[cfg(any(feature = "server", feature = "client"))]
pub mod command;

// Track protocol XML files so Cargo automatically regenerates `wayland-scanner` bindings on edits.
const _: &[u8] = include_bytes!("../../../protocols/kylver-shell-v1.xml");
const _: &[u8] = include_bytes!("../../../protocols/kylver-rune-surface-v1.xml");
const _: &[u8] = include_bytes!("../../../protocols/kylver-portal-bridge-v1.xml");
const _: &[u8] = include_bytes!("../../../protocols/xx-hotkey-v1.xml");
#[cfg(any(feature = "client", feature = "server"))]
const _: &[u8] = include_bytes!("../../../protocols/wlr-virtual-pointer-unstable-v1.xml");
#[cfg(any(feature = "client", feature = "server"))]
const _: &[u8] = include_bytes!("../../../protocols/virtual-keyboard-unstable-v1.xml");
#[cfg(any(feature = "client", feature = "server"))]
const _: &[u8] = include_bytes!("../../../protocols/xdg-session-management-v1.xml");
#[cfg(feature = "client")]
const _: &[u8] =
    include_bytes!("../../../protocols/wlr-foreign-toplevel-management-unstable-v1.xml");
#[cfg(feature = "server")]
const _: &[u8] = include_bytes!("../../../protocols/frog-color-management-v1.xml");

#[must_use]
pub const fn pack_u64(value: u64) -> (u32, u32) {
    let lo = (value & 0xffff_ffff) as u32;
    let hi = (value >> 32) as u32;
    (lo, hi)
}

#[must_use]
pub const fn unpack_u64(lo: u32, hi: u32) -> u64 {
    (lo as u64) | ((hi as u64) << 32)
}

#[cfg(feature = "client")]
pub mod client {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../protocols/kylver-shell-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("../../protocols/kylver-shell-v1.xml");

    mod rune_surface_bindings {
        use wayland_client;
        use wayland_client::protocol::*;

        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("../../protocols/kylver-rune-surface-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_client_code!("../../protocols/kylver-rune-surface-v1.xml");
    }

    pub use self::rune_surface_bindings::{kylver_rune_surface_manager_v1, kylver_rune_surface_v1};

    mod portal_bridge_bindings {
        use wayland_client;

        pub mod __interfaces {
            wayland_scanner::generate_interfaces!("../../protocols/kylver-portal-bridge-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_client_code!("../../protocols/kylver-portal-bridge-v1.xml");
    }

    pub use self::portal_bridge_bindings::{
        kylver_portal_bridge_manager_v1, kylver_portal_hotkey_session_v1, kylver_portal_inhibit_v1,
        kylver_portal_input_capture_v1, kylver_portal_session_monitor_v1,
        kylver_portal_wallpaper_request_v1,
    };

    mod xx_hotkey_bindings {
        use wayland_client;

        pub mod __interfaces {
            wayland_scanner::generate_interfaces!("../../protocols/xx-hotkey-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_client_code!("../../protocols/xx-hotkey-v1.xml");
    }

    pub use self::xx_hotkey_bindings::{xx_hotkey_manager_v1, xx_hotkey_v1};

    mod wlr_virtual_pointer_bindings {
        use wayland_client;
        use wayland_client::protocol::*;

        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!(
                "../../protocols/wlr-virtual-pointer-unstable-v1.xml"
            );
        }
        use self::__interfaces::*;

        wayland_scanner::generate_client_code!(
            "../../protocols/wlr-virtual-pointer-unstable-v1.xml"
        );
    }

    pub use self::wlr_virtual_pointer_bindings::{
        zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
    };

    mod wlr_foreign_toplevel_management_bindings {
        use wayland_client;
        use wayland_client::protocol::*;

        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!(
                "../../protocols/wlr-foreign-toplevel-management-unstable-v1.xml"
            );
        }
        use self::__interfaces::*;

        wayland_scanner::generate_client_code!(
            "../../protocols/wlr-foreign-toplevel-management-unstable-v1.xml"
        );
    }

    pub use self::wlr_foreign_toplevel_management_bindings::{
        zwlr_foreign_toplevel_handle_v1, zwlr_foreign_toplevel_manager_v1,
    };

    mod virtual_keyboard_bindings {
        use wayland_client;
        use wayland_client::protocol::*;

        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!(
                "../../protocols/virtual-keyboard-unstable-v1.xml"
            );
        }
        use self::__interfaces::*;

        wayland_scanner::generate_client_code!("../../protocols/virtual-keyboard-unstable-v1.xml");
    }

    pub use self::virtual_keyboard_bindings::{
        zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
    };

    mod xdg_session_management_bindings {
        use wayland_client;
        use wayland_protocols::xdg::shell::client::*;

        pub mod __interfaces {
            use wayland_protocols::xdg::shell::client::__interfaces::*;
            wayland_scanner::generate_interfaces!("../../protocols/xdg-session-management-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_client_code!("../../protocols/xdg-session-management-v1.xml");
    }

    pub use self::xdg_session_management_bindings::{
        xdg_session_manager_v1, xdg_session_v1, xdg_toplevel_session_v1,
    };
}

#[cfg(feature = "server")]
pub mod server {
    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../protocols/kylver-shell-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("../../protocols/kylver-shell-v1.xml");

    mod rune_surface_bindings {
        use wayland_server;
        use wayland_server::protocol::*;

        pub mod __interfaces {
            use wayland_server::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("../../protocols/kylver-rune-surface-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_server_code!("../../protocols/kylver-rune-surface-v1.xml");
    }

    pub use self::rune_surface_bindings::{kylver_rune_surface_manager_v1, kylver_rune_surface_v1};

    mod portal_bridge_bindings {
        use wayland_server;

        pub mod __interfaces {
            wayland_scanner::generate_interfaces!("../../protocols/kylver-portal-bridge-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_server_code!("../../protocols/kylver-portal-bridge-v1.xml");
    }

    pub use self::portal_bridge_bindings::{
        kylver_portal_bridge_manager_v1, kylver_portal_hotkey_session_v1, kylver_portal_inhibit_v1,
        kylver_portal_input_capture_v1, kylver_portal_session_monitor_v1,
        kylver_portal_wallpaper_request_v1,
    };

    mod xx_hotkey_bindings {
        use wayland_server;

        pub mod __interfaces {
            wayland_scanner::generate_interfaces!("../../protocols/xx-hotkey-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_server_code!("../../protocols/xx-hotkey-v1.xml");
    }

    pub use self::xx_hotkey_bindings::{xx_hotkey_manager_v1, xx_hotkey_v1};

    mod wlr_virtual_pointer_bindings {
        use wayland_server;
        use wayland_server::protocol::*;

        pub mod __interfaces {
            use wayland_server::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!(
                "../../protocols/wlr-virtual-pointer-unstable-v1.xml"
            );
        }
        use self::__interfaces::*;

        wayland_scanner::generate_server_code!(
            "../../protocols/wlr-virtual-pointer-unstable-v1.xml"
        );
    }

    pub use self::wlr_virtual_pointer_bindings::{
        zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
    };

    mod virtual_keyboard_bindings {
        use wayland_server;
        use wayland_server::protocol::*;

        pub mod __interfaces {
            use wayland_server::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!(
                "../../protocols/virtual-keyboard-unstable-v1.xml"
            );
        }
        use self::__interfaces::*;

        wayland_scanner::generate_server_code!("../../protocols/virtual-keyboard-unstable-v1.xml");
    }

    pub use self::virtual_keyboard_bindings::{
        zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
    };

    mod xdg_session_management_bindings {
        use wayland_protocols::xdg::shell::server::*;
        use wayland_server;

        pub mod __interfaces {
            use wayland_protocols::xdg::shell::server::__interfaces::*;
            wayland_scanner::generate_interfaces!("../../protocols/xdg-session-management-v1.xml");
        }
        use self::__interfaces::*;

        wayland_scanner::generate_server_code!("../../protocols/xdg-session-management-v1.xml");
    }

    pub use self::xdg_session_management_bindings::{
        xdg_session_manager_v1, xdg_session_v1, xdg_toplevel_session_v1,
    };
}

#[cfg(feature = "server")]
pub mod frog_color_management {
    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../protocols/frog-color-management-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("../../protocols/frog-color-management-v1.xml");
}

#[cfg(test)]
mod tests {
    use super::{pack_u64, unpack_u64};

    #[test]
    fn pack_and_unpack_u64_round_trip_edge_values() {
        let samples = [
            0_u64,
            1,
            u32::MAX as u64,
            (u32::MAX as u64) + 1,
            0x0123_4567_89ab_cdef,
            0xfedc_ba98_7654_3210,
            u64::MAX,
        ];

        for value in samples {
            let (lo, hi) = pack_u64(value);
            assert_eq!(unpack_u64(lo, hi), value);
        }
    }

    #[test]
    fn pack_u64_splits_low_then_high() {
        assert_eq!(pack_u64(0x1122_3344_5566_7788), (0x5566_7788, 0x1122_3344));
        assert_eq!(unpack_u64(0x5566_7788, 0x1122_3344), 0x1122_3344_5566_7788);
    }

    #[cfg(any(feature = "client", feature = "server"))]
    fn assert_manager_interface(iface: &wayland_backend::protocol::Interface) {
        assert_eq!(iface.version, 22);
        for (opcode, name, since) in [
            (12, "quit_session", 2),
            (13, "set_night_light", 3),
            (14, "set_dpms", 4),
            (15, "request_lock", 4),
            (16, "switch_keyboard_layout", 5),
            (17, "set_keyboard_layout_index", 5),
            (18, "sync_app_catalog_fd", 6),
            (19, "sync_activity_snapshot", 6),
            (20, "set_window_hdr", 7),
            (21, "save_window_hdr", 7),
            (22, "reset_window_hdr", 7),
            (23, "set_output_hdr", 7),
            (24, "set_output_hdr_fd", 7),
            (25, "set_output_hdr_enabled", 7),
            (26, "confirm_output_hdr", 7),
            (27, "set_hdr_ab_compare", 7),
            (28, "switch_workspace_on_output", 9),
            (29, "cycle_layout_on_output", 9),
            (30, "set_layout_on_output", 9),
            (31, "launch_desktop_app_result", 19),
            (32, "retry_resume_window", 20),
            (33, "paste_window", 21),
        ] {
            assert_eq!(iface.requests[opcode].name, name);
            assert_eq!(iface.requests[opcode].since, since);
        }
        for (opcode, name, since) in [
            (10, "dpms_changed", 4),
            (11, "lock_state_changed", 4),
            (12, "launch_desktop_app", 6),
            (13, "hdr_popover_command", 7),
            (14, "hdr_state_snapshot", 7),
            (15, "hdr_state_snapshot_fd", 7),
            (16, "hdr_revert_pending", 7),
            (17, "keybinds_snapshot", 8),
            (18, "keybinds_snapshot_fd", 8),
            (19, "shell_command_fd", 11),
            (20, "observe_panel", 12),
            (21, "request_panel_consent", 13),
            (22, "request_panel_updates_consent", 14),
            (23, "request_window_consent", 15),
            (24, "request_window_updates_consent", 16),
            (25, "request_launcher_consent", 17),
            (26, "request_xwayland_window_consent", 18),
            (27, "request_xwayland_window_updates_consent", 18),
            (28, "launch_desktop_app_tracked", 19),
            (29, "desktop_capabilities", 22),
        ] {
            assert_eq!(iface.events[opcode].name, name);
            assert_eq!(iface.events[opcode].since, since);
        }
    }

    #[cfg(any(feature = "client", feature = "server"))]
    fn assert_panel_interface(iface: &wayland_backend::protocol::Interface) {
        assert_eq!(iface.version, 9);
        assert_eq!(iface.requests[7].name, "set_blur_rect");
        assert_eq!(iface.requests[7].since, 7);
        assert_eq!(iface.requests[8].name, "set_protected");
        assert_eq!(iface.requests[8].since, 8);
        assert_eq!(iface.requests[9].name, "commit_desktop_scene");
        assert_eq!(iface.requests[9].since, 9);
        assert_eq!(iface.requests[10].name, "set_desktop_frame_subscription");
        assert_eq!(iface.requests[10].since, 9);
        assert_eq!(iface.events[3].name, "desktop_visibility");
        assert_eq!(iface.events[3].since, 9);
        assert_eq!(iface.events[4].name, "desktop_frame_sample");
        assert_eq!(iface.events[4].since, 9);
        assert_eq!(iface.events[5].name, "desktop_presented");
        assert_eq!(iface.events[5].since, 9);
        assert_eq!(iface.events[6].name, "desktop_rejected");
        assert_eq!(iface.events[6].since, 9);
    }

    #[cfg(feature = "client")]
    #[test]
    fn client_bindings_expose_expected_enums_and_events() {
        use super::client::kylver_shell_manager_v1::{DpmsMode, KylverShellManagerV1};
        use super::client::kylver_shell_panel_v1::KylverShellPanelV1;
        use wayland_client::Proxy;

        assert_manager_interface(KylverShellManagerV1::interface());
        assert_panel_interface(KylverShellPanelV1::interface());
        let _assert_quit_session: fn(&KylverShellManagerV1) = KylverShellManagerV1::quit_session;
        let _assert_set_night_light: fn(&KylverShellManagerV1, u32, u32, String) =
            KylverShellManagerV1::set_night_light;
        let _assert_set_dpms: fn(&KylverShellManagerV1, DpmsMode, String) =
            KylverShellManagerV1::set_dpms;
        let _assert_request_lock: fn(&KylverShellManagerV1) = KylverShellManagerV1::request_lock;
        let _assert_switch_keyboard_layout: fn(&KylverShellManagerV1, i32) =
            KylverShellManagerV1::switch_keyboard_layout;
        let _assert_set_keyboard_layout_index: fn(&KylverShellManagerV1, u32) =
            KylverShellManagerV1::set_keyboard_layout_index;
        let _assert_sync_app_catalog_fd: fn(
            &KylverShellManagerV1,
            std::os::fd::BorrowedFd<'_>,
            u32,
        ) = KylverShellManagerV1::sync_app_catalog_fd;
        let _assert_sync_activity_snapshot: fn(&KylverShellManagerV1, String) =
            KylverShellManagerV1::sync_activity_snapshot;
        let _assert_set_window_hdr: fn(&KylverShellManagerV1, u32, u32, String) =
            KylverShellManagerV1::set_window_hdr;
        let _assert_save_window_hdr: fn(&KylverShellManagerV1, u32, u32, String, String, u32) =
            KylverShellManagerV1::save_window_hdr;
        let _assert_reset_window_hdr: fn(&KylverShellManagerV1, u32, u32, u32) =
            KylverShellManagerV1::reset_window_hdr;
        let _assert_set_output_hdr: fn(&KylverShellManagerV1, String, String) =
            KylverShellManagerV1::set_output_hdr;
        let _assert_set_output_hdr_fd: fn(
            &KylverShellManagerV1,
            String,
            std::os::fd::BorrowedFd<'_>,
            u32,
        ) = KylverShellManagerV1::set_output_hdr_fd;
        let _assert_set_output_hdr_enabled: fn(&KylverShellManagerV1, String, u32) =
            KylverShellManagerV1::set_output_hdr_enabled;
        let _assert_confirm_output_hdr: fn(&KylverShellManagerV1, String, u32) =
            KylverShellManagerV1::confirm_output_hdr;
        let _assert_set_hdr_ab_compare: fn(&KylverShellManagerV1, u32, u32, u32) =
            KylverShellManagerV1::set_hdr_ab_compare;
        let _assert_set_blur_rect: fn(&KylverShellPanelV1, i32, i32, u32, u32, u32) =
            KylverShellPanelV1::set_blur_rect;

        assert_client_enum_values();
        assert_client_manager_events();
        assert_client_panel_events();
    }

    #[cfg(feature = "client")]
    fn assert_client_enum_values() {
        use super::client::kylver_shell_manager_v1::{
            DpmsMode, Edge, KeyboardInteractivity, PanelLayer, PanelRole,
        };

        assert_eq!(PanelRole::Bar as u32, 0);
        assert_eq!(PanelRole::Launcher as u32, 1);
        assert_eq!(PanelRole::Panel as u32, 2);
        assert_eq!(PanelRole::Modal as u32, 3);
        assert_eq!(PanelRole::Hud as u32, 4);
        assert_eq!(PanelRole::Notification as u32, 5);
        assert_eq!(PanelRole::Desktop as u32, 6);

        assert_eq!(PanelLayer::Background as u32, 0);
        assert_eq!(PanelLayer::Bottom as u32, 1);
        assert_eq!(PanelLayer::Bar as u32, 2);
        assert_eq!(PanelLayer::Top as u32, 3);
        assert_eq!(PanelLayer::Overlay as u32, 4);

        assert_eq!(Edge::None as u32, 0);
        assert_eq!(Edge::Top as u32, 1);
        assert_eq!(Edge::Bottom as u32, 2);
        assert_eq!(Edge::Left as u32, 3);
        assert_eq!(Edge::Right as u32, 4);

        assert_eq!(KeyboardInteractivity::None as u32, 0);
        assert_eq!(KeyboardInteractivity::OnDemand as u32, 1);
        assert_eq!(KeyboardInteractivity::Exclusive as u32, 2);

        assert_eq!(DpmsMode::Off as u32, 0);
        assert_eq!(DpmsMode::On as u32, 1);
        assert_eq!(DpmsMode::Toggle as u32, 2);
    }

    #[cfg(feature = "client")]
    fn assert_client_manager_events() {
        use super::client::kylver_shell_manager_v1::Event as ManagerEvent;

        // Compile-time verification of all client event variants & fields.
        let _assert_manager_events = |ev: ManagerEvent| match ev {
            ManagerEvent::StateSnapshot { json_payload } => {
                let _ = json_payload;
            }
            ManagerEvent::StateSnapshotFd { memfd, byte_size } => {
                let _ = (memfd, byte_size);
            }
            ManagerEvent::ThemeChanged { toml_payload } => {
                let _ = toml_payload;
            }
            ManagerEvent::ThemeChangedFd { memfd, byte_size } => {
                let _ = (memfd, byte_size);
            }
            ManagerEvent::LauncherCommand { action, route } => {
                let _ = (action, route);
            }
            ManagerEvent::BarCommand { action } => {
                let _ = action;
            }
            ManagerEvent::ShellCommand {
                seq,
                target,
                action,
                args_json,
            } => {
                let _ = (seq, target, action, args_json);
            }
            ManagerEvent::ShellCommandFd {
                seq,
                target,
                action,
                memfd,
                byte_size,
            } => {
                let _ = (seq, target, action, memfd, byte_size);
            }
            ManagerEvent::ObservePanel {
                wl_surface_id,
                reply,
            } => {
                let _ = (wl_surface_id, reply);
            }
            ManagerEvent::RequestPanelConsent {
                wl_surface_id,
                client,
                decision,
            }
            | ManagerEvent::RequestLauncherConsent {
                wl_surface_id,
                client,
                decision,
            }
            | ManagerEvent::RequestWindowUpdatesConsent {
                wl_surface_id,
                client,
                decision,
            }
            | ManagerEvent::RequestWindowConsent {
                wl_surface_id,
                client,
                decision,
            }
            | ManagerEvent::RequestXwaylandWindowUpdatesConsent {
                wl_surface_id,
                client,
                decision,
            }
            | ManagerEvent::RequestXwaylandWindowConsent {
                wl_surface_id,
                client,
                decision,
            }
            | ManagerEvent::RequestPanelUpdatesConsent {
                wl_surface_id,
                client,
                decision,
            } => {
                let _ = (wl_surface_id, client, decision);
            }
            ManagerEvent::GpuReset => {}
            ManagerEvent::CaptureCommand { action, args_json } => {
                let _ = (action, args_json);
            }
            ManagerEvent::CaptureEvent { event_json } => {
                let _ = event_json;
            }
            ManagerEvent::DpmsChanged {
                output_name,
                powered,
            } => {
                let _ = (output_name, powered);
            }
            ManagerEvent::LockStateChanged { locked, secure } => {
                let _ = (locked, secure);
            }
            other => assert_client_manager_events_v6_plus(other),
        };
    }

    #[cfg(feature = "client")]
    fn assert_client_manager_events_v6_plus(ev: super::client::kylver_shell_manager_v1::Event) {
        use super::client::kylver_shell_manager_v1::Event as ManagerEvent;
        match ev {
            ManagerEvent::LaunchDesktopApp {
                desktop_id,
                target_workspace,
            } => {
                let _ = (desktop_id, target_workspace);
            }
            ManagerEvent::LaunchDesktopAppTracked {
                request_id_lo,
                request_id_hi,
                desktop_id,
                target_workspace,
            } => {
                let _ = (
                    unpack_u64(request_id_lo, request_id_hi),
                    desktop_id,
                    target_workspace,
                );
            }
            ManagerEvent::HdrPopoverCommand {
                action,
                target_window_id_lo,
                target_window_id_hi,
                output_name,
            } => {
                let _ = (
                    action,
                    unpack_u64(target_window_id_lo, target_window_id_hi),
                    output_name,
                );
            }
            ManagerEvent::HdrStateSnapshot { json_payload } => {
                let _ = json_payload;
            }
            ManagerEvent::HdrStateSnapshotFd { memfd, byte_size } => {
                let _ = (memfd, byte_size);
            }
            ManagerEvent::HdrRevertPending {
                output_name,
                remaining_secs,
                error_message,
            } => {
                let _ = (output_name, remaining_secs, error_message);
            }
            ManagerEvent::KeybindsSnapshot { json_payload } => {
                let _ = json_payload;
            }
            ManagerEvent::KeybindsSnapshotFd { memfd, byte_size } => {
                let _ = (memfd, byte_size);
            }
            _ => {}
        }
    }

    #[cfg(feature = "client")]
    fn assert_client_panel_events() {
        use super::client::kylver_shell_panel_v1::Event as PanelEvent;

        let _assert_panel_events = |ev: PanelEvent| match ev {
            PanelEvent::Configure {
                width,
                height,
                scale_120,
                output_name,
            } => {
                let _ = (width, height, scale_120, output_name);
            }
            PanelEvent::FrameDone {
                slot_idx,
                frame_seq,
            } => {
                let _ = (slot_idx, frame_seq);
            }
            PanelEvent::Closed => {}
            PanelEvent::DesktopVisibility {
                output_name,
                generation,
                visible_mask_lo,
                visible_mask_hi,
                fully_occluded,
            } => {
                let _ = (
                    output_name,
                    generation,
                    visible_mask_lo,
                    visible_mask_hi,
                    fully_occluded,
                );
            }
            PanelEvent::DesktopFrameSample {
                output_name,
                generation,
                now_ms,
                dt_ms,
            } => {
                let _ = (output_name, generation, now_ms, dt_ms);
            }
            PanelEvent::DesktopPresented {
                scene_seq,
                generation,
                completed_tracks_mask_lo,
                completed_tracks_mask_hi,
            } => {
                let _ = (
                    scene_seq,
                    generation,
                    completed_tracks_mask_lo,
                    completed_tracks_mask_hi,
                );
            }
            PanelEvent::DesktopRejected {
                scene_seq,
                generation,
                record_index,
                reason,
            } => {
                let _ = (scene_seq, generation, record_index, reason);
            }
        };
    }

    #[cfg(feature = "client")]
    #[test]
    fn client_rune_surface_bindings_expose_expected_events() {
        use super::client::kylver_rune_surface_manager_v1::{
            Error as ManagerError, Event as ManagerEvent,
        };
        use super::client::kylver_rune_surface_v1::Event as SurfaceEvent;

        assert_eq!(ManagerError::AlreadyAttached as u32, 0);

        let _assert_manager_events = |ev: ManagerEvent| match ev {
            ManagerEvent::GpuReset => {}
        };

        let _assert_surface_events = |ev: SurfaceEvent| match ev {
            SurfaceEvent::FrameDone {
                slot_idx,
                frame_seq,
            } => {
                let _ = (slot_idx, frame_seq);
            }
        };
    }

    #[cfg(feature = "server")]
    #[test]
    fn server_bindings_expose_expected_enums_and_requests() {
        use super::server::kylver_shell_manager_v1::{
            DpmsMode, Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        };
        use super::server::kylver_shell_panel_v1::KylverShellPanelV1;
        use wayland_server::Resource;

        assert_manager_interface(KylverShellManagerV1::interface());
        assert_panel_interface(KylverShellPanelV1::interface());

        assert_eq!(PanelRole::Bar as u32, 0);
        assert_eq!(PanelRole::Notification as u32, 5);
        assert_eq!(PanelLayer::Overlay as u32, 4);
        assert_eq!(Edge::Right as u32, 4);
        assert_eq!(KeyboardInteractivity::Exclusive as u32, 2);
        assert_eq!(DpmsMode::Off as u32, 0);
        assert_eq!(DpmsMode::On as u32, 1);
        assert_eq!(DpmsMode::Toggle as u32, 2);

        assert_server_manager_requests();
        assert_server_panel_requests();
    }

    #[cfg(feature = "server")]
    fn assert_server_manager_requests() {
        use super::server::kylver_shell_manager_v1::Request as ManagerRequest;

        // Compile-time verification of all server request variants & fields.
        let _assert_manager_requests = |req: ManagerRequest| match req {
            ManagerRequest::CreatePanel {
                id,
                surface,
                output,
                role,
                layer,
                panel_id,
            } => {
                let _ = (id, surface, output, role, layer, panel_id);
            }
            ManagerRequest::SwitchWorkspace { workspace_id: _ } => {}
            ManagerRequest::CycleLayout => {}
            ManagerRequest::SetLayout { layout_id: _ } => {}
            ManagerRequest::FocusWindow {
                window_id_lo,
                window_id_hi,
            }
            | ManagerRequest::CloseWindow {
                window_id_lo,
                window_id_hi,
            }
            | ManagerRequest::ToggleFloat {
                window_id_lo,
                window_id_hi,
            } => {
                let _ = unpack_u64(window_id_lo, window_id_hi);
            }
            ManagerRequest::ReloadTheme => {}
            ManagerRequest::ShellReply {
                seq,
                ok,
                json_payload,
            } => {
                let _ = (seq, ok, json_payload);
            }
            ManagerRequest::ShellReplyFd {
                seq,
                ok,
                memfd,
                byte_size,
            } => {
                let _ = (seq, ok, memfd, byte_size);
            }
            ManagerRequest::CaptureRequest { action, args_json } => {
                let _ = (action, args_json);
            }
            ManagerRequest::Destroy | ManagerRequest::QuitSession => {}
            ManagerRequest::SetNightLight {
                enabled,
                temperature_k,
                mode,
            } => {
                let _ = (enabled, temperature_k, mode);
            }
            ManagerRequest::SetDpms { mode, output_name } => {
                let _ = (mode, output_name);
            }
            ManagerRequest::RequestLock => {}
            ManagerRequest::SwitchKeyboardLayout { delta: _ } => {}
            ManagerRequest::SetKeyboardLayoutIndex { index: _ } => {}
            ManagerRequest::SyncAppCatalogFd { memfd, byte_size } => {
                let _ = (memfd, byte_size);
            }
            ManagerRequest::SyncActivitySnapshot { json_payload: _ } => {}
            ManagerRequest::SetWindowHdr { .. }
            | ManagerRequest::SaveWindowHdr { .. }
            | ManagerRequest::ResetWindowHdr { .. }
            | ManagerRequest::SetOutputHdr { .. }
            | ManagerRequest::SetOutputHdrFd { .. }
            | ManagerRequest::SetOutputHdrEnabled { .. }
            | ManagerRequest::ConfirmOutputHdr { .. }
            | ManagerRequest::SetHdrAbCompare { .. }
            | ManagerRequest::LaunchDesktopAppResult { .. } => assert_server_hdr_requests(req),
            ManagerRequest::SwitchWorkspaceOnOutput { .. }
            | ManagerRequest::CycleLayoutOnOutput { .. }
            | ManagerRequest::SetLayoutOnOutput { .. }
            | ManagerRequest::RetryResumeWindow { .. }
            | ManagerRequest::PasteWindow { .. } => assert_server_output_or_window_request(req),
        };
    }

    #[cfg(feature = "server")]
    fn assert_server_output_or_window_request(
        req: super::server::kylver_shell_manager_v1::Request,
    ) {
        use super::server::kylver_shell_manager_v1::Request as ManagerRequest;
        match req {
            ManagerRequest::SwitchWorkspaceOnOutput {
                output_name,
                workspace_id,
            } => {
                let _ = (output_name, workspace_id);
            }
            ManagerRequest::CycleLayoutOnOutput { output_name: _ } => {}
            ManagerRequest::SetLayoutOnOutput {
                output_name,
                layout_id,
            } => {
                let _ = (output_name, layout_id);
            }
            ManagerRequest::RetryResumeWindow {
                window_id_lo,
                window_id_hi,
            }
            | ManagerRequest::PasteWindow {
                window_id_lo,
                window_id_hi,
            } => {
                let _ = unpack_u64(window_id_lo, window_id_hi);
            }
            other => panic!("unexpected manager request: {other:?}"),
        }
    }

    #[cfg(feature = "server")]
    fn assert_server_hdr_requests(req: super::server::kylver_shell_manager_v1::Request) {
        use super::server::kylver_shell_manager_v1::Request as ManagerRequest;
        match req {
            ManagerRequest::SetWindowHdr {
                window_id_lo,
                window_id_hi,
                patch_json,
            } => {
                let _ = (unpack_u64(window_id_lo, window_id_hi), patch_json);
            }
            ManagerRequest::SaveWindowHdr {
                window_id_lo,
                window_id_hi,
                scope,
                label,
                output_scoped,
            } => {
                let _ = (
                    unpack_u64(window_id_lo, window_id_hi),
                    scope,
                    label,
                    output_scoped,
                );
            }
            ManagerRequest::ResetWindowHdr {
                window_id_lo,
                window_id_hi,
                delete_saved,
            } => {
                let _ = (unpack_u64(window_id_lo, window_id_hi), delete_saved);
            }
            ManagerRequest::SetOutputHdr {
                output_name,
                patch_json,
            } => {
                let _ = (output_name, patch_json);
            }
            other => assert_server_manager_requests_output_and_launch(other),
        };
    }

    #[cfg(feature = "server")]
    fn assert_server_manager_requests_output_and_launch(
        req: super::server::kylver_shell_manager_v1::Request,
    ) {
        use super::server::kylver_shell_manager_v1::Request as ManagerRequest;
        match req {
            ManagerRequest::SetOutputHdrFd {
                output_name,
                memfd,
                byte_size,
            } => {
                let _ = (output_name, memfd, byte_size);
            }
            ManagerRequest::SetOutputHdrEnabled {
                output_name,
                enabled,
            } => {
                let _ = (output_name, enabled);
            }
            ManagerRequest::ConfirmOutputHdr { output_name, keep } => {
                let _ = (output_name, keep);
            }
            ManagerRequest::SetHdrAbCompare {
                window_id_lo,
                window_id_hi,
                bypass,
            } => {
                let _ = (unpack_u64(window_id_lo, window_id_hi), bypass);
            }
            ManagerRequest::LaunchDesktopAppResult {
                request_id_lo,
                request_id_hi,
                ok,
                error_message,
            } => {
                let _ = (unpack_u64(request_id_lo, request_id_hi), ok, error_message);
            }
            _ => {}
        }
    }

    #[cfg(feature = "server")]
    fn assert_server_panel_requests() {
        use super::server::kylver_shell_panel_v1::Request as PanelRequest;

        let _assert_panel_requests = |req: PanelRequest| match req {
            PanelRequest::AttachRing { memfd, byte_size } => {
                let _ = (memfd, byte_size);
            }
            PanelRequest::SetGeometry {
                x,
                y,
                width,
                height,
            } => {
                let _ = (x, y, width, height);
            }
            PanelRequest::SetExclusiveZone { edge, size } => {
                let _ = (edge, size);
            }
            PanelRequest::SetKeyboardInteractivity { mode } => {
                let _ = mode;
            }
            PanelRequest::SetVisible { visible } => {
                let _ = visible;
            }
            PanelRequest::CommitFrame {
                slot_idx,
                frame_seq,
                instance_count,
                atlas_dirty_y_start,
                atlas_dirty_y_end,
                atlas_width,
                atlas_height,
                glass_blur_px,
                glass_opacity_u8,
                wants_next_frame,
            } => {
                let _ = (
                    slot_idx,
                    frame_seq,
                    instance_count,
                    atlas_dirty_y_start,
                    atlas_dirty_y_end,
                    atlas_width,
                    atlas_height,
                    glass_blur_px,
                    glass_opacity_u8,
                    wants_next_frame,
                );
            }
            PanelRequest::SetProtected { .. }
            | PanelRequest::CommitDesktopScene { .. }
            | PanelRequest::SetDesktopFrameSubscription { .. }
            | PanelRequest::Destroy => {}
            PanelRequest::SetBlurRect {
                x,
                y,
                width,
                height,
                corner_radius_px,
            } => {
                let _ = (x, y, width, height, corner_radius_px);
            }
        };
    }

    #[cfg(feature = "server")]
    #[test]
    fn server_rune_surface_bindings_expose_expected_requests() {
        use super::server::kylver_rune_surface_manager_v1::{
            Error as ManagerError, Request as ManagerRequest,
        };
        use super::server::kylver_rune_surface_v1::Request as SurfaceRequest;

        assert_eq!(ManagerError::AlreadyAttached as u32, 0);

        let _assert_manager_requests = |req: ManagerRequest| match req {
            ManagerRequest::AttachSurface { id, surface } => {
                let _ = (id, surface);
            }
            ManagerRequest::Destroy => {}
        };

        let _assert_surface_requests = |req: SurfaceRequest| match req {
            SurfaceRequest::AttachRing { memfd, byte_size } => {
                let _ = (memfd, byte_size);
            }
            SurfaceRequest::SetRenderScale { scale_120 } => {
                let _ = scale_120;
            }
            SurfaceRequest::CommitFrame {
                slot_idx,
                frame_seq,
                instance_count,
                atlas_dirty_y_start,
                atlas_dirty_y_end,
                atlas_width,
                atlas_height,
                logical_width,
                logical_height,
                glass_blur_px,
                glass_opacity_u8,
                wants_next_frame,
            } => {
                let _ = (
                    slot_idx,
                    frame_seq,
                    instance_count,
                    atlas_dirty_y_start,
                    atlas_dirty_y_end,
                    atlas_width,
                    atlas_height,
                    logical_width,
                    logical_height,
                    glass_blur_px,
                    glass_opacity_u8,
                    wants_next_frame,
                );
            }
            SurfaceRequest::Destroy => {}
        };
    }

    #[cfg(feature = "server")]
    #[test]
    fn server_frog_color_management_bindings_match_standard_opcodes() {
        use super::frog_color_management::frog_color_managed_surface::{
            FrogColorManagedSurface, Primaries, RenderIntent, Request as SurfaceRequest,
            TransferFunction,
        };
        use super::frog_color_management::frog_color_management_factory_v1::{
            FrogColorManagementFactoryV1, Request as FactoryRequest,
        };
        use wayland_server::Resource;

        let factory = FrogColorManagementFactoryV1::interface();
        assert_eq!(factory.version, 1);
        assert_eq!(factory.requests[0].name, "destroy");
        assert_eq!(factory.requests[1].name, "get_color_managed_surface");

        let surface = FrogColorManagedSurface::interface();
        assert_eq!(surface.version, 1);
        assert_eq!(surface.requests[0].name, "destroy");
        assert_eq!(surface.requests[1].name, "set_known_transfer_function");
        assert_eq!(surface.requests[2].name, "set_known_container_color_volume");
        assert_eq!(surface.requests[3].name, "set_render_intent");
        assert_eq!(surface.requests[4].name, "set_hdr_metadata");
        assert_eq!(surface.events[0].name, "preferred_metadata");

        assert_eq!(TransferFunction::Undefined as u32, 0);
        assert_eq!(TransferFunction::Srgb as u32, 1);
        assert_eq!(TransferFunction::Gamma22 as u32, 2);
        assert_eq!(TransferFunction::St2084Pq as u32, 3);
        assert_eq!(TransferFunction::ScrgbLinear as u32, 4);
        assert_eq!(Primaries::Undefined as u32, 0);
        assert_eq!(Primaries::Rec709 as u32, 1);
        assert_eq!(Primaries::Rec2020 as u32, 2);
        assert_eq!(RenderIntent::Perceptual as u32, 0);

        let _assert_factory = |req: FactoryRequest| match req {
            FactoryRequest::Destroy => {}
            FactoryRequest::GetColorManagedSurface { surface, callback } => {
                let _ = (surface, callback);
            }
        };
        let _assert_surface = |req: SurfaceRequest| match req {
            SurfaceRequest::Destroy => {}
            SurfaceRequest::SetKnownTransferFunction { transfer_function } => {
                let _ = transfer_function;
            }
            SurfaceRequest::SetKnownContainerColorVolume { primaries } => {
                let _ = primaries;
            }
            SurfaceRequest::SetRenderIntent { render_intent } => {
                let _ = render_intent;
            }
            SurfaceRequest::SetHdrMetadata { .. } => {}
        };
    }

    #[cfg(feature = "client")]
    #[test]
    fn client_portal_bridge_bindings_match_expected_schema() {
        use super::client::kylver_portal_bridge_manager_v1::{
            Error as BridgeError, InhibitFlag, KylverPortalBridgeManagerV1, WallpaperTarget,
        };
        use super::client::kylver_portal_inhibit_v1::KylverPortalInhibitV1;
        use super::client::kylver_portal_input_capture_v1::{
            Axis as CaptureAxis, ButtonState as CaptureButtonState, KeyState as CaptureKeyState,
            KylverPortalInputCaptureV1,
        };
        use super::client::kylver_portal_session_monitor_v1::{
            KylverPortalSessionMonitorV1, SessionState,
        };
        use super::client::kylver_portal_wallpaper_request_v1::{
            ErrorCode as WallpaperErrorCode, KylverPortalWallpaperRequestV1,
        };
        use wayland_client::Proxy;

        let manager = KylverPortalBridgeManagerV1::interface();
        assert_eq!(manager.version, 4);
        assert_eq!(manager.requests[0].name, "create_inhibit_handle");
        assert_eq!(manager.requests[1].name, "create_session_monitor");
        assert_eq!(manager.requests[2].name, "destroy");
        assert_eq!(manager.requests[3].name, "set_wallpaper");
        assert_eq!(manager.requests[3].since, 2);
        assert_eq!(manager.requests[4].name, "create_hotkey_session");
        assert_eq!(manager.requests[4].since, 3);
        assert_eq!(manager.requests[5].name, "create_input_capture_session");
        assert_eq!(manager.requests[5].since, 4);

        let ic = KylverPortalInputCaptureV1::interface();
        assert_eq!(ic.version, 1);
        assert_eq!(ic.requests[0].name, "clear_pending_barriers");
        assert_eq!(ic.requests[1].name, "add_barrier");
        assert_eq!(ic.requests[2].name, "commit_barriers");
        assert_eq!(ic.requests[3].name, "enable");
        assert_eq!(ic.requests[4].name, "disable");
        assert_eq!(ic.requests[5].name, "release");
        assert_eq!(ic.requests[6].name, "destroy");
        assert_eq!(ic.events[0].name, "zone");
        assert_eq!(ic.events[1].name, "zones_changed");
        assert_eq!(ic.events[2].name, "barrier_failed");
        assert_eq!(ic.events[3].name, "barriers_committed");
        assert_eq!(ic.events[4].name, "activated");
        assert_eq!(ic.events[5].name, "deactivated");
        assert_eq!(ic.events[6].name, "disabled");
        assert_eq!(ic.events[7].name, "pointer_motion");
        assert_eq!(ic.events[8].name, "pointer_button");
        assert_eq!(ic.events[9].name, "pointer_axis");
        assert_eq!(ic.events[10].name, "pointer_axis_discrete");
        assert_eq!(ic.events[11].name, "pointer_frame");
        assert_eq!(ic.events[12].name, "keyboard_key");
        assert_eq!(ic.events[13].name, "keyboard_modifiers");
        assert_eq!(CaptureAxis::Vertical as u32, 0);
        assert_eq!(CaptureAxis::Horizontal as u32, 1);
        assert_eq!(CaptureButtonState::Released as u32, 0);
        assert_eq!(CaptureButtonState::Pressed as u32, 1);
        assert_eq!(CaptureKeyState::Released as u32, 0);
        assert_eq!(CaptureKeyState::Pressed as u32, 1);

        let inhibit = KylverPortalInhibitV1::interface();
        assert_eq!(inhibit.version, 1);
        assert_eq!(inhibit.requests[0].name, "destroy");

        let monitor = KylverPortalSessionMonitorV1::interface();
        assert_eq!(monitor.version, 1);
        assert_eq!(monitor.events[0].name, "state_changed");
        assert_eq!(monitor.events[1].name, "screensaver_active_changed");
        assert_eq!(monitor.requests[0].name, "query_end_response");
        assert_eq!(monitor.requests[1].name, "destroy");

        let wallpaper = KylverPortalWallpaperRequestV1::interface();
        assert_eq!(wallpaper.version, 1);
        assert_eq!(wallpaper.events[0].name, "done");
        assert_eq!(wallpaper.events[1].name, "failed");
        assert_eq!(wallpaper.requests[0].name, "destroy");

        assert_eq!(InhibitFlag::Logout as u32, 1);
        assert_eq!(InhibitFlag::UserSwitch as u32, 2);
        assert_eq!(InhibitFlag::Suspend as u32, 4);
        assert_eq!(InhibitFlag::Idle as u32, 8);
        assert_eq!(BridgeError::InvalidFlags as u32, 0);
        assert_eq!(BridgeError::LimitExceeded as u32, 1);
        assert_eq!(WallpaperTarget::Background as u32, 1);
        assert_eq!(WallpaperTarget::Lockscreen as u32, 2);
        assert_eq!(WallpaperTarget::Both as u32, 3);
        assert_eq!(WallpaperErrorCode::InvalidTarget as u32, 0);
        assert_eq!(WallpaperErrorCode::InvalidPath as u32, 1);
        assert_eq!(WallpaperErrorCode::UnsupportedFormat as u32, 2);
        assert_eq!(WallpaperErrorCode::FileTooLarge as u32, 3);
        assert_eq!(WallpaperErrorCode::ApplyFailed as u32, 4);
        assert_eq!(WallpaperErrorCode::LimitExceeded as u32, 5);
        assert_eq!(SessionState::Running as u32, 1);
        assert_eq!(SessionState::QueryEnd as u32, 2);
        assert_eq!(SessionState::Ending as u32, 3);
    }

    #[cfg(feature = "server")]
    #[test]
    fn server_portal_bridge_bindings_match_expected_schema() {
        use super::server::kylver_portal_bridge_manager_v1::InputCaptureCapability;
        use super::server::kylver_portal_bridge_manager_v1::{
            InhibitFlag, KylverPortalBridgeManagerV1, Request as ManagerRequest, WallpaperTarget,
        };
        use super::server::kylver_portal_inhibit_v1::KylverPortalInhibitV1;
        use super::server::kylver_portal_input_capture_v1::KylverPortalInputCaptureV1;
        use super::server::kylver_portal_session_monitor_v1::{
            KylverPortalSessionMonitorV1, SessionState,
        };
        use super::server::kylver_portal_wallpaper_request_v1::{
            ErrorCode as WallpaperErrorCode, KylverPortalWallpaperRequestV1,
        };
        use wayland_server::Resource;

        let manager = KylverPortalBridgeManagerV1::interface();
        assert_eq!(manager.version, 4);
        assert_eq!(manager.requests[0].name, "create_inhibit_handle");
        assert_eq!(manager.requests[1].name, "create_session_monitor");
        assert_eq!(manager.requests[2].name, "destroy");
        assert_eq!(manager.requests[3].name, "set_wallpaper");
        assert_eq!(manager.requests[3].since, 2);
        assert_eq!(manager.requests[4].name, "create_hotkey_session");
        assert_eq!(manager.requests[4].since, 3);
        assert_eq!(manager.requests[5].name, "create_input_capture_session");
        assert_eq!(manager.requests[5].since, 4);

        assert_eq!(KylverPortalInhibitV1::interface().version, 1);
        assert_eq!(KylverPortalSessionMonitorV1::interface().version, 1);
        assert_eq!(KylverPortalWallpaperRequestV1::interface().version, 1);
        assert_eq!(KylverPortalInputCaptureV1::interface().version, 1);
        assert_eq!(InputCaptureCapability::Keyboard as u32, 1);
        assert_eq!(InputCaptureCapability::Pointer as u32, 2);
        assert_eq!(InputCaptureCapability::Touchscreen as u32, 4);
        assert_eq!(InhibitFlag::Logout as u32, 1);
        assert_eq!(InhibitFlag::UserSwitch as u32, 2);
        assert_eq!(InhibitFlag::Suspend as u32, 4);
        assert_eq!(InhibitFlag::Idle as u32, 8);
        assert_eq!(WallpaperTarget::Background as u32, 1);
        assert_eq!(WallpaperTarget::Lockscreen as u32, 2);
        assert_eq!(WallpaperTarget::Both as u32, 3);
        assert_eq!(WallpaperErrorCode::InvalidTarget as u32, 0);
        assert_eq!(WallpaperErrorCode::LimitExceeded as u32, 5);
        assert_eq!(SessionState::Running as u32, 1);
        assert_eq!(SessionState::QueryEnd as u32, 2);
        assert_eq!(SessionState::Ending as u32, 3);

        let _assert_manager = |req: ManagerRequest| match req {
            ManagerRequest::CreateInhibitHandle {
                id,
                app_id,
                reason,
                flags,
            } => {
                let _ = (id, app_id, reason, flags);
            }
            ManagerRequest::CreateSessionMonitor { id } => {
                let _ = id;
            }
            ManagerRequest::SetWallpaper {
                id,
                app_id,
                path,
                target,
            } => {
                let _ = (id, app_id, path, target);
            }
            ManagerRequest::CreateHotkeySession { id, app_id } => {
                let _ = (id, app_id);
            }
            ManagerRequest::CreateInputCaptureSession {
                id,
                app_id,
                capabilities,
            } => {
                let _ = (id, app_id, capabilities);
            }
            ManagerRequest::Destroy => {}
        };
    }

    #[cfg(feature = "client")]
    #[test]
    fn client_xx_hotkey_bindings_match_expected_schema() {
        use super::client::xx_hotkey_manager_v1::{Error as ManagerError, XxHotkeyManagerV1};
        use super::client::xx_hotkey_v1::{DenyReason, Modifier, XxHotkeyV1};
        use wayland_client::Proxy;

        let mgr = XxHotkeyManagerV1::interface();
        assert_eq!(mgr.version, 1);
        assert_eq!(mgr.requests[0].name, "set_app_id");
        assert_eq!(mgr.requests[1].name, "create_hotkey");
        assert_eq!(mgr.requests[2].name, "destroy");

        let hk = XxHotkeyV1::interface();
        assert_eq!(hk.version, 1);
        assert_eq!(hk.requests[0].name, "set_description");
        assert_eq!(hk.requests[1].name, "set_key_trigger");
        assert_eq!(hk.requests[2].name, "set_button_trigger");
        assert_eq!(hk.requests[3].name, "destroy");
        assert_eq!(hk.events[0].name, "triggered");
        assert_eq!(hk.events[1].name, "released");
        assert_eq!(hk.events[2].name, "revoked");

        assert_eq!(ManagerError::LimitExceeded as u32, 0);
        assert_eq!(ManagerError::InvalidAppId as u32, 1);
        assert_eq!(Modifier::Shift as u32, 1);
        assert_eq!(Modifier::Ctrl as u32, 2);
        assert_eq!(Modifier::Alt as u32, 4);
        assert_eq!(Modifier::Super as u32, 8);
        assert_eq!(DenyReason::NotPermitted as u32, 0);
        assert_eq!(DenyReason::AlreadyBound as u32, 1);
        assert_eq!(DenyReason::Revoked as u32, 2);
        assert_eq!(DenyReason::Unknown as u32, 3);
    }

    #[cfg(feature = "server")]
    #[test]
    fn server_xx_hotkey_and_portal_hotkey_bindings_match_expected_schema() {
        use super::server::kylver_portal_hotkey_session_v1::{
            DenyReason as PortalDenyReason, KylverPortalHotkeySessionV1,
        };
        use super::server::xx_hotkey_manager_v1::XxHotkeyManagerV1;
        use super::server::xx_hotkey_v1::{DenyReason, XxHotkeyV1};
        use wayland_server::Resource;

        assert_eq!(XxHotkeyManagerV1::interface().version, 1);
        assert_eq!(XxHotkeyV1::interface().version, 1);
        assert_eq!(DenyReason::AlreadyBound as u32, 1);
        assert_eq!(DenyReason::NotPermitted as u32, 0);

        let sess = KylverPortalHotkeySessionV1::interface();
        assert_eq!(sess.version, 1);
        assert_eq!(sess.requests[0].name, "bind_shortcut");
        assert_eq!(sess.requests[1].name, "unbind_shortcut");
        assert_eq!(sess.requests[2].name, "clear_shortcuts");
        assert_eq!(sess.requests[3].name, "destroy");
        assert_eq!(sess.events[0].name, "bound");
        assert_eq!(sess.events[1].name, "bind_failed");
        assert_eq!(sess.events[2].name, "activated");
        assert_eq!(sess.events[3].name, "deactivated");
        assert_eq!(sess.events[4].name, "revoked");
        assert_eq!(PortalDenyReason::AlreadyBound as u32, 1);
    }

    #[cfg(feature = "client")]
    #[test]
    fn client_virtual_input_bindings_match_expected_schema() {
        use super::client::{
            zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
            zwlr_virtual_pointer_v1::{Error as VirtualPointerError, ZwlrVirtualPointerV1},
            zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
            zwp_virtual_keyboard_v1::{Error as VirtualKeyboardError, ZwpVirtualKeyboardV1},
        };
        use wayland_client::Proxy;

        let vp_mgr = ZwlrVirtualPointerManagerV1::interface();
        assert_eq!(vp_mgr.version, 2);
        assert_eq!(vp_mgr.requests[0].name, "create_virtual_pointer");
        assert_eq!(vp_mgr.requests[1].name, "destroy");
        assert_eq!(
            vp_mgr.requests[2].name,
            "create_virtual_pointer_with_output"
        );

        let vp = ZwlrVirtualPointerV1::interface();
        assert_eq!(vp.version, 2);
        assert_eq!(vp.requests[0].name, "motion");
        assert_eq!(vp.requests[1].name, "motion_absolute");
        assert_eq!(vp.requests[2].name, "button");
        assert_eq!(vp.requests[3].name, "axis");
        assert_eq!(vp.requests[4].name, "frame");
        assert_eq!(vp.requests[5].name, "axis_source");
        assert_eq!(vp.requests[6].name, "axis_stop");
        assert_eq!(vp.requests[7].name, "axis_discrete");
        assert_eq!(vp.requests[8].name, "destroy");
        assert_eq!(VirtualPointerError::InvalidAxis as u32, 0);
        assert_eq!(VirtualPointerError::InvalidAxisSource as u32, 1);

        let vk_mgr = ZwpVirtualKeyboardManagerV1::interface();
        assert_eq!(vk_mgr.version, 1);
        assert_eq!(vk_mgr.requests[0].name, "create_virtual_keyboard");

        let vk = ZwpVirtualKeyboardV1::interface();
        assert_eq!(vk.version, 1);
        assert_eq!(vk.requests[0].name, "keymap");
        assert_eq!(vk.requests[1].name, "key");
        assert_eq!(vk.requests[2].name, "modifiers");
        assert_eq!(vk.requests[3].name, "destroy");
        assert_eq!(VirtualKeyboardError::NoKeymap as u32, 0);
    }

    #[cfg(feature = "client")]
    #[test]
    fn xdg_session_management_client_bindings_match_spec() {
        use super::client::{
            xdg_session_manager_v1::{Error as ManagerError, Reason, XdgSessionManagerV1},
            xdg_session_v1::{Error as SessionError, XdgSessionV1},
            xdg_toplevel_session_v1::XdgToplevelSessionV1,
        };
        use wayland_client::Proxy;

        let mgr = XdgSessionManagerV1::interface();
        assert_eq!(mgr.name, "xdg_session_manager_v1");
        assert_eq!(mgr.version, 1);
        assert_eq!(mgr.requests[0].name, "destroy");
        assert_eq!(mgr.requests[1].name, "get_session");
        assert_eq!(ManagerError::InUse as u32, 1);
        assert_eq!(ManagerError::InvalidSessionId as u32, 2);
        assert_eq!(ManagerError::InvalidReason as u32, 3);
        assert_eq!(Reason::Launch as u32, 1);
        assert_eq!(Reason::Recover as u32, 2);
        assert_eq!(Reason::SessionRestore as u32, 3);

        let sess = XdgSessionV1::interface();
        assert_eq!(sess.name, "xdg_session_v1");
        assert_eq!(sess.version, 1);
        assert_eq!(sess.requests[0].name, "destroy");
        assert_eq!(sess.requests[1].name, "remove");
        assert_eq!(sess.requests[2].name, "add_toplevel");
        assert_eq!(sess.requests[3].name, "restore_toplevel");
        assert_eq!(sess.requests[4].name, "remove_toplevel");
        assert_eq!(sess.events[0].name, "created");
        assert_eq!(sess.events[1].name, "restored");
        assert_eq!(sess.events[2].name, "replaced");
        assert_eq!(SessionError::NameInUse as u32, 1);
        assert_eq!(SessionError::AlreadyMapped as u32, 2);
        assert_eq!(SessionError::InvalidName as u32, 3);
        assert_eq!(SessionError::AlreadyAdded as u32, 4);

        let tl = XdgToplevelSessionV1::interface();
        assert_eq!(tl.name, "xdg_toplevel_session_v1");
        assert_eq!(tl.version, 1);
        assert_eq!(tl.requests[0].name, "destroy");
        assert_eq!(tl.requests[1].name, "rename");
        assert_eq!(tl.events[0].name, "restored");
    }
}
