// SPDX-License-Identifier: MIT

mod data_control;
mod ime_vkb;
mod local_box;
mod pointer_warp;
mod shortcuts_inhibit;
mod toplevel_drag;
mod wire;
mod xwayland;

use tear_host::{ErasedTest, serve_tests};

fn main() {
    let tests: Vec<Box<dyn ErasedTest>> = vec![
        Box::new(ime_vkb::ImeVkbTest),
        Box::new(data_control::DataControlTest),
        Box::new(xwayland::XWaylandBridgeTest),
        Box::new(shortcuts_inhibit::ShortcutsInhibitTest),
        Box::new(toplevel_drag::ToplevelDragTest),
        Box::new(pointer_warp::PointerWarpTest),
    ];
    if let Err(err) = serve_tests(tests) {
        eprintln!("kylver-tear-wayland-input host error: {err}");
        std::process::exit(1);
    }
}
