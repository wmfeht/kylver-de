// SPDX-License-Identifier: MIT

mod desktop_permissions;
mod desktop_widgets_editor;
mod kit_scrollbar;
mod local_box;
mod settings_state;
mod shell_core;
mod shell_overlays;
mod ssd_state;
mod start_menu;

use tear_host::{ErasedTest, serve_tests};

fn main() {
    let tests: Vec<Box<dyn ErasedTest>> = vec![
        Box::new(start_menu::StartMenuTest),
        Box::new(settings_state::SettingsStateTest),
        Box::new(ssd_state::SsdStateTest),
        Box::new(shell_core::ShellCoreTest),
        Box::new(shell_overlays::ShellOverlaysTest),
        Box::new(kit_scrollbar::KitScrollbarTest),
        Box::new(desktop_permissions::DesktopPermissionsTest),
        Box::new(desktop_widgets_editor::DesktopWidgetsEditorTest),
    ];
    if let Err(err) = serve_tests(tests) {
        eprintln!("kylver-tear-ui host error: {err}");
        std::process::exit(1);
    }
}
