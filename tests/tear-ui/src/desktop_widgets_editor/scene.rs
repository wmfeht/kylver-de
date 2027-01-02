// SPDX-License-Identifier: MIT

use kylver_core::desktop_widgets::color::Rgba;
use kylver_core::desktop_widgets::mesh::{MeshGrid, MeshPoint};
use kylver_kit::look::KylverLook;
use kylver_luau::desktop::{
    DesktopNode, DesktopNodeKind, DesktopPaint, DesktopScene, InteractiveKind,
};
use kylver_shell_ui::desktop_widgets::{
    CpuMeshTileCache, LowerSceneInput, LoweringPath, lower_desktop_scene,
};
use kylver_tokens::SemanticTokens;

use super::{CheckResult, ensure};

fn sample_mesh() -> MeshGrid {
    let c = Rgba {
        r: 0.2,
        g: 0.5,
        b: 0.9,
        a: 1.0,
    };
    let points = vec![
        MeshPoint::new(0.0, 0.0, c),
        MeshPoint::new(1.0, 0.0, c),
        MeshPoint::new(0.0, 1.0, c),
        MeshPoint::new(1.0, 1.0, c),
    ];
    MeshGrid::new(2, 2, points).expect("valid 2x2 mesh")
}

fn node(key: &str, box_rect: [f32; 4], opacity: f32, kind: DesktopNodeKind) -> DesktopNode {
    DesktopNode {
        key: key.to_owned(),
        box_rect: Some(box_rect),
        opacity,
        clip: false,
        transform: None,
        tween: None,
        keyframes: None,
        loop_track: None,
        kind,
    }
}

fn build_sample_scene() -> DesktopScene {
    let children = vec![
        node(
            "bg",
            [0.0, 0.0, 200.0, 200.0],
            1.0,
            DesktopNodeKind::Rect {
                fill: Some(DesktopPaint::Mesh(sample_mesh())),
                stroke: None,
                radius: 12.0,
            },
        ),
        node(
            "hidden-btn",
            [10.0, 10.0, 60.0, 30.0],
            0.0,
            DesktopNodeKind::Button {
                label: "Hidden".to_owned(),
                disabled: false,
                pressed: false,
                on_activate: None,
            },
        ),
        node(
            "visible-btn",
            [20.0, 20.0, 80.0, 40.0],
            1.0,
            DesktopNodeKind::Button {
                label: "Pause".to_owned(),
                disabled: false,
                pressed: false,
                on_activate: None,
            },
        ),
    ];
    DesktopScene {
        root: node(
            "root",
            [0.0, 0.0, 200.0, 200.0],
            1.0,
            DesktopNodeKind::Scene { children },
        ),
        hit_rects: Vec::new(),
        node_count: 4,
        mesh_count: 1,
        track_count: 0,
        path_segments: 0,
    }
}

fn lower_scene(
    scene: &DesktopScene,
    look: &KylverLook,
    path: LoweringPath,
    tile_cache: Option<&mut CpuMeshTileCache>,
) -> Result<kylver_shell_ui::desktop_widgets::LoweredDesktopScene, (String, String)> {
    let focused_key = (path == LoweringPath::Accelerated).then_some("visible-btn");
    let input = LowerSceneInput {
        scene,
        look,
        widget_slot: 0,
        placement_id: "w1",
        scene_seq: if path == LoweringPath::Accelerated {
            1
        } else {
            2
        },
        generation: 1,
        bounds: [100.0, 50.0, 200.0, 200.0],
        z_order: 10,
        opacity: 1.0,
        interactive: true,
        private: path == LoweringPath::Accelerated,
        focused_key,
        hovered_key: None,
        pressed_key: None,
        path,
    };
    lower_desktop_scene(&input, tile_cache).map_err(|e| ("scene-lower".to_owned(), e))
}

pub(super) fn apply() -> CheckResult {
    let look = KylverLook::from_tokens(&SemanticTokens::default());
    let scene = build_sample_scene();
    let accel = lower_scene(&scene, &look, LoweringPath::Accelerated, None)?;
    ensure(
        accel.revision.meshes.len() == 1 && accel.compat_tiles.is_empty(),
        "scene-lower-accel-mesh",
        "expected 1 wire mesh and 0 compat tiles",
    )?;
    ensure(
        accel.hits.len() == 1
            && accel.hits[0].key == "visible-btn"
            && accel.hits[0].kind == InteractiveKind::Button,
        "scene-lower-hides-zero-opacity-hit",
        format!("unexpected lowered hits: {:?}", accel.hits),
    )?;
    let clip = accel.revision.meshes[0].clip_rect;
    ensure(
        clip.x.abs() < 0.01 && clip.y.abs() < 0.01,
        "scene-lower-local-clip-space",
        format!(
            "expected scene-local clip origin (0, 0), got ({}, {})",
            clip.x, clip.y
        ),
    )?;
    let mut cache = CpuMeshTileCache::new();
    let compat = lower_scene(&scene, &look, LoweringPath::StaticCompat, Some(&mut cache))?;
    ensure(
        compat.revision.meshes.is_empty() && compat.compat_tiles.len() == 1,
        "scene-lower-compat-tile",
        "expected 0 wire meshes and 1 compat tile",
    )
}
