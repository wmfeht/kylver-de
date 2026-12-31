// SPDX-License-Identifier: MIT

mod image_capture;
mod local_box;
mod portal_global_shortcuts;
mod portal_inhibit;
mod portal_input_capture;
mod portal_remote_desktop;
mod portal_screencast;
mod portal_wallpaper;
mod session_lock_idle;
mod wayland_util;

use tear_host::{ErasedTest, serve_tests};

fn main() {
    let tests: Vec<Box<dyn ErasedTest>> = vec![
        Box::new(image_capture::WaylandImageCaptureTest),
        Box::new(session_lock_idle::WaylandSessionLockIdleTest),
        Box::new(portal_screencast::PortalScreencastPipewireTest),
        Box::new(portal_inhibit::PortalInhibitTest),
        Box::new(portal_wallpaper::PortalWallpaperTest),
        Box::new(portal_global_shortcuts::PortalGlobalShortcutsTest),
        Box::new(portal_remote_desktop::PortalRemoteDesktopTest),
        Box::new(portal_input_capture::PortalInputCaptureTest),
    ];
    if let Err(err) = serve_tests(tests) {
        eprintln!("kylver-tear-portal-capture host error: {err}");
        std::process::exit(1);
    }
}
