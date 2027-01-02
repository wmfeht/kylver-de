// SPDX-License-Identifier: MIT

mod capture;
mod ctm;
mod desktop_widgets;
mod direct_scanout;
mod gpu_pure;
mod ipc_headless;
mod local_box;
mod monitors;
mod perf;
mod ssd_input;
mod wallpaper;
mod wayland_frame_pacing;
mod wayland_output_color;
mod wayland_presentation_syncobj;

use tear_host::{ErasedTest, serve_tests};

fn main() {
    let tests: Vec<Box<dyn ErasedTest>> = vec![
        Box::new(monitors::MonitorsTest),
        Box::new(ctm::CtmTest),
        Box::new(perf::PerfTest),
        Box::new(ssd_input::SsdInputTest),
        Box::new(ipc_headless::IpcHeadlessTest),
        Box::new(capture::CaptureTest),
        Box::new(wallpaper::WallpaperMiscTest),
        Box::new(direct_scanout::DirectScanoutTest),
        Box::new(gpu_pure::GpuPureTest),
        Box::new(wayland_output_color::WaylandOutputColorTest),
        Box::new(wayland_presentation_syncobj::WaylandPresentationSyncobjTest),
        Box::new(wayland_frame_pacing::WaylandFramePacingTest),
        Box::new(desktop_widgets::DesktopWidgetsTest),
    ];
    if let Err(err) = serve_tests(tests) {
        eprintln!("kylver-tear-compositor host error: {err}");
        std::process::exit(1);
    }
}
