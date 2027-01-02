// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::color::{PixelCoord, PremulRgba, Rgba, parse_hex_color};
use kylver_core::desktop_widgets::mesh::{MeshGrid, MeshPoint};
use kylver_core::desktop_widgets::mesh_solve::RasterOptions;
use kylver_protocol::desktop_widgets::{
    DesktopMeshRecord, DesktopSceneHeader, DesktopSceneRevision, DesktopTrackRecord,
    DesktopWidgetRecord, MeshPointWire, TrackEasingWire, TrackKindWire, TrackPropertyKind,
    WIDGET_FLAG_PRIVATE, WIDGET_FLAG_VISIBLE, WireRect,
};

use super::*;
use crate::device::VulkanHostContext;
use crate::wgpu;

fn pt(pos: [f32; 2], rgb: [f32; 3]) -> MeshPointWire {
    MeshPointWire {
        x: pos[0],
        y: pos[1],
        r: rgb[0],
        g: rgb[1],
        b: rgb[2],
        a: 1.0,
    }
}

fn build_regular_grid(rows: usize, cols: usize, warp: f32) -> MeshGrid {
    let mut points = Vec::with_capacity(rows * cols);
    for r in 0..rows {
        let v = r as f32 / (rows - 1) as f32;
        for c in 0..cols {
            let u = c as f32 / (cols - 1) as f32;
            let interior = r > 0 && r + 1 < rows && c > 0 && c + 1 < cols;
            let x = if interior {
                (u + warp * (v - 0.5)).clamp(0.05, 0.95)
            } else {
                u
            };
            let y = if interior {
                (v - warp * (u - 0.5)).clamp(0.05, 0.95)
            } else {
                v
            };
            let color = Rgba::from_array([
                u,
                v,
                (1.0 - u) * (1.0 - v),
                0.35 + 0.65 * (0.5 * u + 0.5 * v),
            ]);
            points.push(MeshPoint::new(x, y, color));
        }
    }
    MeshGrid::new(rows, cols, points).expect("valid mesh grid")
}

fn sample_grid_cpu_mirror(grid: &MeshGrid, x: f32, y: f32) -> PremulRgba {
    for r in 0..(grid.rows() - 1) {
        for c in 0..(grid.cols() - 1) {
            let coeffs = MeshCellCoeffs::from_cell(grid.cell(r, c));
            if let Some(col) = eval_mesh_cell_fragment_linear(&coeffs, [x, y], 1.0, 1.0) {
                return col;
            }
        }
    }
    PremulRgba::TRANSPARENT
}

fn rasterize_cpu_shader_mirror(grid: &MeshGrid, width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![0_u8; (width * height * 4) as usize];
    for py in 0..height {
        let y = (py as f32 + 0.5) / height as f32;
        for px in 0..width {
            let x = (px as f32 + 0.5) / width as f32;
            let chosen = sample_grid_cpu_mirror(grid, x, y);
            let rgba = encode_srgba8_widget_dither(chosen, PixelCoord::new(px, py), false);
            let idx = ((py * width + px) * 4) as usize;
            out[idx..idx + 4].copy_from_slice(&rgba);
        }
    }
    out
}

fn assert_within_tolerance(actual: &[u8], oracle: &[u8], max_delta: u8, label: &str) {
    assert_eq!(actual.len(), oracle.len(), "{label}: buffer size mismatch");
    for (i, (&a, &b)) in actual.iter().zip(oracle.iter()).enumerate() {
        let diff = a.abs_diff(b);
        assert!(
            diff <= max_delta,
            "{label}: channel byte {i} differed by {diff} (actual={a}, oracle={b}, max={max_delta})"
        );
    }
}

fn sample_mesh_record(rows: u8, cols: u8, points: Vec<MeshPointWire>) -> DesktopMeshRecord {
    let rect = WireRect::new(0.0, 0.0, 100.0, 100.0);
    DesktopMeshRecord {
        widget_slot: 0,
        mesh_index: 0,
        rows,
        cols,
        bounds: rect,
        clip_rect: rect,
        clip_radius: 0.0,
        opacity: 1.0,
        points,
    }
}

fn sample_revision(rect: WireRect) -> DesktopSceneRevision {
    DesktopSceneRevision {
        header: DesktopSceneHeader {
            scene_seq: 1,
            generation: 7,
            resource_epoch: 1,
            widget_count: 1,
            mesh_count: 1,
            track_count: 1,
            draw_range_count: 0,
        },
        widgets: vec![DesktopWidgetRecord {
            placement_slot: 0,
            placement_id_hash: 42,
            bounds: rect,
            z_order: 0,
            opacity: 1.0,
            flags: WIDGET_FLAG_VISIBLE | WIDGET_FLAG_PRIVATE,
            draw_range_start: 0,
            draw_range_len: 0,
            clip_depth: 0,
        }],
        meshes: vec![sample_mesh_record(
            2,
            2,
            vec![
                pt([0.0, 0.0], [0.1, 0.2, 0.3]),
                pt([1.0, 0.0], [0.9, 0.2, 0.3]),
                pt([0.0, 1.0], [0.1, 0.8, 0.3]),
                pt([1.0, 1.0], [0.9, 0.8, 0.3]),
            ],
        )],
        tracks: vec![DesktopTrackRecord {
            widget_slot: 0,
            node_key_hash: 99,
            property_kind: TrackPropertyKind::Opacity,
            track_kind: TrackKindWire::Tween,
            start_ms: 100,
            duration_ms: 1000,
            easing: TrackEasingWire::Linear,
            flags: 0,
            rest_value: 1.0,
            from_value: 0.0,
            target_value: 1.0,
            keyframes: Vec::new(),
        }],
        draw_ranges: Vec::new(),
    }
}

fn premultiply_rgba8(straight: &[u8]) -> Vec<u8> {
    straight
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|px| {
            let a = f32::from(px[3]) / 255.0;
            [
                (f32::from(px[0]) * a).round() as u8,
                (f32::from(px[1]) * a).round() as u8,
                (f32::from(px[2]) * a).round() as u8,
                px[3],
            ]
        })
        .collect()
}

#[test]
fn shader_math_matches_cpu_oracle_for_2x2_3x3_and_8x8_meshes() {
    for (rows, cols, warp) in [(2, 2, 0.0), (3, 3, 0.18), (8, 8, 0.12)] {
        let grid = build_regular_grid(rows, cols, warp);
        let oracle = grid
            .rasterize_rgba8(RasterOptions::new(48, 48))
            .expect("oracle");
        let mirror = rasterize_cpu_shader_mirror(&grid, 48, 48);
        assert_within_tolerance(&mirror, &oracle, 2, &format!("{rows}x{cols}"));
    }
}

#[test]
fn overlapping_group_opacity_50_percent_and_8_8_percent_point_alpha() {
    let red = Rgba::from_array([1.0, 0.0, 0.0, 1.0]).to_premul_linear();
    let blue = Rgba::from_array([0.0, 0.0, 1.0, 1.0]).to_premul_linear();
    let composited = composite_group_layers(PremulRgba::TRANSPARENT, &[red, blue], 0.5);
    assert!((composited.a - 0.5).abs() < 1e-4);

    let peach = parse_hex_color("#ffae9740").expect("parse hex");
    let cell = MeshGrid::new(
        2,
        2,
        vec![
            MeshPoint::new(0.0, 0.0, peach),
            MeshPoint::new(1.0, 0.0, peach),
            MeshPoint::new(0.0, 1.0, peach),
            MeshPoint::new(1.0, 1.0, peach),
        ],
    )
    .expect("2x2 mesh");
    let coeffs = MeshCellCoeffs::from_cell(cell.cell(0, 0));
    let sample =
        eval_mesh_cell_fragment_linear(&coeffs, [0.5, 0.5], 1.0, 0.35).expect("center sample");
    let expected = (f32::from(0x40_u8) / 255.0) * 0.35;
    assert!((sample.a - expected).abs() < 0.002);
}

#[test]
fn rejects_nan_and_folded_mesh_records() {
    let nan = sample_mesh_record(
        2,
        2,
        vec![
            pt([f32::NAN, 0.0], [0.0, 0.0, 0.0]),
            pt([1.0, 0.0], [1.0, 0.0, 0.0]),
            pt([0.0, 1.0], [0.0, 1.0, 0.0]),
            pt([1.0, 1.0], [0.0, 0.0, 1.0]),
        ],
    );
    assert!(build_validated_mesh_grid(&nan).is_err());

    let folded = sample_mesh_record(
        3,
        3,
        vec![
            pt([0.0, 0.0], [0.0, 0.0, 0.0]),
            pt([0.5, 0.0], [0.5, 0.0, 0.0]),
            pt([1.0, 0.0], [1.0, 0.0, 0.0]),
            pt([0.0, 0.5], [0.0, 0.5, 0.0]),
            pt([0.99, 0.99], [0.5, 0.5, 0.0]),
            pt([1.0, 0.5], [1.0, 0.5, 0.0]),
            pt([0.0, 1.0], [0.0, 1.0, 0.0]),
            pt([0.5, 1.0], [0.5, 1.0, 0.0]),
            pt([1.0, 1.0], [1.0, 1.0, 0.0]),
        ],
    );
    assert!(build_validated_mesh_grid(&folded).is_err());
}

#[test]
fn isolated_target_pool_enforces_16mib_budget() {
    let pool = IsolatedGroupTargetPool::new();
    assert_eq!(pool.budget_bytes(), MAX_ISOLATED_TARGET_BYTES_PER_OUTPUT);
    assert!(pool.can_allocate(1024, 1024));
    assert!(!pool.can_allocate(2049, 2048));
    let expected = Some(GroupScissorRect {
        x: 0,
        y: 5,
        width: 41,
        height: 41,
    });
    assert_eq!(
        compute_group_scissor(WireRect::new(-10.0, 5.2, 50.3, 40.4), (100, 100)),
        expected
    );
}

#[test]
fn retained_plane_tracks_damage_privacy_and_gpu_reset() {
    let rect = WireRect::new(10.0, 20.0, 200.0, 200.0);
    let rev = sample_revision(rect);
    let mut plane = RetainedDesktopPlane::from_revision(rev.clone()).expect("retained plane");
    assert!(plane.has_private_widgets());
    assert_eq!(plane.visible_widget_mask(), 1);

    let mid = plane.sample_tracks(600, 1, false);
    assert!(mid.has_active_tracks);
    assert_eq!(mid.completed_tracks_mask, 0);
    assert_eq!(mid.damage_rects, vec![rect]);
    assert!((mid.sampled_values[0] - 0.5).abs() < 1e-3);

    let done = plane.sample_tracks(1200, 1, false);
    assert!(!done.has_active_tracks);
    assert_eq!(done.completed_tracks_mask, 1);

    let mut rev2 = rev;
    rev2.header.scene_seq = 2;
    rev2.meshes[0].points[0].r = 0.8;
    assert_eq!(
        plane.apply_revision(rev2).expect("swap revision"),
        vec![rect]
    );

    plane.notify_gpu_reset().expect("gpu reset rebuild");
    assert_eq!(plane.gpu_epoch(), 2);

    plane.clear_sensitive_for_lock();
    assert!(!plane.has_private_widgets());
    assert!(plane.widgets().is_empty());
}

fn render_mesh_target(
    ctx: &VulkanHostContext,
    size: (u32, u32),
    uniforms: &[MeshCellUniform],
) -> wgpu::Texture {
    let device = ctx.device();
    let mut pipeline = DesktopMeshPipeline::new(device).expect("create mesh pipeline");
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("dw989-mesh-test-target"),
        size: wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: rune::render::OFFSCREEN_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    pipeline.begin_frame();
    let slots = pipeline.upload_cells(ctx, uniforms);
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("dw989-mesh-test-enc"),
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("dw989-mesh-test-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pipeline.draw_range(&mut pass, slots);
    }
    ctx.queue().submit(std::iter::once(encoder.finish()));
    target
}

#[test]
fn offscreen_gpu_pipeline_matches_cpu_oracle_when_adapter_available() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let (w, h) = (32_u32, 32_u32);
    let grid = build_regular_grid(3, 3, 0.14);
    let rect = WireRect::new(0.0, 0.0, w as f32, h as f32);
    let uniforms = build_cell_uniforms(
        MeshDrawSpec {
            viewport: (w, h),
            bounds: rect,
            clip_rect: rect,
            clip_radius: 0.0,
            opacity: 1.0,
            dither: false,
        },
        &grid,
    );
    let target = render_mesh_target(&ctx, (w, h), &uniforms);
    let pixels = crate::readback_texture_rgba(&ctx, &target, w, h).expect("readback mesh pixels");
    let oracle = grid
        .rasterize_rgba8(RasterOptions::new(w, h))
        .expect("oracle");
    assert_within_tolerance(&pixels, &premultiply_rgba8(&oracle), 2, "gpu-3x3");
}
