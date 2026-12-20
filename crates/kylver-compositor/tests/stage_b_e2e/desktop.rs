// SPDX-License-Identifier: MIT

//! Sandboxed layouts and pixel expectations for the golden desktop and GPU recovery.

use std::fs;

use kylver_compositor::backend::scene::StageBRenderOptions;
use kylver_tokens::ThemeOverride;

use super::{
    clients::Server,
    render::{Gpu, Target, bright_ssd, count_pixels, pixel_at},
};

fn layout(scale: &str, rotation: &str) -> String {
    format!(
        r#"--!strict
local Layout = {{}}
function Layout.compute(ctx)
	local poses = {{}}
	for i, win in ipairs(ctx.windows) do
		if not win.floating then
			poses[win.id] = {{
				rect = {{ x = 16, y = 16, width = 140, height = 160 }},
				scale = {scale},
				anchor = {{ x = 0.5, y = 0.5 }},
				rotation = {rotation},
				z_index = i - 1,
				opacity = 1.0,
				decorations = "tiling_border",
			}}
		end
	end
	return poses
end
return Layout
"#
    )
}

pub(super) fn layouts() -> tempfile::TempDir {
    let layout_dir = tempfile::tempdir().expect("layouts tempdir");
    let flat_dir = layout_dir.path().join("flat");
    let tilted_dir = layout_dir.path().join("tilted");
    fs::create_dir_all(&flat_dir).expect("create flat layout dir");
    fs::create_dir_all(&tilted_dir).expect("create tilted layout dir");
    fs::write(
        flat_dir.join("manifest.toml"),
        "id = \"test.flat\"\nname = \"Flat\"\nversion = \"0.1.0\"\nkind = \"layout\"\nentry = \"layout.luau\"\n",
    )
    .expect("write flat manifest");
    fs::write(flat_dir.join("layout.luau"), layout("1.0", "0.0")).expect("write flat layout");
    fs::write(
        tilted_dir.join("manifest.toml"),
        "id = \"test.tilted\"\nname = \"Tilted\"\nversion = \"0.1.0\"\nkind = \"layout\"\nentry = \"layout.luau\"\n",
    )
    .expect("write tilted manifest");
    fs::write(tilted_dir.join("layout.luau"), layout("0.72", "0.45")).expect("write tilted layout");
    layout_dir
}

fn set_roundness(server: &mut Server, roundness: f32) {
    let _ = server.state.theme_store.apply_override(&ThemeOverride {
        roundness: Some(roundness),
        ..Default::default()
    });
}

pub(super) fn assert_desktop(server: &mut Server, gpu: &mut Gpu, target: &Target) -> Vec<u8> {
    set_roundness(server, 1.0);
    let report = gpu
        .render(server, target, StageBRenderOptions::display())
        .expect("render full Stage B desktop frame");
    assert_eq!(report.dirty_panels_encoded, 1);
    assert!(
        report.blur_stats.blur_passes_executed >= 1,
        "frosted panel (blur_px=12) must execute backdrop blur pass"
    );
    let rgba = gpu.read(target).expect("readback 100% roundness frame");
    let (width, height) = target.size;
    assert_canvas(pixel_at(&rgba, width, width - 4, height - 4));
    let tiled_px = pixel_at(&rgba, width, 70, 70);
    assert!(
        tiled_px[0] > 210 && tiled_px[1] > 95 && tiled_px[2] < 50,
        "tiled Window 1 interior must be bright orange, got {tiled_px:?}"
    );
    assert_floating_window(&rgba, width);
    assert_frosted_glass(&rgba, width, tiled_px);
    rgba
}

fn assert_canvas(bg_px: [u8; 4]) {
    let expected_bg = kylver_tokens::SemanticTokens::default().surface.base;
    let exp_r = (expected_bg.r * 255.0).round() as u8;
    let exp_g = (expected_bg.g * 255.0).round() as u8;
    let exp_b = (expected_bg.b * 255.0).round() as u8;
    assert!(
        bg_px[0].abs_diff(exp_r) <= 3
            && bg_px[1].abs_diff(exp_g) <= 3
            && bg_px[2].abs_diff(exp_b) <= 3
            && bg_px[3] == 255,
        "canvas background should match default theme surface.base ({exp_r},{exp_g},{exp_b}), got {bg_px:?}"
    );
}

fn assert_floating_window(rgba: &[u8], width: u32) {
    let float_content_px = pixel_at(rgba, width, 260, 88);
    assert!(
        float_content_px[0] < 55 && float_content_px[1] > 190 && float_content_px[2] > 205,
        "floating Window 2 content must be bright cyan, got {float_content_px:?}"
    );
    // The dark SSD titlebar occupies the top 32px of the floating rect (y=20..52).
    let titlebar_px = pixel_at(rgba, width, 260, 28);
    assert!(
        titlebar_px[1] < 140 && titlebar_px[2] < 150,
        "SSD titlebar band must render dark chrome rather than cyan client buffer, got {titlebar_px:?}"
    );
    let titlebar_bright_pixels = count_pixels(rgba, width, (190..334, 24..48), bright_ssd);
    assert!(
        titlebar_bright_pixels > 20,
        "FloatingTitlebar Rune SSD chrome must render visible title text / control icons, got {titlebar_bright_pixels} bright pixels"
    );
}

fn assert_frosted_glass(rgba: &[u8], width: u32, tiled_px: [u8; 4]) {
    let glass_over_orange = pixel_at(rgba, width, 100, 160);
    let glass_over_dark = pixel_at(rgba, width, 220, 160);
    assert!(
        glass_over_orange[0] > glass_over_dark[0].saturating_add(45),
        "frosted-glass panel over orange window ({glass_over_orange:?}) must carry significantly more warm blurred red than over dark canvas ({glass_over_dark:?})"
    );
    assert!(
        glass_over_orange[0] < tiled_px[0].saturating_sub(25),
        "frosted-glass panel ({glass_over_orange:?}) must attenuate/blend backdrop vs raw tiled orange ({tiled_px:?})"
    );
}

pub(super) fn compare_roundness(
    server: &mut Server,
    gpu: &mut Gpu,
    target: &Target,
    rgba_100: &[u8],
) {
    let width = target.size.0;
    set_roundness(server, 0.0);
    gpu.render(server, target, StageBRenderOptions::display())
        .expect("render 0% square roundness frame");
    let rgba_0 = gpu.read(target).expect("readback 0% roundness frame");
    set_roundness(server, 2.0);
    gpu.render(server, target, StageBRenderOptions::display())
        .expect("render 200% pill roundness frame");
    let rgba_200 = gpu.read(target).expect("readback 200% roundness frame");

    let corner_0 = pixel_at(&rgba_0, width, 18, 18);
    let corner_100 = pixel_at(rgba_100, width, 18, 18);
    assert!(
        corner_0[0] > 180,
        "at 0% roundness, tiled top-left corner (18, 18) must be square orange, got {corner_0:?}"
    );
    assert!(
        corner_100[0] < 100,
        "at 100% roundness, tiled top-left corner (18, 18) must be SDF-clipped to background, got {corner_100:?}"
    );

    // Unclipped tiled orange pixels have red > 160; clipped corners expose dark background.
    let clipped = |rgba: &[u8]| count_pixels(rgba, width, (16..40, 16..40), |p| p[0] < 120);
    let clipped_0 = clipped(&rgba_0);
    let clipped_100 = clipped(rgba_100);
    let clipped_200 = clipped(&rgba_200);
    assert!(
        clipped_0 < clipped_100 && clipped_100 < clipped_200,
        "parametric roundness must clip strictly more corner pixels as roundness rises: 0%={clipped_0}, 100%={clipped_100}, 200%={clipped_200}"
    );
}

pub(super) fn assert_tilted_pose(server: &mut Server, gpu: &mut Gpu, target: &Target) {
    set_roundness(server, 0.0);
    server
        .state
        .set_layout("test.tilted")
        .expect("switch to tilted Luau layout");
    server.settle_springs();
    let win1_id = server.state.core.window_order()[0];
    let tilted_pose = server
        .state
        .visual_pose(win1_id)
        .expect("tilted visual pose");
    assert!(
        (tilted_pose.rotation - 0.45).abs() < 0.02 && (tilted_pose.scale - 0.72).abs() < 0.02,
        "Luau layout must drive rotated/scaled WindowPose, got {tilted_pose:?}"
    );
    gpu.render(server, target, StageBRenderOptions::display())
        .expect("render rotated/scaled WindowPose frame");
    let rgba = gpu.read(target).expect("readback tilted frame");
    let tilted_center = pixel_at(&rgba, target.size.0, 86, 96);
    let former_corner = pixel_at(&rgba, target.size.0, 20, 20);
    assert!(
        tilted_center[0] > 210 && tilted_center[1] > 95,
        "center of rotated/scaled window must remain bright orange, got {tilted_center:?}"
    );
    assert!(
        former_corner[0] < 60,
        "original unrotated corner (20, 20) must be uncovered after scale=0.72 + rotation=0.45, got {former_corner:?}"
    );
}

pub(super) fn assert_recovered(server: &mut Server, gpu: &mut Gpu) {
    let target = gpu.target(server.size);
    let post_report = gpu
        .render(server, &target, StageBRenderOptions::display())
        .expect("post-recovery frame must succeed");
    assert_eq!(post_report.dirty_panels_encoded, 1);
    let rgba = gpu.read(&target).expect("readback post-recovery frame");
    let width = target.size.0;
    let win_px = pixel_at(&rgba, width, 120, 128);
    assert!(
        win_px[0] < 60 && win_px[1] > 80 && win_px[2] > 210,
        "client window pixels must recover intact after GPU_LOST, got {win_px:?}"
    );
    let ssd_bright = count_pixels(&rgba, width, (24..216, 60..84), bright_ssd);
    assert!(
        ssd_bright > 15,
        "SSD titlebar chrome must re-render cleanly after GPU_LOST, got {ssd_bright} bright pixels"
    );
    let bar_bg = pixel_at(&rgba, width, 290, 16);
    assert!(
        bar_bg[1] > 150 && bar_bg[1] > bar_bg[0].saturating_add(70),
        "recovered shell bar background must be green, got {bar_bg:?}"
    );
    let shell_glyph_pixels = count_pixels(&rgba, width, (2..180, 2..28), |p| {
        p[0] > 180 && p[1] > 180 && p[2] > 180
    });
    assert!(
        shell_glyph_pixels > 25,
        "recovered shell bar must render crisp white Rune glyphs after gpu_reset atlas re-upload, got {shell_glyph_pixels}"
    );
}
