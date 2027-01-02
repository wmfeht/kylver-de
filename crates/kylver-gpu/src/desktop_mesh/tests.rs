// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::color::{PixelCoord, PremulRgba, Rgba, parse_hex_color};
use kylver_core::desktop_widgets::mesh::{MeshGrid, MeshPoint};
use kylver_core::desktop_widgets::mesh_solve::RasterOptions;
use kylver_protocol::desktop_widgets::{
    DesktopMeshRecord, DesktopSceneHeader, DesktopSceneRevision, DesktopTrackRecord,
    DesktopWidgetRecord, DrawRangeKind, MeshPointWire, TrackEasingWire, TrackKindWire,
    TrackPropertyKind, WIDGET_FLAG_PRIVATE, WIDGET_FLAG_VISIBLE, WireRect,
};

use super::*;
use crate::device::VulkanHostContext;
use crate::wgpu;

#[derive(Clone, Copy)]
struct GridSpec {
    rows: usize,
    cols: usize,
    warp: f32,
}

#[derive(Clone, Copy)]
struct RasterSize {
    width: u32,
    height: u32,
}

#[derive(Clone, Copy)]
struct MeshShape {
    rows: u8,
    cols: u8,
}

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

fn build_regular_grid(spec: GridSpec) -> MeshGrid {
    let mut points = Vec::with_capacity(spec.rows * spec.cols);
    for r in 0..spec.rows {
        let v = r as f32 / (spec.rows - 1) as f32;
        for c in 0..spec.cols {
            let u = c as f32 / (spec.cols - 1) as f32;
            let interior = r > 0 && r + 1 < spec.rows && c > 0 && c + 1 < spec.cols;
            let x = if interior {
                (u + spec.warp * (v - 0.5)).clamp(0.05, 0.95)
            } else {
                u
            };
            let y = if interior {
                (v - spec.warp * (u - 0.5)).clamp(0.05, 0.95)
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
    MeshGrid::new(spec.rows, spec.cols, points).expect("valid mesh grid")
}

fn sample_grid_cpu_mirror(grid: &MeshGrid, uv: [f32; 2]) -> PremulRgba {
    for r in 0..(grid.rows() - 1) {
        for c in 0..(grid.cols() - 1) {
            let coeffs = MeshCellCoeffs::from_cell(grid.cell(r, c));
            if let Some(col) = eval_mesh_cell_fragment_linear(&coeffs, uv, 1.0, 1.0) {
                return col;
            }
        }
    }
    PremulRgba::TRANSPARENT
}

fn rasterize_cpu_shader_mirror(grid: &MeshGrid, size: RasterSize) -> Vec<u8> {
    let mut out = vec![0_u8; (size.width * size.height * 4) as usize];
    for py in 0..size.height {
        let y = (py as f32 + 0.5) / size.height as f32;
        for px in 0..size.width {
            let x = (px as f32 + 0.5) / size.width as f32;
            let chosen = sample_grid_cpu_mirror(grid, [x, y]);
            let rgba = encode_srgba8_widget_dither(chosen, PixelCoord::new(px, py), false);
            let idx = ((py * size.width + px) * 4) as usize;
            out[idx..idx + 4].copy_from_slice(&rgba);
        }
    }
    out
}

fn assert_within_tolerance(actual: &[u8], oracle: &[u8], label: &str) {
    assert_eq!(actual.len(), oracle.len(), "{label}: buffer size mismatch");
    for (i, (&a, &b)) in actual.iter().zip(oracle.iter()).enumerate() {
        let diff = a.abs_diff(b);
        assert!(
            diff <= 2,
            "{label}: channel byte {i} differed by {diff} (actual={a}, oracle={b}, max=2)"
        );
    }
}

fn sample_mesh_record(shape: MeshShape, points: Vec<MeshPointWire>) -> DesktopMeshRecord {
    let rect = WireRect::new(0.0, 0.0, 100.0, 100.0);
    DesktopMeshRecord {
        widget_slot: 0,
        mesh_index: 0,
        rows: shape.rows,
        cols: shape.cols,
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
            MeshShape { rows: 2, cols: 2 },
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
    let specs = [
        GridSpec {
            rows: 2,
            cols: 2,
            warp: 0.0,
        },
        GridSpec {
            rows: 3,
            cols: 3,
            warp: 0.18,
        },
        GridSpec {
            rows: 8,
            cols: 8,
            warp: 0.12,
        },
    ];
    let size = RasterSize {
        width: 48,
        height: 48,
    };
    for spec in specs {
        let grid = build_regular_grid(spec);
        let oracle = grid
            .rasterize_rgba8(RasterOptions::new(size.width, size.height))
            .expect("oracle");
        let mirror = rasterize_cpu_shader_mirror(&grid, size);
        assert_within_tolerance(&mirror, &oracle, &format!("{}x{}", spec.rows, spec.cols));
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
        MeshShape { rows: 2, cols: 2 },
        vec![
            pt([f32::NAN, 0.0], [0.0, 0.0, 0.0]),
            pt([1.0, 0.0], [1.0, 0.0, 0.0]),
            pt([0.0, 1.0], [0.0, 1.0, 0.0]),
            pt([1.0, 1.0], [0.0, 0.0, 1.0]),
        ],
    );
    assert!(build_validated_mesh_grid(&nan).is_err());

    let folded = sample_mesh_record(
        MeshShape { rows: 3, cols: 3 },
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
fn isolated_target_pool_enforces_budget_and_prevents_aliasing() {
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
    let clamped_mesh =
        resolve_clamped_group_geometry(WireRect::new(-10.0, 5.2, 50.3, 40.4), (100, 100), false)
            .expect("clamped mesh group");
    assert_eq!(clamped_mesh.0, WireRect::new(0.0, 5.0, 41.0, 41.0));
    assert_eq!(clamped_mesh.1, (0.0, 5.0));
    assert!(clamped_mesh.2.is_none());

    let clamped_rune =
        resolve_clamped_group_geometry(WireRect::new(80.0, 10.0, 40.0, 30.0), (100, 100), true)
            .expect("clamped rune group");
    assert_eq!(clamped_rune.0, WireRect::new(0.0, 0.0, 100.0, 100.0));
    assert_eq!(clamped_rune.1, (0.0, 0.0));
    assert_eq!(
        clamped_rune.2,
        Some(GroupScissorRect {
            x: 80,
            y: 10,
            width: 20,
            height: 30,
        })
    );

    assert_eq!(
        resolve_clamped_group_geometry(WireRect::new(120.0, 10.0, 20.0, 20.0), (100, 100), false),
        None
    );
    assert_eq!(
        compute_group_scissor(WireRect::new(-40.0, 10.0, 20.0, 20.0), (100, 100)),
        None
    );
}

#[test]
fn skipped_group_push_preserves_enclosing_stack() {
    assert_eq!(
        simulate_group_skip_depth(
            &[
                DrawRangeKind::GroupPush,
                DrawRangeKind::GroupPush,
                DrawRangeKind::GroupPush,
                DrawRangeKind::Mesh,
                DrawRangeKind::GroupPop,
                DrawRangeKind::GroupPop,
                DrawRangeKind::Mesh,
                DrawRangeKind::GroupPop,
            ],
            &[1],
        ),
        (0, 0)
    );
    assert_eq!(
        simulate_group_skip_depth(
            &[
                DrawRangeKind::GroupPush,
                DrawRangeKind::GroupPush,
                DrawRangeKind::GroupPop,
            ],
            &[1],
        ),
        (1, 0)
    );
}

#[test]
fn isolated_target_pool_requires_exact_size_and_evicts_unused_under_budget() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut gpu_pool = IsolatedGroupTargetPool::new();
    gpu_pool.begin_frame();
    let a = gpu_pool.acquire_slot(ctx.device(), 64, 64).expect("slot a");
    let b = gpu_pool.acquire_slot(ctx.device(), 64, 64).expect("slot b");
    assert_ne!(a, b);
    gpu_pool.release_slot(a);
    let smaller = gpu_pool
        .acquire_slot(ctx.device(), 32, 32)
        .expect("smaller slot must not reuse larger target");
    assert_ne!(smaller, a);
    assert_ne!(smaller, b);
    let reused = gpu_pool
        .acquire_slot(ctx.device(), 64, 64)
        .expect("reuse exact-size slot a");
    assert_eq!(reused, a);
    gpu_pool.begin_frame();
    let fresh = gpu_pool
        .acquire_slot(ctx.device(), 64, 64)
        .expect("fresh frame slot");
    assert_eq!(fresh, a);

    let mut tight_pool = IsolatedGroupTargetPool::with_budget(64 * 64 * 4);
    let large = tight_pool
        .acquire_slot(ctx.device(), 64, 64)
        .expect("initial tight slot");
    tight_pool.release_slot(large);
    let evicted = tight_pool
        .acquire_slot(ctx.device(), 32, 32)
        .expect("evict unused mismatched slot under tight budget");
    assert_eq!(tight_pool.get(evicted).expect("slot").width, 32);
    assert!(tight_pool.allocated_bytes() <= tight_pool.budget_bytes());
}

fn sample_summary(outcome: &DesktopTrackSampleOutcome) -> (bool, u64, &[u16], &[WireRect]) {
    (
        outcome.has_active_tracks,
        outcome.completed_tracks_mask,
        &outcome.damaged_widgets,
        &outcome.damage_rects,
    )
}

#[test]
fn retained_plane_tracks_damage_privacy_and_gpu_reset() {
    let rect = WireRect::new(10.0, 20.0, 200.0, 200.0);
    let rev = sample_revision(rect);
    let mut plane = RetainedDesktopPlane::from_revision(rev.clone()).expect("retained plane");
    assert!(plane.has_private_widgets());
    assert_eq!(plane.visible_widget_mask(), 1);

    let mid = plane.sample_tracks(600, 1, false);
    assert_eq!(sample_summary(&mid), (true, 0, &[0][..], &[rect][..]));
    assert!((mid.sampled_values[0] - 0.5).abs() < 1e-3);

    let done = plane.sample_tracks(1200, 1, false);
    assert_eq!(sample_summary(&done), (false, 1, &[0][..], &[rect][..]));

    let idle = plane.sample_tracks(1300, 1, false);
    assert_eq!(sample_summary(&idle), (false, 1, &[][..], &[][..]));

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

#[test]
fn hidden_widget_track_completion_defers_damage_and_completion_until_reveal() {
    let rect = WireRect::new(10.0, 20.0, 200.0, 200.0);
    let mut plane = RetainedDesktopPlane::from_revision(sample_revision(rect)).expect("plane");

    let hidden_done = plane.sample_tracks(1200, 0, false);
    assert_eq!(sample_summary(&hidden_done), (false, 0, &[][..], &[][..]));

    let revealed = plane.sample_tracks(1300, 1, false);
    assert_eq!(sample_summary(&revealed), (false, 1, &[0][..], &[rect][..]));
    assert!((revealed.sampled_values[0] - 1.0).abs() < 1e-3);

    let settled = plane.sample_tracks(1400, 1, false);
    assert_eq!(sample_summary(&settled), (false, 1, &[][..], &[][..]));
}

fn render_mesh_target(
    ctx: &VulkanHostContext,
    size: RasterSize,
    uniforms: &[MeshCellUniform],
) -> wgpu::Texture {
    let device = ctx.device();
    let mut pipeline = DesktopMeshPipeline::new(device).expect("create mesh pipeline");
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("dw989-mesh-test-target"),
        size: wgpu::Extent3d {
            width: size.width,
            height: size.height,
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
fn pipeline_upload_reallocation_preserves_prior_frame_ranges() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let mut pipeline = DesktopMeshPipeline::new(ctx.device()).expect("pipeline");
    let grid = build_regular_grid(GridSpec {
        rows: 2,
        cols: 2,
        warp: 0.0,
    });
    let rect = WireRect::new(0.0, 0.0, 16.0, 16.0);
    let one = build_cell_uniforms(
        MeshDrawSpec {
            viewport: (16, 16),
            bounds: rect,
            clip_rect: rect,
            clip_radius: 0.0,
            opacity: 1.0,
            dither: false,
        },
        &grid,
    );
    pipeline.begin_frame();
    let initial_cap = pipeline.capacity();
    let first = pipeline.upload_cells(&ctx, &one);
    let batch: Vec<MeshCellUniform> = std::iter::repeat_n(one[0], initial_cap).collect();
    let second = pipeline.upload_cells(&ctx, &batch);
    assert_eq!(first, 0..1);
    assert_eq!(second, 1..(initial_cap + 1));
    assert!(pipeline.capacity() > initial_cap);
    assert_eq!(pipeline.staged_count(), initial_cap + 1);
}

#[test]
fn offscreen_gpu_pipeline_matches_cpu_oracle_when_adapter_available() {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return;
    };
    let size = RasterSize {
        width: 32,
        height: 32,
    };
    let grid = build_regular_grid(GridSpec {
        rows: 3,
        cols: 3,
        warp: 0.14,
    });
    let rect = WireRect::new(0.0, 0.0, size.width as f32, size.height as f32);
    let uniforms = build_cell_uniforms(
        MeshDrawSpec {
            viewport: (size.width, size.height),
            bounds: rect,
            clip_rect: rect,
            clip_radius: 0.0,
            opacity: 1.0,
            dither: false,
        },
        &grid,
    );
    let target = render_mesh_target(&ctx, size, &uniforms);
    let pixels = crate::readback_texture_rgba(&ctx, &target, size.width, size.height)
        .expect("readback mesh pixels");
    let oracle = grid
        .rasterize_rgba8(RasterOptions::new(size.width, size.height))
        .expect("oracle");
    assert_within_tolerance(&pixels, &premultiply_rgba8(&oracle), "gpu-3x3");
}
