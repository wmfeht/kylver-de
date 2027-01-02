// SPDX-License-Identifier: MIT

mod alpha_modifier;
mod background_effect;
mod layer_shell;
mod seat_security;
mod session_management;
mod shell_protocol;
mod toplevel_icon;
mod toplevel_tag;
mod wayland_frame_pacing;
mod wayland_output_color;
mod wayland_presentation_syncobj;
mod workspace_toplevel_mgmt;
mod xdg_lifecycle;

use tear_host::{ErasedTest, serve_tests};

fn main() {
    let tests: Vec<Box<dyn ErasedTest>> = vec![
        Box::new(xdg_lifecycle::XdgLifecycleTest),
        Box::new(seat_security::SeatSecurityTest),
        Box::new(shell_protocol::ShellProtocolTest),
        Box::new(layer_shell::LayerShellTest),
        Box::new(background_effect::BackgroundEffectTest),
        Box::new(alpha_modifier::AlphaModifierTest),
        Box::new(toplevel_icon::ToplevelIconTest),
        Box::new(toplevel_tag::ToplevelTagTest),
        Box::new(session_management::SessionManagementTest),
        Box::new(workspace_toplevel_mgmt::WorkspaceToplevelMgmtTest),
        Box::new(wayland_output_color::WaylandOutputColorTest),
        Box::new(wayland_presentation_syncobj::WaylandPresentationSyncobjTest),
        Box::new(wayland_frame_pacing::WaylandFramePacingTest),
    ];
    if let Err(err) = serve_tests(tests) {
        eprintln!("kylver-tear-wayland-core host error: {err}");
        std::process::exit(1);
    }
}
