// SPDX-License-Identifier: MIT

mod alpha_modifier;
mod background_effect;
mod desktop_widgets;
mod layer_shell;
mod local_box;
mod seat_security;
mod session_management;
mod shell_protocol;
mod toplevel_icon;
mod toplevel_tag;
mod wl_pump;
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
        Box::new(desktop_widgets::DesktopWidgetsTest),
    ];
    if let Err(err) = serve_tests(tests) {
        eprintln!("kylver-tear-wayland-core host error: {err}");
        std::process::exit(1);
    }
}
