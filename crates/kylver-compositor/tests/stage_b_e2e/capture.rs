// SPDX-License-Identifier: MIT

//! Capture panels, live display probes and asynchronous screenshot completion.

use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};

use image::RgbaImage;
use kylver_compositor::{
    backend::scene::StageBRenderOptions,
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
};
use kylver_protocol::{
    ipc::{CaptureAction, CaptureEventPayload, CaptureOverlayMode, CaptureTarget},
    wayland::client::kylver_shell_manager_v1::{PanelLayer, PanelRole},
};

use super::{
    clients::{Client, Server},
    panels::{MountedPanel, OPAQUE, PanelSpec, Shell},
    render::{FORMAT, Gpu, Target, bright_ssd, count_pixels, pixel_at},
};

pub(super) fn top_bar(width: u32) -> PanelSpec {
    PanelSpec {
        key: "top-bar",
        layer: PanelLayer::Bar,
        role: PanelRole::Bar,
        geom: (0, 0, width, 28),
        bg: [0.10, 0.28, 0.90, 1.0],
        label: "BAR",
        glass: OPAQUE,
        visible: true,
    }
}

pub(super) const OVERLAY: PanelSpec = PanelSpec {
    key: CAPTURE_OVERLAY_PANEL_KEY,
    layer: PanelLayer::Overlay,
    role: PanelRole::Panel,
    geom: (40, 88, 90, 70),
    bg: [0.96, 0.06, 0.06, 1.0],
    label: "OVERLAY",
    glass: OPAQUE,
    visible: true,
};

pub(super) const HUD: PanelSpec = PanelSpec {
    key: CAPTURE_HUD_PANEL_KEY,
    layer: PanelLayer::Overlay,
    role: PanelRole::Hud,
    geom: (160, 88, 90, 70),
    bg: [0.95, 0.05, 0.90, 1.0],
    label: "REC",
    glass: OPAQUE,
    visible: true,
};

pub(super) fn modal(
    (width, height): (u32, u32),
    bg: [f32; 4],
    label: &'static str,
    visible: bool,
) -> PanelSpec {
    PanelSpec {
        key: CAPTURE_OVERLAY_PANEL_KEY,
        layer: PanelLayer::Overlay,
        role: PanelRole::Modal,
        geom: (0, 0, width, height),
        bg,
        label,
        glass: OPAQUE,
        visible,
    }
}

pub(super) fn popover(geom: (i32, i32, u32, u32), bg: [f32; 4], label: &'static str) -> PanelSpec {
    PanelSpec {
        key: "luau-panel",
        layer: PanelLayer::Top,
        role: PanelRole::Panel,
        geom,
        bg,
        label,
        glass: OPAQUE,
        visible: true,
    }
}

pub(super) fn assert_live_overlays(server: &mut Server, gpu: &mut Gpu, target: &Target) {
    gpu.render(server, target, StageBRenderOptions::display())
        .expect("render live display frame");
    let rgba = gpu.read(target).expect("readback display frame");
    let live_overlay_px = pixel_at(&rgba, target.size.0, 85, 125);
    let live_hud_px = pixel_at(&rgba, target.size.0, 205, 125);
    let overlap = pixel_at(&rgba, target.size.0, 235, 125);
    assert!(
        overlap[2] > 200 && overlap[0] < 100,
        "the blue popup must cover the magenta recording HUD, got {overlap:?}"
    );
    assert!(
        live_overlay_px[0] > 220 && live_overlay_px[0] > live_overlay_px[1].saturating_add(140),
        "live display must show red capture-overlay, got {live_overlay_px:?}"
    );
    assert!(
        live_hud_px[0] > 220
            && live_hud_px[2] > 200
            && live_hud_px[0] > live_hud_px[1].saturating_add(140),
        "live display must show magenta capture-hud, got {live_hud_px:?}"
    );
}

pub(super) fn assert_captured_desktop(img: &RgbaImage) {
    let under_overlay = img.get_pixel(85, 125).0;
    let under_hud = img.get_pixel(205, 125).0;
    assert!(
        under_overlay[1] > 190 && under_overlay[0] < 60,
        "capture-overlay must be excluded, revealing emerald window pixels, got {under_overlay:?}"
    );
    assert!(
        under_hud[1] > 190 && under_hud[0] < 60 && under_hud[2] < 130,
        "capture-hud must be excluded, revealing emerald window pixels, got {under_hud:?}"
    );
    let bar_px = img.get_pixel(260, 14).0;
    assert!(
        bar_px[2] > 200 && bar_px[2] > bar_px[0].saturating_add(100),
        "normal top-bar shell panel must remain in captured PNG, got {bar_px:?}"
    );
    let ssd_bright = count_pixels(img, img.width(), (34..266, 48..72), bright_ssd);
    assert!(
        ssd_bright > 15,
        "SSD titlebar chrome must be captured intact in PNG, got {ssd_bright} bright pixels"
    );
}

pub(super) fn process(server: &mut Server, gpu: &mut Gpu, target: Option<&Target>) {
    server.state.process_wgpu_captures(
        &mut gpu.scene,
        &mut gpu.panels,
        target.map(|t| (&t.texture, FORMAT, t.size)),
        false,
    );
}

pub(super) fn fullscreen_png(
    server: &mut Server,
    gpu: &mut Gpu,
    target: &Target,
    filename: &str,
) -> RgbaImage {
    let dir = tempfile::tempdir().expect("capture tempdir");
    let png_path = dir.path().join(filename);
    let _ = server
        .state
        .execute_capture_action(CaptureAction::Screenshot {
            target: CaptureTarget::FullScreen,
            include_cursor: false,
            copy_to_clipboard: false,
            save_path: Some(png_path.to_string_lossy().into_owned()),
            annotate: false,
        })
        .expect("queue screenshot");
    process(server, gpu, Some(target));
    saved_png(server, &png_path, target.size, "decode captured PNG")
}

fn saved_png(server: &mut Server, path: &Path, size: (u32, u32), decode: &str) -> RgbaImage {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saved = false;
    while Instant::now() < deadline {
        if server
            .state
            .capture
            .poll_completions()
            .into_iter()
            .any(|ev| {
                matches!(ev, CaptureEventPayload::ScreenshotSaved { width, height, .. }
                if width == size.0 && height == size.1)
            })
        {
            saved = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(saved, "ScreenshotSaved completion event did not arrive");
    let img = image::open(path).expect(decode).to_rgba8();
    assert_eq!(img.dimensions(), size);
    img
}

pub(super) fn request_freeze(server: &mut Server, message: &str) {
    let _ = server
        .state
        .execute_capture_action(CaptureAction::Overlay {
            mode: Some(CaptureOverlayMode::Screenshot),
        })
        .expect(message);
}

pub(super) fn assert_freeze_before_focus(
    server: &mut Server,
    shell: &mut Client<Shell>,
    gpu: &mut Gpu,
) {
    // Print / Mod+Shift+S must snapshot the popover before shell focus can dismiss it.
    request_freeze(server, "queue frozen capture overlay");
    shell.pump(server);
    assert!(
        server.state.capture.has_pending_freeze(),
        "Screenshot overlay must arm PendingFreeze before opening overlay"
    );
    assert!(
        shell.events.capture_commands.is_empty(),
        "capture_command(overlay) must wait until the frozen snapshot has been captured"
    );
    process(server, gpu, None);
    shell.pump(server);
    assert!(server.state.capture.is_frozen());
    assert_eq!(
        shell.events.capture_commands,
        vec![("overlay".to_owned(), r#"{"mode":"screenshot"}"#.to_owned())]
    );
}

pub(super) fn dismiss_popover(
    server: &mut Server,
    shell: &mut Client<Shell>,
    popover: &MountedPanel,
    overlay: &MountedPanel,
) {
    popover.panel.set_visible(0);
    overlay.panel.set_visible(1);
    shell.pump(server);
}

pub(super) fn assert_frozen_crop(server: &mut Server, gpu: &mut Gpu) {
    let dir = tempfile::tempdir().expect("frozen capture tempdir");
    let png_path = dir.path().join("frozen-popover.png");
    let _ = server
        .state
        .execute_capture_action(CaptureAction::Screenshot {
            target: CaptureTarget::Region {
                x: 60,
                y: 40,
                width: 200,
                height: 120,
            },
            include_cursor: false,
            copy_to_clipboard: false,
            save_path: Some(png_path.to_string_lossy().into_owned()),
            annotate: false,
        })
        .expect("queue region screenshot against frozen frame");
    process(server, gpu, None);
    assert!(
        !server.state.capture.is_frozen(),
        "frozen state must release immediately after screenshot drains and overlay is hidden"
    );
    let img = saved_png(server, &png_path, (200, 120), "decode frozen popover PNG");
    let px = img.get_pixel(20, 20).0;
    assert!(
        px[0] > 230 && px[2] > 220 && px[1] < 100,
        "saved PNG must capture full-brightness frozen magenta popover without overlay scrim, got {px:?}"
    );
}
