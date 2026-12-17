// SPDX-License-Identifier: MIT

//! Built-in Rune `--scene` presets for the headless Kylver shell harness.
//!
//! Each scene dispatches `"scene"` via [`kylver_shell_core::ShellComponent::on_command`] on
//! [`ComponentHost`], keeping scenes thread-isolated and compatible with parallel `cargo test` runs.

use kylver_shell_core::ComponentHost;

fn run_scene(host: &mut ComponentHost, name: &str) {
    let _ = host
        .component
        .on_command("scene", &[name.to_owned()], &host.dispatcher);
}

fn scene_bar(host: &mut ComponentHost) {
    run_scene(host, "bar");
}

fn scene_bar_floating(host: &mut ComponentHost) {
    run_scene(host, "bar-floating");
}

fn scene_bar_bottom(host: &mut ComponentHost) {
    run_scene(host, "bar-bottom");
}

fn scene_bar_left(host: &mut ComponentHost) {
    run_scene(host, "bar-left");
}

fn scene_bar_right(host: &mut ComponentHost) {
    run_scene(host, "bar-right");
}

fn scene_bar_notch(host: &mut ComponentHost) {
    run_scene(host, "bar-notch");
}

fn scene_bar_luau_full(host: &mut ComponentHost) {
    run_scene(host, "bar-luau-full");
}

fn scene_panel_audio(host: &mut ComponentHost) {
    run_scene(host, "panel-audio");
}

fn scene_panel_network(host: &mut ComponentHost) {
    run_scene(host, "panel-network");
}

fn scene_panel_power(host: &mut ComponentHost) {
    run_scene(host, "panel-power");
}

fn scene_panel_notifications(host: &mut ComponentHost) {
    run_scene(host, "panel-notifications");
}

fn scene_panel_tray(host: &mut ComponentHost) {
    run_scene(host, "panel-tray");
}

fn scene_panel_capture(host: &mut ComponentHost) {
    run_scene(host, "panel-capture");
}

fn scene_panel_monitor(host: &mut ComponentHost) {
    run_scene(host, "panel-monitor");
}

fn scene_panel_bluetooth(host: &mut ComponentHost) {
    run_scene(host, "panel-bluetooth");
}

fn scene_panel_media(host: &mut ComponentHost) {
    run_scene(host, "panel-media");
}

fn scene_panel_clock(host: &mut ComponentHost) {
    run_scene(host, "panel-clock");
}

fn scene_panel_keyboard_layout(host: &mut ComponentHost) {
    run_scene(host, "panel-keyboard-layout");
}

fn scene_modal_wallpaper(host: &mut ComponentHost) {
    run_scene(host, "modal-wallpaper");
}

fn scene_modal_clipboard(host: &mut ComponentHost) {
    run_scene(host, "modal-clipboard");
}

fn scene_modal_theme_picker(host: &mut ComponentHost) {
    run_scene(host, "modal-theme-picker");
}

fn scene_modal_emojis(host: &mut ComponentHost) {
    run_scene(host, "modal-emojis");
}

fn scene_hud_osd(host: &mut ComponentHost) {
    run_scene(host, "hud-osd");
}

fn scene_toasts(host: &mut ComponentHost) {
    run_scene(host, "toasts");
}

fn scene_launcher(host: &mut ComponentHost) {
    run_scene(host, "launcher");
}

fn scene_recording(host: &mut ComponentHost) {
    run_scene(host, "recording");
}

/// Single named Rune `--scene` entry pairing a scene slug with its [`ComponentHost`] mutator.
pub type SceneEntry = (&'static str, fn(&mut ComponentHost));

/// Complete table of named Rune `--scene` presets exposed by `kylver-shell-harness`.
pub const SCENES: &[SceneEntry] = &[
    ("bar", scene_bar),
    ("bar-floating", scene_bar_floating),
    ("bar-bottom", scene_bar_bottom),
    ("bar-left", scene_bar_left),
    ("bar-right", scene_bar_right),
    ("bar-notch", scene_bar_notch),
    ("bar-luau-full", scene_bar_luau_full),
    ("panel-audio", scene_panel_audio),
    ("panel-network", scene_panel_network),
    ("panel-power", scene_panel_power),
    ("panel-notifications", scene_panel_notifications),
    ("panel-tray", scene_panel_tray),
    ("panel-capture", scene_panel_capture),
    ("panel-monitor", scene_panel_monitor),
    ("panel-bluetooth", scene_panel_bluetooth),
    ("panel-media", scene_panel_media),
    ("panel-clock", scene_panel_clock),
    ("panel-keyboard-layout", scene_panel_keyboard_layout),
    ("modal-wallpaper", scene_modal_wallpaper),
    ("modal-clipboard", scene_modal_clipboard),
    ("modal-theme-picker", scene_modal_theme_picker),
    ("modal-emojis", scene_modal_emojis),
    ("hud-osd", scene_hud_osd),
    ("toasts", scene_toasts),
    ("launcher", scene_launcher),
    ("recording", scene_recording),
];
