// SPDX-License-Identifier: MIT

use super::*;
use crate::{BrushedMetalDrawItem, BrushedMetalKind};

fn uniform_rgba_pixels(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        out.extend_from_slice(&rgba);
    }
    out
}

fn split_half_pixels(width: u32, height: u32, left: [u8; 4], right: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    let mid = width / 2;
    for _ in 0..height {
        for x in 0..width {
            out.extend_from_slice(if x < mid { &left } else { &right });
        }
    }
    out
}

fn ring_item(rect: Rect, env_texture: Option<SceneTextureKey>) -> SceneItem<'static> {
    SceneItem::BrushedMetal(BrushedMetalDrawItem {
        kind: BrushedMetalKind::BorderRing,
        pose: WindowPose {
            rect,
            ..WindowPose::default()
        },
        radii: [10.0; 4],
        widths: [8.0; 4],
        base_color: [0.76, 0.80, 0.86, 1.0],
        accent_color: [0.76, 0.80, 0.86, 1.0],
        opacity: 1.0,
        intensity: 1.0,
        is_light: false,
        focused: true,
        env_texture,
        env_is_linear_bt2020: false,
        env_is_srgb_tex: false,
        clip_rect: None,
        sdr_white_nits: 203.0,
        hdr_peak_nits: 203.0,
    })
}

fn plate_item(rect: Rect, env_texture: Option<SceneTextureKey>) -> SceneItem<'static> {
    SceneItem::BrushedMetal(BrushedMetalDrawItem {
        kind: BrushedMetalKind::SsdPlate,
        pose: WindowPose {
            rect,
            ..WindowPose::default()
        },
        radii: [10.0, 10.0, 0.0, 0.0],
        widths: [0.0; 4],
        base_color: [0.14, 0.16, 0.20, 1.0],
        accent_color: [0.76, 0.80, 0.86, 1.0],
        opacity: 1.0,
        intensity: 1.0,
        is_light: false,
        focused: true,
        env_texture,
        env_is_linear_bt2020: false,
        env_is_srgb_tex: false,
        clip_rect: None,
        sdr_white_nits: 203.0,
        hdr_peak_nits: 203.0,
    })
}

fn mean_luma(
    rgba: &[u8],
    stride_w: u32,
    xs: std::ops::Range<u32>,
    ys: std::ops::Range<u32>,
) -> f32 {
    let mut sum = 0.0_f64;
    let mut count = 0_u64;
    for y in ys {
        for x in xs.clone() {
            let p = pixel_at(rgba, stride_w, x, y);
            sum += 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]);
            count += 1;
        }
    }
    if count == 0 {
        0.0
    } else {
        (sum / count as f64) as f32
    }
}

#[test]
fn brushed_metal_ring_responds_to_wallpaper_lighting_and_keeps_interior_transparent() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut compositor = SceneCompositor::new(&ctx).expect("init compositor");

    let (bright_view, _bright_tex) = create_rgba_texture(
        &ctx,
        64,
        64,
        &uniform_rgba_pixels(64, 64, [245, 225, 195, 255]),
    );
    let (dark_view, _dark_tex) = create_rgba_texture(
        &ctx,
        64,
        64,
        &uniform_rgba_pixels(64, 64, [18, 22, 28, 255]),
    );

    let ring_rect = Rect::new(20.0, 20.0, 120.0, 80.0);
    let bright_items = [ring_item(
        ring_rect,
        Some(SceneTextureKey::ExternalView(10)),
    )];
    let dark_items = [ring_item(
        ring_rect,
        Some(SceneTextureKey::ExternalView(11)),
    )];

    let bright_ext = [external(10, &bright_view)];
    let mut bright_res = SceneResources {
        external_views: &bright_ext,
        ..SceneResources::default()
    };
    let bright_rgba = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((160, 120), [0.0, 0.0, 0.0, 0.0], &bright_items),
            &mut bright_res,
        )
        .expect("render bright brushed ring");

    let dark_ext = [external(11, &dark_view)];
    let mut dark_res = SceneResources {
        external_views: &dark_ext,
        ..SceneResources::default()
    };
    let dark_rgba = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((160, 120), [0.0, 0.0, 0.0, 0.0], &dark_items),
            &mut dark_res,
        )
        .expect("render dark brushed ring");

    let center = pixel_at(&bright_rgba, 160, 80, 60);
    assert_eq!(
        center[3], 0,
        "border ring interior must stay transparent, got {center:?}"
    );

    let top_edge_bright = mean_luma(&bright_rgba, 160, 40..120, 22..27);
    let top_edge_dark = mean_luma(&dark_rgba, 160, 40..120, 22..27);
    assert!(
        top_edge_bright > top_edge_dark + 35.0,
        "bright wallpaper must lift brushed metal speculars: bright={top_edge_bright:.1}, dark={top_edge_dark:.1}"
    );
}

#[test]
fn brushed_metal_hybrid_lighting_combines_local_and_global_wallpaper_samples() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut compositor = SceneCompositor::new(&ctx).expect("init compositor");

    let (split_view, _split_tex) = create_rgba_texture(
        &ctx,
        64,
        64,
        &split_half_pixels(64, 64, [245, 240, 230, 255], [14, 16, 20, 255]),
    );
    let (all_dark_view, _all_dark_tex) = create_rgba_texture(
        &ctx,
        64,
        64,
        &uniform_rgba_pixels(64, 64, [14, 16, 20, 255]),
    );

    let left_rect = Rect::new(12.0, 24.0, 80.0, 72.0);
    let right_rect = Rect::new(148.0, 24.0, 80.0, 72.0);

    let ext_split = [external(20, &split_view)];
    let mut res_split = SceneResources {
        external_views: &ext_split,
        ..SceneResources::default()
    };
    let split_items = [
        ring_item(left_rect, Some(SceneTextureKey::ExternalView(20))),
        ring_item(right_rect, Some(SceneTextureKey::ExternalView(20))),
    ];
    let split_rgba = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((240, 120), [0.0, 0.0, 0.0, 0.0], &split_items),
            &mut res_split,
        )
        .expect("render split hybrid scene");

    let ext_dark = [external(21, &all_dark_view)];
    let mut res_dark = SceneResources {
        external_views: &ext_dark,
        ..SceneResources::default()
    };
    let dark_items = [ring_item(
        right_rect,
        Some(SceneTextureKey::ExternalView(21)),
    )];
    let dark_rgba = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((240, 120), [0.0, 0.0, 0.0, 0.0], &dark_items),
            &mut res_dark,
        )
        .expect("render all-dark comparison");

    let left_luma = mean_luma(&split_rgba, 240, 30..74, 26..31);
    let right_split_luma = mean_luma(&split_rgba, 240, 166..210, 26..31);
    let right_dark_luma = mean_luma(&dark_rgba, 240, 166..210, 26..31);

    assert!(
        left_luma > right_split_luma + 15.0,
        "local reflection must make ring over bright wallpaper brighter than ring over dark half: left={left_luma:.1}, right={right_split_luma:.1}"
    );
    assert!(
        right_split_luma > right_dark_luma + 5.0,
        "global dome component must still lift ring over dark half when opposite half is bright: split_right={right_split_luma:.1}, all_dark={right_dark_luma:.1}"
    );
}

#[test]
fn brushed_metal_ssd_plate_renders_with_studio_fallback_on_sdr_and_hdr_targets() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut compositor = SceneCompositor::new(&ctx).expect("init compositor");

    let items = [plate_item(Rect::new(10.0, 10.0, 140.0, 36.0), None)];
    let mut res = SceneResources::default();
    let sdr = compositor
        .render_offscreen_rgba(
            &ctx,
            &unscaled((160, 64), [0.0, 0.0, 0.0, 0.0], &items),
            &mut res,
        )
        .expect("render SDR brushed SSD plate");
    let center = pixel_at(&sdr, 160, 80, 28);
    assert_eq!(center[3], 255, "SSD plate interior must be opaque");
    assert!(
        center[0] > 15 && center[2] > 20,
        "studio fallback must light SSD plate, got {center:?}"
    );

    let hdr_tex = render_target(
        &ctx,
        "hdr-brushed-plate",
        (160, 64),
        wgpu::TextureFormat::Rgba16Float,
    );
    let hdr_view = hdr_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("hdr-brushed-plate-enc"),
        });
    let frame = SceneFrame {
        output_width: 160,
        output_height: 64,
        logical_size: [160.0, 64.0],
        clear_color: [0.0, 0.0, 0.0, 1.0],
        items: &items,
        ..SceneFrame::default()
    };
    compositor
        .encode_pass(
            &ctx,
            &mut enc,
            &hdr_view,
            wgpu::TextureFormat::Rgba16Float,
            &frame,
            &mut res,
            SceneLoadOp::Clear,
        )
        .expect("encode HDR brushed SSD plate");
    ctx.queue().submit(std::iter::once(enc.finish()));
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
}
